#[cfg(windows)]
pub mod win_service {
    use std::ffi::OsString;
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::Duration;
    use tokio::sync::watch;
    use tracing::{info, error};
    use windows_service::{
        define_windows_service,
        service::{
            ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode, ServiceInfo,
            ServiceStartType, ServiceState, ServiceStatus, ServiceType,
        },
        service_control_handler::{self, ServiceControlHandlerResult},
        service_dispatcher,
        service_manager::{ServiceManager, ServiceManagerAccess},
    };

    use wristkey_core::{SessionManager, EcdsaP256Crypto, SqliteStorage, PlatformSecurity};
    use wristkey_ble::{BleAdapter, BtleplugAdapter};
    use wristkey_daemon::{Daemon, ConnectionManager};
    use wristkey_platform_win::WindowsSecurity;

    const SERVICE_NAME: &str = "WristKey";
    const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;

    define_windows_service!(ffi_service_main, service_main_entry);

    fn service_main_entry(_arguments: Vec<OsString>) {
        if let Err(e) = run_service() {
            error!("Service error: {:?}", e);
        }
    }

    fn init_service_logging(log_dir: &std::path::Path) -> Option<tracing_appender::non_blocking::WorkerGuard> {
        let writer = crate::log_rolling::RollingWriter::new(
            &log_dir.join("wristkey-service.log"),
            20 * 1024 * 1024,
            3,
        ).ok()?;
        let (non_blocking, guard) = tracing_appender::non_blocking(writer);
        tracing_subscriber::fmt()
            .with_writer(non_blocking)
            .with_ansi(false)
            .with_level(true)
            .with_target(true)
            .try_init()
            .ok()?;
        Some(guard)
    }

    fn run_service() -> windows_service::Result<()> {
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel();

        let event_handler = move |control_event: ServiceControl| -> ServiceControlHandlerResult {
            match control_event {
                ServiceControl::Stop => {
                    info!("Service stop requested");
                    let _ = shutdown_tx.send(());
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                ServiceControl::SessionChange(param) => {
                    use windows_service::service::SessionChangeReason;
                    match param.reason {
                        SessionChangeReason::SessionLock => wristkey_daemon::session_lock_changed(true),
                        SessionChangeReason::SessionUnlock => wristkey_daemon::session_lock_changed(false),
                        _ => {}
                    }
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::UserEvent(code) => {
                    if code.to_raw() == 130 {
                        let _ = shutdown_tx.send(());
                    }
                    ServiceControlHandlerResult::NoError
                }
                _ => ServiceControlHandlerResult::NotImplemented,
            }
        };

        let status_handle = service_control_handler::register(SERVICE_NAME, event_handler)?;

        status_handle.set_service_status(ServiceStatus {
            service_type: SERVICE_TYPE,
            current_state: ServiceState::StartPending,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::from_secs(30),
            process_id: None,
        })?;

        // Init logging to a file so the service is diagnosable.
        let log_dir = match std::env::var("WRISTKEY_DATA_DIR") {
            Ok(dir) if !dir.is_empty() => std::path::PathBuf::from(dir).join("logs"),
            _ => {
                let mut p = std::path::PathBuf::from(r"C:\ProgramData\WristKey");
                p.push("logs");
                p
            }
        };
        std::fs::create_dir_all(&log_dir).ok();
        let _log_guard = init_service_logging(&log_dir);
        info!("WristKey service starting... (data dir: {:?})", std::env::var("WRISTKEY_DATA_DIR").ok());

        let report_stopped = |code: u32| {
            let _ = status_handle.set_service_status(ServiceStatus {
                service_type: SERVICE_TYPE,
                current_state: ServiceState::Stopped,
                controls_accepted: ServiceControlAccept::empty(),
                exit_code: ServiceExitCode::Win32(code),
                checkpoint: 0,
                wait_hint: Duration::default(),
                process_id: None,
            });
        };

        // Block on tokio runtime for the daemon
        let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");

        let storage: Arc<dyn wristkey_core::Storage> = match SqliteStorage::open_default() {
            Ok(s) => { info!("SQLite storage opened"); Arc::new(s) }
            Err(e) => { error!("SQLite open failed: {}", e); report_stopped(1); return Ok(()); }
        };

        let crypto = Arc::new(EcdsaP256Crypto);
        let session = Arc::new(SessionManager::new(crypto, storage));

        let mut win_sec = WindowsSecurity::new();
        win_sec.set_session(session.clone());
        let platform: Arc<dyn PlatformSecurity> = Arc::new(win_sec);

        let ble: Arc<dyn BleAdapter> = match rt.block_on(BtleplugAdapter::new()) {
            Ok(a) => Arc::new(a),
            Err(e) => { error!("BLE adapter unavailable: {}", e); report_stopped(2); return Ok(()); }
        };

        let conn_mgr = Arc::new(ConnectionManager::new());
        let daemon = Daemon::new(session, ble, platform, conn_mgr);

        let (tokio_shutdown_tx, tokio_shutdown_rx) = watch::channel(());

        // Spawn the daemon on the tokio runtime
        let daemon_handle = rt.spawn(async move {
            if let Err(e) = daemon.run(tokio_shutdown_rx).await {
                error!("Daemon error: {}", e);
            }
        });

        // Everything is initialised: only now report Running.
        status_handle.set_service_status(ServiceStatus {
            service_type: SERVICE_TYPE,
            current_state: ServiceState::Running,
            controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SESSION_CHANGE,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        })?;

        // Block on the service control channel
        loop {
            match shutdown_rx.recv_timeout(Duration::from_secs(1)) {
                Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => (),
            }
        }

        // Signal tokio daemon to shut down. Bound the wait so `sc stop` always
        // completes even if a BLE operation is wedged in progress; as a final
        // safety net shutdown_timeout drops any remaining blocked tasks.
        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: SERVICE_TYPE,
            current_state: ServiceState::StopPending,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 1,
            wait_hint: Duration::from_secs(35),
            process_id: None,
        });
        let _ = tokio_shutdown_tx.send(());
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(25), daemon_handle).await;
        });
        rt.shutdown_timeout(Duration::from_secs(5));

        status_handle.set_service_status(ServiceStatus {
            service_type: SERVICE_TYPE,
            current_state: ServiceState::Stopped,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        })?;

        info!("WristKey service stopped");
        Ok(())
    }

    pub fn start_service_dispatcher() {
        service_dispatcher::start(SERVICE_NAME, ffi_service_main)
            .expect("Failed to start service dispatcher");
    }

    pub fn install_service(exe_path: &str) -> Result<(), String> {
        let exe_path = exe_path.trim_start_matches(r"\\?\");
        if !std::path::Path::new(exe_path).is_file() {
            return Err(format!("Service executable not found: {}", exe_path));
        }
        info!("Installing service, exe = {}", exe_path);
        let manager_access = ServiceManagerAccess::CONNECT
            | ServiceManagerAccess::CREATE_SERVICE
            | ServiceManagerAccess::ENUMERATE_SERVICE;
        let manager = ServiceManager::local_computer(None::<&str>, manager_access)
            .map_err(|e| format!("Service manager open failed: {:?}", e))?;

        // If service already exists, stop and delete it first
        if let Ok(existing) = manager.open_service(
            SERVICE_NAME,
            ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
        ) {
            if let Ok(status) = existing.query_status() {
                if status.current_state != ServiceState::Stopped {
                    let _ = existing.stop();
                    // Wait briefly for stop
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
            }
            let _ = existing.delete();
            // Wait briefly for deletion
            std::thread::sleep(std::time::Duration::from_secs(1));
        }

        let data_dir = directories::ProjectDirs::from("", "", "WristKey")
            .map(|d| d.data_dir().to_string_lossy().to_string())
            .unwrap_or_default();
        let mut launch_arguments = vec![OsString::from("--service")];
        if !data_dir.is_empty() {
            launch_arguments.push(OsString::from("--data-dir"));
            launch_arguments.push(OsString::from(data_dir));
        }

        let service_info = ServiceInfo {
            name: OsString::from(SERVICE_NAME),
            display_name: OsString::from("WristKey BLE Unlock"),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: std::path::PathBuf::from(exe_path),
            launch_arguments,
            dependencies: vec![],
            account_name: None,
            account_password: None,
        };

        let service = manager.create_service(&service_info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)
            .map_err(|e| format!("Create service failed: {:?}", e))?;

        service.set_description("WristKey BLE PC Unlock Service")
            .map_err(|e| format!("Set description failed: {:?}", e))?;

        info!("Service installed");
        service.start::<&str>(&[])
            .map_err(|e| format!("Service installed but failed to start: {:?}", e))?;
        info!("Service started");
        Ok(())
    }

    pub fn uninstall_service() -> Result<(), String> {
        let manager_access = ServiceManagerAccess::CONNECT;
        let manager = ServiceManager::local_computer(None::<&str>, manager_access)
            .map_err(|e| format!("Service manager open failed: {:?}", e))?;

        let service_access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
        let service = manager.open_service(SERVICE_NAME, service_access)
            .map_err(|e| format!("Open service failed: {:?}", e))?;

        if service.query_status().map(|s| s.current_state).unwrap_or(ServiceState::Stopped) != ServiceState::Stopped {
            let _ = service.stop();
        }

        service.delete().map_err(|e| format!("Delete service failed: {:?}", e))?;
        info!("Service uninstalled");
        Ok(())
    }

    pub fn get_service_status() -> Result<String, String> {
        let manager_access = ServiceManagerAccess::CONNECT;
        let manager = ServiceManager::local_computer(None::<&str>, manager_access)
            .map_err(|e| format!("Service manager open failed: {:?}", e))?;

        let service = manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
            .map_err(|_| "Service not installed".to_string())?;

        let status = service.query_status()
            .map_err(|e| format!("Query status failed: {:?}", e))?;
        Ok(format!("{:?}", status.current_state))
    }

    pub fn is_elevated() -> bool {
        std::process::Command::new("net")
            .args(["session"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    pub fn try_start_service() -> Result<(), String> {
        let manager = ServiceManager::local_computer(
            None::<&str>,
            ServiceManagerAccess::CONNECT,
        ).map_err(|e| format!("Service manager open: {:?}", e))?;

        let service = manager.open_service(
            SERVICE_NAME,
            ServiceAccess::QUERY_STATUS | ServiceAccess::START,
        ).map_err(|_| "WristKey service not installed".to_string())?;

        let status = service.query_status()
            .map_err(|e| format!("Query status: {:?}", e))?;

        match status.current_state {
            ServiceState::Running | ServiceState::StartPending => {
                info!("WristKey service already running");
                Ok(())
            }
            _ => {
                service.start(&[] as &[std::ffi::OsString])
                    .map_err(|e| format!("Start service: {:?}", e))?;
                info!("WristKey service started");
                Ok(())
            }
        }
    }
}
