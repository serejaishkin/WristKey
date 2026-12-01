#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
fn ensure_windows_service() -> Result<(), String> {
    match service::win_service::get_service_status() {
        Ok(st) => {
            if st.contains("Running") || st.contains("StartPending") {
                return service::win_service::try_start_service();
            }
            if st.contains("Stopped") {
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                let _ = service::win_service::install_service(exe.to_string_lossy().as_ref());
                return service::win_service::try_start_service();
            }
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            service::win_service::install_service(exe.to_string_lossy().as_ref())?;
            service::win_service::try_start_service()
        }
        Err(_) => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            service::win_service::install_service(exe.to_string_lossy().as_ref())?;
            service::win_service::try_start_service()
        }
    }
}
#[cfg(not(windows))]
fn ensure_windows_service() -> Result<(), String> { Ok(()) }

use std::sync::Arc;
use std::sync::Mutex;
use tokio::sync::watch;
use tauri::{Manager, State, RunEvent};
use rand::RngCore;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIconBuilder, TrayIconEvent};
use tracing::{info, error, warn};
use wristkey_core::{Config, SessionManager, EcdsaP256Crypto, SqliteStorage, PlatformSecurity, Response, TouchPoint, PC_TOUCH_TOLERANCE};
use wristkey_daemon::{Daemon, ConnectionManager, wait_for_response};
use wristkey_ble::{BleAdapter, BtleplugAdapter, NullBleAdapter, PeripheralInfo};
#[cfg(target_os = "windows")]
use wristkey_platform_win::WindowsSecurity;
#[cfg(target_os = "linux")]
use wristkey_platform_linux::LinuxSecurity;
#[cfg(target_os = "macos")]
use wristkey_platform_macos::MacosSecurity;
static LOG_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
const SERVICE_UUID: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567890";
const CHALLENGE_CHAR: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567891";
const RESPONSE_CHAR: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567892";
const PUBLIC_KEY_CHAR: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567893";
const TRAINING_CONTROL_CHAR: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567899";
fn get_pc_name() -> String { #[cfg(target_os = "windows")] { std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Unknown PC".to_string()) } #[cfg(not(target_os = "windows"))] { std::env::var("HOSTNAME").unwrap_or_else(|_| "Unknown PC".to_string()) } }
#[derive(serde::Serialize)] struct StatusDto { state: String, detail: String, device_count: usize, daemon_enabled: bool, #[cfg(target_os = "windows")] cp_registered: bool, storage_type: String }
#[derive(serde::Serialize)] struct DeviceDto { id: String, name: String, address: String, baseline_rssi: i32 }
#[derive(serde::Serialize)] struct ScanResultDto { id: String, name: String, rssi: i32, address: String }
#[derive(serde::Serialize)] struct CalibrationResultDto { avg: i32, threshold: i32, samples: usize }
#[derive(serde::Deserialize)] struct PairRequest { id: String, name: String, rssi: i32, address: String }
#[derive(Default)] struct ProximityDiagnostics { filtered_rssi: Option<f64>, last_rssi: Option<i16>, state: String }
#[derive(serde::Serialize)] struct ProximityStatusDto { connected: bool, watch: String, address: String, raw_rssi: Option<i32>, filtered_rssi: Option<f64>, baseline_rssi: Option<i32>, delta_db: Option<f64>, proximity_state: String }
struct AppState { session: Arc<SessionManager>, config: Arc<Mutex<Config>>, daemon: Arc<Mutex<Option<(tokio::task::JoinHandle<()>, watch::Sender<()>)>>>, platform: Arc<dyn PlatformSecurity>, ble: Arc<dyn BleAdapter>, conn_mgr: Arc<ConnectionManager>, proximity: Arc<Mutex<ProximityDiagnostics>> }
fn create_platform_adapter(session: Arc<SessionManager>) -> Arc<dyn PlatformSecurity> { #[cfg(target_os = "windows")] { let mut win = WindowsSecurity::new(); win.set_session(session.clone()); Arc::new(win) } #[cfg(target_os = "linux")] { let mut linux = LinuxSecurity::new(); linux.set_session(session.clone()); Arc::new(linux) } #[cfg(target_os = "macos")] { let mut mac = MacosSecurity::new(); mac.set_session(session.clone()); Arc::new(mac) } }
#[tauri::command] async fn lock_screen(state: State<'_, Arc<AppState>>)->Result<(),String>{state.platform.lock_screen().await.map_err(|e|e.to_string())}
#[tauri::command] async fn get_log_dir() -> Result<String, String> { LOG_DIR.get().map(|p| p.display().to_string()).ok_or_else(|| "log directory not initialized".to_string()) }
#[tauri::command] async fn get_status(state: State<'_, Arc<AppState>>) -> Result<StatusDto, String> { let session_state=state.session.state().await; let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?; let daemon_enabled=state.daemon.lock().unwrap().is_some(); #[cfg(target_os = "windows")] let cp_registered=WindowsSecurity::is_credential_provider_registered(); #[cfg(not(target_os = "windows"))] let cp_registered=false; #[cfg(target_os = "windows")] let storage_type=WindowsSecurity::storage_type_description().to_string(); #[cfg(target_os = "linux")] let storage_type=LinuxSecurity::storage_type_description().to_string(); #[cfg(target_os = "macos")] let storage_type=MacosSecurity::storage_type_description().to_string(); let device_count=devices.len(); let connected=match devices.first(){Some(device)=>state.conn_mgr.get_cached(&device.address).await.is_some(),None=>false}; let state_str=if connected{"connected"}else if session_state.is_authenticated(){"authenticated"}else{"disconnected"}; let detail=if connected{format!("Connected to {}",devices.first().map(|d|d.name.clone()).unwrap_or_else(||"unknown".to_string()))}else if session_state.is_authenticated(){format!("Authenticated with {}",devices.first().map(|d|d.name.clone()).unwrap_or_else(||"unknown".to_string()))}else if device_count>0{format!("{} device(s) paired, reconnecting...",device_count)}else{"No paired devices".to_string()}; Ok(StatusDto{state:state_str.to_string(),detail,device_count,daemon_enabled:true,#[cfg(target_os = "windows")] cp_registered,storage_type}) }
#[tauri::command] async fn get_paired_devices(state: State<'_, Arc<AppState>>) -> Result<Vec<DeviceDto>, String> { let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?; Ok(devices.into_iter().map(|d|DeviceDto{id:d.id.to_string(),name:d.name,address:d.address,baseline_rssi:d.baseline_rssi as i32}).collect()) }
#[tauri::command] async fn get_proximity_status(state: State<'_, Arc<AppState>>) -> Result<ProximityStatusDto, String> { let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?; let device=match devices.first(){Some(d)=>d,None=>return Ok(ProximityStatusDto{connected:false,watch:"вЂ”".into(),address:"вЂ”".into(),raw_rssi:None,filtered_rssi:None,baseline_rssi:None,delta_db:None,proximity_state:"UNKNOWN".into()})}; #[cfg(windows)]{ if service::win_service::get_service_status().map(|st|st=="Running").unwrap_or(false){
    // The service owns the watch's BLE link. Never scan/connect from the UI: two processes
    // fighting over one peripheral caused connect timeouts and stale GATT caches.
    let present=wristkey_core::session_audit::SessionFiles::default_dir().and_then(|f|f.read_status()).and_then(|st|st.get("present").and_then(|v|v.as_bool())).unwrap_or(false);
    return Ok(ProximityStatusDto{connected:present,watch:device.name.clone(),address:device.address.clone(),raw_rssi:None,filtered_rssi:None,baseline_rssi:Some(device.baseline_rssi as i32),delta_db:None,proximity_state:(if present{"PRESENT"}else{"AWAY"}).into()});
} } let service_uuid=uuid::Uuid::parse_str(SERVICE_UUID).map_err(|e|e.to_string())?; let info=PeripheralInfo{id:device.address.clone(),name:Some(device.name.clone()),pin:None,device_id:device.device_id.as_ref().and_then(|v|String::from_utf8(v.clone()).ok()),rssi:None,service_uuids:vec![service_uuid],raw_manufacturer_data:None}; let conn=match state.conn_mgr.get_or_connect(&state.ble,&info).await{Ok(c)=>c,Err(_)=>{let mut d=state.proximity.lock().unwrap();d.filtered_rssi=None;d.last_rssi=None;d.state="AWAY".into();return Ok(ProximityStatusDto{connected:false,watch:device.name.clone(),address:device.address.clone(),raw_rssi:None,filtered_rssi:None,baseline_rssi:Some(device.baseline_rssi as i32),delta_db:None,proximity_state:"AWAY".into()})}}; let raw=state.ble.read_rssi(&conn).await.map_err(|e|e.to_string())?; let baseline=device.baseline_rssi as f64; let mut d=state.proximity.lock().unwrap(); let filtered=d.filtered_rssi.map(|p|p*0.75+raw as f64*0.25).unwrap_or(raw as f64); let delta=filtered-baseline; let proximity_state=if delta>=-5.0{"PRESENT"}else if delta>=-15.0{"NEAR"}else if delta>=-25.0{"SUSPECTED_AWAY"}else{"AWAY"}; d.filtered_rssi=Some(filtered);d.last_rssi=Some(raw);d.state=proximity_state.into(); Ok(ProximityStatusDto{connected:true,watch:device.name.clone(),address:device.address.clone(),raw_rssi:Some(raw as i32),filtered_rssi:Some(filtered),baseline_rssi:Some(device.baseline_rssi as i32),delta_db:Some(delta),proximity_state:proximity_state.into()}) }
#[tauri::command] async fn scan_devices(state: State<'_, Arc<AppState>>) -> Result<Vec<ScanResultDto>, String> { let service_uuid=uuid::Uuid::parse_str(SERVICE_UUID).unwrap(); let mut rx=state.ble.scan(service_uuid).await.map_err(|e|e.to_string())?; let deadline=tokio::time::Instant::now()+std::time::Duration::from_secs(5); let mut found=Vec::new(); while tokio::time::Instant::now()<deadline{let remaining=deadline.saturating_duration_since(tokio::time::Instant::now());if remaining.is_zero(){break;}match tokio::time::timeout(remaining,rx.recv()).await{Ok(Some(info))=>found.push(ScanResultDto{id:info.id.clone(),name:info.name.unwrap_or_else(||"Unknown".to_string()),rssi:info.rssi.unwrap_or(-100) as i32,address:info.id}),Ok(None)|Err(_)=>break}} let _=state.ble.stop_scan().await;Ok(found) }
#[tauri::command] async fn pair_device(state: State<'_, Arc<AppState>>, req: PairRequest) -> Result<(), String> { let service_uuid=uuid::Uuid::parse_str(SERVICE_UUID).unwrap();let challenge_char=uuid::Uuid::parse_str(CHALLENGE_CHAR).unwrap();let response_char=uuid::Uuid::parse_str(RESPONSE_CHAR).unwrap();let public_key_char=uuid::Uuid::parse_str(PUBLIC_KEY_CHAR).unwrap();let pc_name_char=uuid::Uuid::parse_str("a1b2c3d4-e5f6-7890-abcd-ef1234567898").unwrap();let info=PeripheralInfo{id:req.address.clone(),name:Some(req.name.clone()),pin:None,device_id:Some(req.id.clone()),rssi:Some(req.rssi as i16),service_uuids:vec![service_uuid],raw_manufacturer_data:None};info!("Pairing: connecting to {} ({})",req.name,req.address);let conn=state.ble.connect(&info).await.map_err(|e|e.to_string())?;tokio::time::sleep(std::time::Duration::from_millis(500)).await;let pc_name=get_pc_name();state.ble.write(&conn,pc_name_char,pc_name.as_bytes()).await.map_err(|e|e.to_string())?;let challenge=state.session.begin_pairing().await.map_err(|e|e.to_string())?;state.ble.write(&conn,challenge_char,&challenge.to_bytes()).await.map_err(|e|e.to_string())?;let response_data=wait_for_response(&state.ble,&conn,response_char,30).await.map_err(|e|e.to_string())?;if response_data.len()<65{let _=state.ble.disconnect(&conn).await;return Err(format!("Pairing response too short: {} bytes",response_data.len()));}let signature=response_data[..64].to_vec();let user_present=response_data[64]!=0;let public_key=state.ble.read(&conn,public_key_char).await.map_err(|e|format!("Failed to read public key: {}",e))?;let response=Response{signature,user_present,timestamp:chrono::Utc::now()};state.session.complete_pairing(req.name,public_key,Some(req.id.into_bytes()),&response,req.rssi as i16,req.address.clone()).await.map_err(|e|e.to_string())?;#[cfg(target_os="windows")] {use wristkey_platform_win::WindowsVault;let vault=WindowsVault::new();let device=state.session.list_paired_devices().await.map_err(|e|e.to_string())?.into_iter().find(|d|d.address==req.address).ok_or("Paired device not found")?;let pairing_key=vault.ensure_device(&device.id.to_string(),&device.name,&device.address).map_err(|e|e.to_string())?;let pairing_key_char=uuid::Uuid::parse_str("a1b2c3d4-e5f6-7890-abcd-ef1234567897").unwrap();state.ble.write(&conn,pairing_key_char,&pairing_key).await.map_err(|e|format!("Failed to send pairing key: {}",e))?;}let _=state.ble.disconnect(&conn).await;Ok(()) }
#[tauri::command] async fn forget_device(state: State<'_, Arc<AppState>>, id:String)->Result<(),String>{state.session.forget_device(&id).await.map_err(|e|e.to_string())}
#[tauri::command] async fn calibrate_device(state: State<'_, Arc<AppState>>, id:String)->Result<CalibrationResultDto,String>{let uuid=uuid::Uuid::parse_str(&id).map_err(|e|format!("Invalid device id: {}",e))?;let device=state.session.load_device(uuid).await.map_err(|e|e.to_string())?.ok_or_else(||"Paired device not found".to_string())?;let service_uuid=uuid::Uuid::parse_str(SERVICE_UUID).unwrap();let info=PeripheralInfo{id:device.address.clone(),name:Some(device.name.clone()),pin:None,device_id:device.device_id.as_ref().and_then(|v|String::from_utf8(v.clone()).ok()),rssi:None,service_uuids:vec![service_uuid],raw_manufacturer_data:None};let conn=state.conn_mgr.get_or_connect(&state.ble,&info).await.map_err(|e|format!("Calibration BLE connect failed: {}",e))?;let mut samples=Vec::<i16>::with_capacity(20);for _ in 0..20{match state.ble.read_rssi(&conn).await{Ok(rssi) if (-127..=0).contains(&rssi)=>samples.push(rssi),Ok(rssi)=>warn!("Ignoring invalid calibration RSSI {}",rssi),Err(e)=>warn!("Calibration RSSI read failed: {}",e)}tokio::time::sleep(std::time::Duration::from_millis(300)).await;}if samples.len()<10{return Err(format!("Calibration failed: only {} valid RSSI samples",samples.len()));}let sum:i32=samples.iter().map(|v|*v as i32).sum();let avg=sum/(samples.len() as i32);let threshold=avg-15;state.session.update_baseline_rssi(uuid,avg as i16).await.map_err(|e|e.to_string())?;info!("Proximity calibration complete: device={} avg={} threshold={} samples={}",device.name,avg,threshold,samples.len());Ok(CalibrationResultDto{avg,threshold,samples:samples.len()})}
#[tauri::command] async fn start_daemon(state: State<'_, Arc<AppState>>)->Result<(),String>{let mut g=state.daemon.lock().unwrap();if g.is_some(){return Err("Daemon already running".into())}let (shutdown_tx,shutdown_rx)=watch::channel(());let daemon=Daemon::new(state.session.clone(),state.ble.clone(),state.platform.clone(),state.conn_mgr.clone());let h=tokio::spawn(async move{if let Err(e)=daemon.run(shutdown_rx).await{error!("Daemon error: {}",e)}});*g=Some((h,shutdown_tx));info!("Daemon started");Ok(())}
#[tauri::command] async fn stop_daemon(state: State<'_, Arc<AppState>>)->Result<(),String>{let h = { let mut g = state.daemon.lock().unwrap(); g.take().map(|(h, tx)| { let _ = tx.send(()); h }) }; if let Some(h) = h { let _ = h.await; info!("Daemon stopped"); } Ok(())}
#[cfg(target_os="windows")]
#[tauri::command] async fn set_windows_password(state: State<'_, Arc<AppState>>,password:String)->Result<(),String>{
    use wristkey_core::vault::KeyProtector;
    use wristkey_platform_win::WindowsKeyProtector;
    if password.is_empty() {
        return Err("Windows password cannot be empty.".into());
    }
    WindowsSecurity::validate_current_user_password(&password)?;
    let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?;
    let device=devices.first().ok_or("No paired device found. Pair a watch first.")?;
    let encrypted=WindowsKeyProtector.protect(password.as_bytes());
    state.session.set_device_password(device.id,encrypted).await.map_err(|e|e.to_string())?;
    // Best-effort: this app runs as the interactive user (unlike the
    // service), so USERDOMAIN\USERNAME here is exactly the account the
    // password just validated against. Recording it lets the credential
    // provider pick the matching tile on a multi-account sign-in screen
    // instead of always guessing at the first one in the list. A failure
    // here must never fail the password save -- the provider just falls
    // back to its old behavior.
    if let (Ok(domain), Ok(user)) = (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        if !domain.is_empty() && !user.is_empty() {
            let qualified = format!("{}\\{}", domain, user);
            let _ = state.session.set_device_username(device.id, &qualified).await;
        }
    }
    Ok(())
}
#[cfg(not(target_os="windows"))]
#[tauri::command] async fn set_windows_password(_state: State<'_, Arc<AppState>>,_password:String)->Result<(),String>{Err("Windows password storage is only available on Windows".into())}
#[cfg(target_os="windows")]
#[tauri::command] async fn clear_windows_password(state: State<'_, Arc<AppState>>)->Result<(),String>{let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?;let device=devices.first().ok_or("No paired device found. Pair a watch first.")?;state.session.clear_device_password(device.id).await.map_err(|e|e.to_string())}
#[cfg(not(target_os="windows"))]
#[tauri::command] async fn clear_windows_password()->Result<(),String>{Err("Windows password storage is only available on Windows".into())}
/// Sign-in session status + recent attempts, published by the service as files
/// (the app cannot open the service's admin-only pipe).
#[tauri::command] async fn get_session_status()->Result<serde_json::Value,String>{
    let files=wristkey_core::session_audit::SessionFiles::default_dir().ok_or("no data dir")?;
    Ok(serde_json::json!({"status":files.read_status(),"recent":files.recent(12)}))}
#[tauri::command] async fn get_config(state: State<'_, Arc<AppState>>)->Result<Config,String>{Ok(state.config.lock().unwrap().clone())}

/// Config file the app, the daemon and the credential provider all share.
fn config_file()->std::path::PathBuf{dirs::config_dir().unwrap_or_else(||std::path::PathBuf::from(".")).join("WristKey/config.toml")}

#[derive(serde::Serialize)] struct MsaConfigDto { msa_server_url: String, msa_token: String, msa_account: String, linked: bool, wristkey_id: Option<String> }
#[derive(serde::Deserialize)] struct MsaConfigInput { msa_server_url: String, msa_token: String, msa_account: String }

#[tauri::command] async fn get_msa_config(state: State<'_, Arc<AppState>>)->Result<MsaConfigDto,String>{
    let cfg=state.config.lock().unwrap().clone();
    Ok(MsaConfigDto{linked:false,wristkey_id:None,msa_server_url:cfg.msa_server_url,msa_token:cfg.msa_token,msa_account:cfg.msa_account})}

#[tauri::command] async fn set_msa_config(state: State<'_, Arc<AppState>>,cfg:MsaConfigInput)->Result<(),String>{
    {
        let mut guard=state.config.lock().unwrap();
        guard.msa_server_url=cfg.msa_server_url.trim().trim_end_matches('/').to_owned();
        guard.msa_token=cfg.msa_token.trim().to_owned();
        guard.msa_account=cfg.msa_account.trim().to_owned();
        let snapshot=guard.clone();
        drop(guard);
        if let Some(parent)=config_file().parent(){std::fs::create_dir_all(parent).ok();}
        snapshot.to_file(&config_file()).map_err(|e|e.to_string())?;
    }
    Ok(())}

/// Check the server and resolve this PC's own binding. Same call the daemon's
/// msa_status action makes, exposed so the GUI can show link state directly.
#[tauri::command] async fn check_msa_connection(state: State<'_, Arc<AppState>>)->Result<serde_json::Value,String>{
    let cfg=state.config.lock().unwrap().clone();
    if cfg.msa_server_url.is_empty(){return Ok(serde_json::json!({"status":"error","message":"msa server url is not configured"}))}
    let account=match cfg.msa_account.rsplit_once('\\'){Some((_,u))if !u.is_empty()=>u.to_owned(),_=>cfg.msa_account.clone()};
    if account.is_empty(){return Ok(serde_json::json!({"status":"error","message":"msa account is not configured"}))}
    let client=wristkey_core::MsaClient::new(cfg.msa_server_url,Some(cfg.msa_token).filter(|t|!t.is_empty()));
    match client.resolve_own_binding(&account).await{
        Ok(Some(b))=>Ok(serde_json::json!({"status":"success","linked":true,"binding":b})),
        Ok(None)=>Ok(serde_json::json!({"status":"success","linked":false,"msa_account":account})),
        Err(e)=>Ok(serde_json::json!({"status":"error","message":e.to_string()})),
    }}
/// Locate the `wristkey-msa` binary: next to the app, an explicit override,
/// or the repo layout used during development.
fn find_msa_exe()->Option<std::path::PathBuf>{
    let mut candidates:Vec<std::path::PathBuf>=Vec::new();
    if let Ok(exe)=std::env::current_exe(){if let Some(dir)=exe.parent(){candidates.push(dir.join("wristkey-msa.exe"));}}
    if let Ok(dir)=std::env::var("WRISTKEY_MSA_EXE"){candidates.push(std::path::PathBuf::from(dir));}
    if let Ok(dir)=std::env::var("WRISTKEY_MSA_DIR"){candidates.push(std::path::PathBuf::from(dir).join("wristkey-msa.exe"));}
    candidates.push(std::path::PathBuf::from("wristkey-msa.exe"));
    candidates.into_iter().find(|p|p.exists())
}

/// Child process slot for the MSA server. Held in a static so the tray/app can
/// stop what it started; the server is never spawned twice.
static MSA_SERVER:std::sync::OnceLock<std::sync::Mutex<Option<std::process::Child>>> = std::sync::OnceLock::new();
fn msa_server_slot()->&'static std::sync::Mutex<Option<std::process::Child>>{MSA_SERVER.get_or_init(||std::sync::Mutex::new(None))}

/// Start `wristkey-msa` as a child of the app.
///
/// `listen` defaults to 0.0.0.0: on purpose, because the watch is a different
/// device, so 127.0.0.1 would make the server unreachable for it. LAN mode
/// refuses anonymous writes, so an empty token is only useful for read-only
/// probing and is warned about.
#[tauri::command] async fn start_msa_server(listen:Option<String>,token:Option<String>)->Result<String,String>{
    let exe=find_msa_exe().ok_or_else(||"wristkey-msa.exe not found. Build it with server\\build-server.cmd build and put it next to WristKey.exe".to_string())?;
    let saved=wristkey_core::Config::from_file(&config_file()).unwrap_or_default();
    let listen=listen.map(|l|l.trim().to_owned()).filter(|l|!l.is_empty()).unwrap_or_else(||"0.0.0.0:8787".to_string());
    let token=token.map(|t|t.trim().to_owned()).filter(|t|!t.is_empty()).unwrap_or(saved.msa_token);
    {
        let mut slot=msa_server_slot().lock().unwrap();
        if let Some(child)=slot.as_mut(){if child.try_wait().ok().flatten().is_none(){return Err("MSA server is already running".into());}}
    }
    let mut cmd=std::process::Command::new(&exe);
    cmd.arg("--mode").arg("lan").arg("--listen").arg(&listen);
    if !token.is_empty(){cmd.arg("--token").arg(&token);}
    #[cfg(windows)]{use std::os::windows::process::CommandExt;cmd.creation_flags(0x08000000);} // CREATE_NO_WINDOW
    let child=cmd.spawn().map_err(|e|format!("failed to start {}: {}",exe.display(),e))?;
    let pid=child.id();
    *msa_server_slot().lock().unwrap()=Some(child);
    info!("MSA server started pid={} listen={} exe={}",pid,listen,exe.display());
    if token.is_empty(){warn!("MSA server started without a bearer token; set one in Settings or the watch cannot register");}
    Ok(format!("pid {} on {}",pid,listen))
}

#[tauri::command] async fn stop_msa_server()->Result<(),String>{
    let mut slot=msa_server_slot().lock().unwrap();
    match slot.as_mut(){
        Some(child)=>{let pid=child.id();child.kill().map_err(|e|format!("failed to stop MSA server: {}",e))?;*slot=None;info!("MSA server stopped pid={}",pid);Ok(())}
        None=>Ok(()),
    }
}

#[tauri::command] async fn msa_server_status()->Result<serde_json::Value,String>{
    let running={
        let mut slot=msa_server_slot().lock().unwrap();
        match slot.as_mut(){
            // Reap an exited child so the GUI reflects reality instead of a stale handle.
            Some(child)=>matches!(child.try_wait(),Ok(None)),
            None=>false,
        }
    };
    Ok(serde_json::json!({"running":running,"executable":find_msa_exe().map(|p|p.display().to_string())}))
}

/// Return this PC's first non-loopback IPv4 address so the watch can be told
/// where to reach the LAN server without the user typing an IP by hand.
#[tauri::command] async fn get_local_lan_address()->Result<String,String>{
    // Connect to a public DNS and read the local socket address — this gives
    // the interface IP the watch should use to reach this PC on the LAN.
    match std::net::UdpSocket::bind("0.0.0.0:0") {
        Ok(sock) => {
            if sock.connect("1.1.1.1:53").is_ok() {
                if let Ok(local) = sock.local_addr() {
                    if let std::net::SocketAddr::V4(v4) = local {
                        let ip = v4.ip();
                        if !ip.is_loopback() && !ip.is_unspecified() {
                            return Ok(ip.to_string());
                        }
                    }
                }
            }
        }
        Err(_) => {}
    }
    Err("no LAN IPv4 address found".to_string())
}

/// Auto-generate a LAN bearer token if none is stored, then return the token
/// and the server listen address so the watch UI can pre-fill LAN settings.
#[tauri::command] async fn get_lan_bootstrap(state: State<'_, Arc<AppState>>)->Result<serde_json::Value,String>{
    let mut cfg = state.config.lock().unwrap().clone();
    if cfg.msa_token.is_empty() {
        // Random 32-hex token (16 bytes).
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        cfg.msa_token = hex::encode(bytes);
        let _ = cfg.to_file(&config_file());
    }
    let listen = if cfg.msa_server_url.is_empty() { "0.0.0.0:8787".to_string() } else {
        cfg.msa_server_url.trim_end_matches('/').to_owned()
    };
    let token = cfg.msa_token.clone();
    let pc_name = get_pc_name();
    let account = cfg.msa_account.clone();
    *state.config.lock().unwrap() = cfg;
    Ok(serde_json::json!({
        "token": token,
        "listen": listen,
        "pc_name": pc_name,
        "account": account,
    }))
}

#[cfg(target_os="windows")]
fn find_credential_provider_dll(app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(resolved)=WindowsSecurity::resolve_credential_provider_dll(){candidates.push(resolved);}
    if let Ok(exe)=std::env::current_exe(){if let Some(d)=exe.parent(){candidates.push(d.join("WristKeyCredentialProvider.dll"));}}
    if let Ok(rd)=app.path().resource_dir(){candidates.push(rd.join("_up_").join("_up_").join("crates").join("credential-provider").join("bin").join("Release").join("net48").join("WristKeyCredentialProvider.dll"));}
    candidates.push(std::path::PathBuf::from(r"C:\Program Files\WristKey\WristKeyCredentialProvider.dll"));
    // PulseUnlock CP build locations
    candidates.push(std::path::PathBuf::from(r"C:\Users\serge\Desktop\src\target\release\wristkey_credential_provider.dll"));
    candidates.push(std::path::PathBuf::from(r"C:\Users\serge\Desktop\src\wristkey_credential_provider.dll"));
    candidates.into_iter().find(|p|p.exists())
}
/// Wi-Fi (LAN) server state published by the service (`wifi_status.json`): port, PC fingerprint,
/// pairing code while a window is open, paired devices. `fresh` = written within the last 5 s.
#[tauri::command] async fn get_wifi_status()->Result<serde_json::Value,String>{
    let files=wristkey_core::session_audit::SessionFiles::default_dir().ok_or("no data dir")?;
    let path=files.dir().join("wifi_status.json");
    let fresh=std::fs::metadata(&path).and_then(|m|m.modified()).ok()
        .and_then(|t|t.elapsed().ok()).map(|d|d.as_secs()<5).unwrap_or(false);
    let mut v:serde_json::Value=std::fs::read(&path).ok().and_then(|b|serde_json::from_slice(&b).ok())
        .unwrap_or_else(||serde_json::json!({"enabled":false}));
    v["fresh"]=serde_json::json!(fresh);
    Ok(v)}
/// Wi-Fi settings/pairing go through the service's admin-only pipe, so the app relaunches itself
/// elevated (`--wifi-admin <pair_start|pair_stop|remove <fingerprint>|enable [port]|disable>`).
#[cfg(target_os="windows")]
#[tauri::command] async fn wifi_admin(action:String,arg:Option<String>)->Result<String,String>{
    if !matches!(action.as_str(),"pair_start"|"pair_stop"|"remove"|"enable"|"disable") {return Err("unknown action".into());}
    let mut args:Vec<String>=vec!["--wifi-admin".into(),action];
    if let Some(a)=arg { if !a.chars().all(|c|c.is_ascii_alphanumeric()) {return Err("bad argument".into());} args.push(a); }
    let refs:Vec<&str>=args.iter().map(|s|s.as_str()).collect();
    if WindowsSecurity::relaunch_elevated(&refs){Ok("elevating".into())}else{Err("Administrator rights are required and the elevation prompt was cancelled or failed.".into())}}
#[cfg(not(target_os="windows"))]
#[tauri::command] async fn wifi_admin(_action:String,_arg:Option<String>)->Result<String,String>{Err("Wi-Fi server administration is only available on Windows".into())}

// Install is one button in the app: if we're not elevated, relaunch
// ourselves with a UAC prompt (`--register-cp`, handled in main() below)
// instead of failing outright. The elevated child does the CLSID/registry
// work, removes known duplicate tile registrations, points the Credential
// Provider DLL at this exe via HKLM\Software\WristKey\ExePath, and the
// DLL's own DllRegisterServer installs/starts the background service from
// there -- so clicking this one button is the whole setup, no scripts.
#[cfg(target_os="windows")]
#[tauri::command] async fn register_credential_provider(app: tauri::AppHandle)->Result<String,String>{
    let dll=find_credential_provider_dll(&app).ok_or_else(||"Credential Provider DLL not found. Build it first (see windows-credential-provider/README_V2.md).".to_string())?;
    if !service::win_service::is_elevated() {
        return if WindowsSecurity::relaunch_elevated(&["--register-cp", dll.to_string_lossy().as_ref()]) {
            Ok("elevating".into())
        } else {
            Err("Administrator rights are required and the elevation prompt was cancelled or failed. Try again and approve the UAC prompt.".into())
        };
    }
    WindowsSecurity::register_credential_provider(dll.to_string_lossy().as_ref()).map(|_| "done".to_string())
}
#[cfg(not(target_os="windows"))]
#[tauri::command] async fn register_credential_provider()->Result<String,String>{Err("Credential Provider is only available on Windows".into())}
#[cfg(target_os="windows")]
#[tauri::command] async fn fix_signin_tiles(app: tauri::AppHandle)->Result<String,String>{
    let dll=find_credential_provider_dll(&app).ok_or_else(||"Credential Provider DLL not found. Build it first (see windows-credential-provider/README_V2.md or PulseUnlock src).".to_string())?;
    if !service::win_service::is_elevated() {
        return if WindowsSecurity::relaunch_elevated(&["--fix-signin-tiles", dll.to_string_lossy().as_ref()]) {
            Ok("elevating".into())
        } else {
            Err("Administrator rights are required and the elevation prompt was cancelled or failed.".into())
        };
    }
    WindowsSecurity::fix_signin_tiles(dll.to_string_lossy().as_ref()).map(|_| "done".to_string())
}

#[cfg(target_os="windows")]
#[tauri::command] async fn unregister_credential_provider()->Result<String,String>{
    if !service::win_service::is_elevated() {
        return if WindowsSecurity::relaunch_elevated(&["--unregister-cp"]) {
            Ok("elevating".into())
        } else {
            Err("Administrator rights are required and the elevation prompt was cancelled or failed.".into())
        };
    }
    WindowsSecurity::unregister_credential_provider()?;
    let _ = service::win_service::uninstall_service();
    Ok("done".into())
}
#[cfg(not(target_os="windows"))]
#[tauri::command] async fn unregister_credential_provider()->Result<String,String>{Err("Credential Provider is only available on Windows".into())}

#[cfg(not(target_os="windows"))]
#[tauri::command] async fn fix_signin_tiles()->Result<String,String>{Err("Credential Provider is only available on Windows".into())}

#[tauri::command] async fn get_cp_registered()->Result<bool,String>{
    #[cfg(target_os = "windows")]
    { return Ok(WindowsSecurity::is_credential_provider_registered()); }
    #[cfg(not(target_os = "windows"))]
    { Ok(false) }
}

#[cfg(target_os="windows")]
#[tauri::command] async fn set_cp_registered(enable: bool)->Result<(),String>{
    if enable {
        return Err("Use Register Credential Provider button instead.".into());
    } else {
        WindowsSecurity::unregister_credential_provider()
    }
}

#[cfg(not(target_os="windows"))]
#[tauri::command] async fn set_cp_registered(_enable: bool)->Result<(),String>{Err("Credential Provider is only available on Windows".into())}
#[tauri::command] async fn update_config(state: State<'_, Arc<AppState>>,new_config:Config)->Result<(),String>{
    // Persist, otherwise LAN/MSA settings are lost on restart: the daemon and
    // the credential provider read this same file instead of in-memory state.
    if let Some(parent)=config_file().parent(){std::fs::create_dir_all(parent).ok();}
    new_config.to_file(&config_file()).map_err(|e|e.to_string())?;
    *state.config.lock().unwrap()=new_config;Ok(())}
#[tauri::command] async fn set_config(state: State<'_, Arc<AppState>>,config:Config)->Result<(),String>{update_config(state,config).await}
#[tauri::command] async fn get_logs()->Result<Vec<String>,String>{use std::fs;let log_dir=LOG_DIR.get().ok_or("log dir not initialized")?;let mut lines=Vec::new();for i in (0..=5).rev(){let path=if i==0{log_dir.join("wristkey.log")}else{log_dir.join(format!("wristkey.log.{}",i))};if path.exists(){if let Ok(content)=fs::read_to_string(&path){for line in content.lines().rev(){lines.push(line.to_string());}}}}Ok(lines)}
#[derive(serde::Deserialize)] struct TrainTouchRequest { x: f64, y: f64 }
#[derive(serde::Serialize)] struct TouchStatusDto { trained: bool, x: Option<f64>, y: Option<f64> }
#[derive(serde::Serialize, Clone)] struct TrainingStatusDto { state: String, countdown: Option<i32>, samples: Option<i32>, zone_rssi: Option<i32>, rssi: Option<i32> }
#[tauri::command] async fn train_pc_touch(state: State<'_, Arc<AppState>>, req: TrainTouchRequest)->Result<(),String>{let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?;let device_id=devices.first().map(|d|d.id.to_string()).unwrap_or_else(||"default".to_string());state.session.save_touch_point(&device_id,&TouchPoint{x:req.x,y:req.y}).await.map_err(|e|e.to_string())?;info!("PC touch point trained: ({},{}) for device {}",req.x,req.y,device_id);Ok(())}
#[tauri::command] async fn get_pc_touch_status(state: State<'_, Arc<AppState>>)->Result<TouchStatusDto,String>{let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?;let device_id=devices.first().map(|d|d.id.to_string()).unwrap_or_else(||"default".to_string());match state.session.load_touch_point(&device_id).await.map_err(|e|e.to_string())?{Some(p)=>Ok(TouchStatusDto{trained:true,x:Some(p.x),y:Some(p.y)}),None=>Ok(TouchStatusDto{trained:false,x:None,y:None})}}
#[tauri::command] async fn clear_pc_touch(state: State<'_, Arc<AppState>>)->Result<(),String>{let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?;let device_id=devices.first().map(|d|d.id.to_string()).unwrap_or_else(||"default".to_string());state.session.delete_touch_point(&device_id).await.map_err(|e|e.to_string())?;info!("PC touch point cleared for device {}",device_id);Ok(())}
#[tauri::command] async fn verify_pc_touch(state: State<'_, Arc<AppState>>, x:f64, y:f64)->Result<bool,String>{let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?;let device_id=devices.first().map(|d|d.id.to_string()).unwrap_or_else(||"default".to_string());match state.session.load_touch_point(&device_id).await.map_err(|e|e.to_string())?{Some(trained)=>Ok(SessionManager::verify_touch_point(&trained,&TouchPoint{x,y},PC_TOUCH_TOLERANCE)),None=>Ok(true)}}

static TRAINING_STATE: std::sync::OnceLock<std::sync::Mutex<TrainingStatusDto>> = std::sync::OnceLock::new();

#[tauri::command] async fn start_watch_training(state: State<'_, Arc<AppState>>)->Result<(),String>{let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?;let device=devices.first().ok_or("No paired device")?;let service_uuid=uuid::Uuid::parse_str(SERVICE_UUID).map_err(|e|e.to_string())?;let training_uuid=uuid::Uuid::parse_str(TRAINING_CONTROL_CHAR).map_err(|e|e.to_string())?;let info=PeripheralInfo{id:device.address.clone(),name:Some(device.name.clone()),pin:None,device_id:device.device_id.as_ref().and_then(|v|String::from_utf8(v.clone()).ok()),rssi:None,service_uuids:vec![service_uuid],raw_manufacturer_data:None};let conn=state.conn_mgr.get_or_connect(&state.ble,&info).await.map_err(|e|format!("BLE connect failed: {}",e))?;state.ble.write(&conn,training_uuid,b"{\"action\":\"start_training\"}").await.map_err(|e|format!("BLE write failed: {}",e))?;info!("Sent start_training to watch");Ok(())}

#[tauri::command] async fn subscribe_watch_training(state: State<'_, Arc<AppState>>)->Result<(),String>{let devices=state.session.list_paired_devices().await.map_err(|e|e.to_string())?;let device=devices.first().ok_or("No paired device")?;let service_uuid=uuid::Uuid::parse_str(SERVICE_UUID).map_err(|e|e.to_string())?;let training_uuid=uuid::Uuid::parse_str(TRAINING_CONTROL_CHAR).map_err(|e|e.to_string())?;let info=PeripheralInfo{id:device.address.clone(),name:Some(device.name.clone()),pin:None,device_id:device.device_id.as_ref().and_then(|v|String::from_utf8(v.clone()).ok()),rssi:None,service_uuids:vec![service_uuid],raw_manufacturer_data:None};let conn=state.conn_mgr.get_or_connect(&state.ble,&info).await.map_err(|e|format!("BLE connect failed: {}",e))?;let mut rx=state.ble.notify(&conn,training_uuid).await.map_err(|e|format!("BLE subscribe failed: {}",e))?;let state_store=TRAINING_STATE.get_or_init(||std::sync::Mutex::new(TrainingStatusDto{state:"idle".into(),countdown:None,samples:None,zone_rssi:None,rssi:None}));tokio::spawn(async move{while let Ok(data)=rx.recv().await{if let Ok(json)=serde_json::from_slice::<serde_json::Value>(&data){let mut s=state_store.lock().unwrap();s.state=json.get("state").and_then(|v|v.as_str()).unwrap_or("unknown").to_string();s.countdown=json.get("countdown").and_then(|v|v.as_i64()).map(|v|v as i32);s.samples=json.get("samples").and_then(|v|v.as_i64()).map(|v|v as i32);s.zone_rssi=json.get("zone_rssi").and_then(|v|v.as_i64()).map(|v|v as i32);s.rssi=json.get("rssi").and_then(|v|v.as_i64()).map(|v|v as i32);info!("Watch training state: {} countdown={:?} samples={:?} zone_rssi={:?} rssi={:?}",s.state,s.countdown,s.samples,s.zone_rssi,s.rssi)}}});Ok(())}

#[tauri::command] async fn get_watch_training_status()->Result<TrainingStatusDto,String>{let store=TRAINING_STATE.get_or_init(||std::sync::Mutex::new(TrainingStatusDto{state:"idle".into(),countdown:None,samples:None,zone_rssi:None,rssi:None}));Ok(store.lock().unwrap().clone())} 
mod log_rolling;
#[cfg(windows)] mod service;

#[cfg(windows)]
#[tauri::command]
async fn install_windows_service() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    service::win_service::install_service(exe.to_string_lossy().as_ref())?;
    Ok("Service installed successfully".into())
}

#[cfg(not(windows))]
#[tauri::command]
async fn install_windows_service() -> Result<String, String> { Err("Windows service is only available on Windows".into()) }

#[cfg(windows)]
#[tauri::command]
async fn uninstall_windows_service() -> Result<String, String> {
    service::win_service::uninstall_service()?;
    Ok("Service uninstalled successfully".into())
}

#[cfg(not(windows))]
#[tauri::command]
async fn uninstall_windows_service() -> Result<String, String> { Err("Windows service is only available on Windows".into()) }

#[cfg(windows)]
#[tauri::command]
async fn get_windows_service_status() -> Result<String, String> {
    service::win_service::get_service_status()
}

#[cfg(not(windows))]
#[tauri::command]
async fn get_windows_service_status() -> Result<String, String> { Ok("N/A (not Windows)".into()) }

#[tokio::main]
async fn main() {
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().collect();
        // Elevated helpers: the app passes the DLL path it already found as the
        // argument after the flag (the child's own search can miss it, e.g. an
        // installed exe has no repo layout to walk up). Results go to a message
        // box + %ProgramData%\WristKey\setup.log because this is a GUI-subsystem
        // exe and stdout is invisible.
        let flag_arg = |flag: &str| -> Option<std::path::PathBuf> {
            args.iter().position(|a| a == flag)
                .and_then(|i| args.get(i + 1))
                .filter(|a| !a.starts_with("--"))
                .map(std::path::PathBuf::from)
                .filter(|p| p.exists())
                .or_else(WindowsSecurity::resolve_credential_provider_dll)
        };
        if args.iter().any(|a| a == "--register-cp") {
            let title = "WristKey: Credential Provider";
            match flag_arg("--register-cp") {
                Some(dll) => match WindowsSecurity::register_credential_provider(dll.to_string_lossy().as_ref()) {
                    Ok(()) => { WindowsSecurity::report_elevated_result(title, true, "Registered. Lock the PC (Win+L) and check Sign-in options for the WristKey tile."); std::process::exit(0); }
                    Err(e) => { WindowsSecurity::report_elevated_result(title, false, &e); std::process::exit(1); }
                },
                None => { WindowsSecurity::report_elevated_result(title, false, "WristKeyCredentialProvider.dll not found. Build it with build-dll.cmd first."); std::process::exit(2); }
            }
        }
        // Elevated helper invocation for the "unregister" button in the app
        // (see unregister_credential_provider's relaunch_elevated call):
        // removes the COM/CLSID registration and the background service.
        if args.iter().any(|a| a == "--unregister-cp") {
            let cp_result = WindowsSecurity::unregister_credential_provider();
            let svc = service::win_service::uninstall_service();
            let title = "WristKey: unregister";
            match cp_result {
                Ok(()) => {
                    let note = match svc { Ok(_) => String::new(), Err(e) => format!(" (service removal: {})", e) };
                    WindowsSecurity::report_elevated_result(title, true, &format!("Credential Provider and service unregistered.{}", note));
                    std::process::exit(0);
                }
                Err(e) => { WindowsSecurity::report_elevated_result(title, false, &e); std::process::exit(1); }
            }
        }
        if let Some(i) = args.iter().position(|a| a == "--wifi-admin") {
            use std::io::{BufRead, Write};
            let title = "WristKey: Wi-Fi";
            let action = args.get(i + 1).map(|s| s.as_str()).unwrap_or("");
            let arg = args.get(i + 2).map(|s| s.as_str());
            let req = match (action, arg) {
                ("pair_start", _) => serde_json::json!({"action":"wifi_pair_start"}),
                ("pair_stop", _) => serde_json::json!({"action":"wifi_pair_stop"}),
                ("remove", Some(fp)) => serde_json::json!({"action":"wifi_peer_remove","fingerprint":fp}),
                ("enable", port) => serde_json::json!({"action":"wifi_configure","enabled":true,"port":port.and_then(|p|p.parse::<u64>().ok())}),
                ("disable", _) => serde_json::json!({"action":"wifi_configure","enabled":false}),
                _ => { WindowsSecurity::report_elevated_result(title, false, "bad arguments"); std::process::exit(2); }
            };
            let outcome = (|| -> Result<serde_json::Value, String> {
                let f = std::fs::OpenOptions::new().read(true).write(true).open(r"\\.\pipe\wristkey")
                    .map_err(|e| format!("cannot reach the WristKey service ({}). Is it running?", e))?;
                let mut w = &f;
                w.write_all(format!("{}\n", req).as_bytes()).map_err(|e| e.to_string())?;
                let mut line = String::new();
                std::io::BufReader::new(&f).read_line(&mut line).map_err(|e| e.to_string())?;
                serde_json::from_str(line.trim()).map_err(|e| e.to_string())
            })();
            match outcome {
                Ok(v) if v["status"] == "success" => {
                    if v["restart_required"] == true { WindowsSecurity::report_elevated_result(title, true, "Saved. Restart the WristKey service to apply (disable / port change)."); }
                    std::process::exit(0);
                }
                Ok(v) => { WindowsSecurity::report_elevated_result(title, false, v["message"].as_str().unwrap_or("service refused the request")); std::process::exit(1); }
                Err(e) => { WindowsSecurity::report_elevated_result(title, false, &e); std::process::exit(1); }
            }
        }
        if args.iter().any(|a| a == "--fix-signin-tiles") {
            let title = "WristKey: sign-in tiles";
            match flag_arg("--fix-signin-tiles") {
                Some(dll) => match WindowsSecurity::fix_signin_tiles(dll.to_string_lossy().as_ref()) {
                    Ok(()) => { WindowsSecurity::report_elevated_result(title, true, "Sign-in tiles repaired."); std::process::exit(0); }
                    Err(e) => { WindowsSecurity::report_elevated_result(title, false, &e); std::process::exit(1); }
                },
                None => { WindowsSecurity::report_elevated_result(title, false, "WristKeyCredentialProvider.dll not found."); std::process::exit(2); }
            }
        }
        if args.iter().any(|a| a == "--service") {
            if let Some(i) = args.iter().position(|a| a == "--data-dir") {
                if let Some(dir) = args.get(i + 1) {
                    std::env::set_var("WRISTKEY_DATA_DIR", dir);
                }
            }
            service::win_service::start_service_dispatcher();
            return;
        }
    }

    let log_dir = std::env::var("WRISTKEY_LOG_DIR")
        .map(|s| std::path::PathBuf::from(s))
        .unwrap_or_else(|_| {
            let mut p = dirs::data_local_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            p.push("WristKey/logs");
            p
        });std::fs::create_dir_all(&log_dir).ok();LOG_DIR.set(log_dir.clone()).ok();let writer=log_rolling::RollingWriter::new(&log_dir.join("wristkey.log"),20*1024*1024,5).expect("failed to open log file");let(non_blocking,_guard)=tracing_appender::non_blocking(writer);tracing_subscriber::fmt().with_writer(non_blocking).with_ansi(false).with_level(true).with_target(true).init();info!("WristKey starting up...");let config=Config::from_file(&dirs::config_dir().unwrap_or_else(||std::path::PathBuf::from(".")).join("WristKey/config.toml")).unwrap_or_default();let storage:Arc<dyn wristkey_core::Storage>=match SqliteStorage::open_default(){Ok(storage)=>{info!("Persistent SQLite storage opened; paired watches will survive desktop restarts");Arc::new(storage)},Err(e)=>{error!("Failed to open persistent SQLite storage: {}",e);return;}};let crypto=Arc::new(EcdsaP256Crypto);let session=Arc::new(SessionManager::new(crypto,storage));match session.dedupe_devices().await{Ok(n)if n>0=>info!("Removed {} duplicate watch record(s)",n),Ok(_)=>{},Err(e)=>warn!("Duplicate cleanup failed: {}",e)}let platform=create_platform_adapter(session.clone());let ble:Arc<dyn BleAdapter>=match BtleplugAdapter::new().await{Ok(a)=>Arc::new(a),Err(e)=>{warn!("BLE adapter unavailable, running without BLE: {}",e);Arc::new(NullBleAdapter)}};let conn_mgr=Arc::new(ConnectionManager::new());let app_state=Arc::new(AppState{session:session.clone(),config:Arc::new(Mutex::new(config)),daemon:Arc::new(Mutex::new(None)),platform,ble,conn_mgr:conn_mgr.clone(),proximity:Arc::new(Mutex::new(ProximityDiagnostics::default()))});
#[cfg(windows)]{
    let _ = ensure_windows_service();
}
#[cfg(windows)]{
    if let Err(e) = WindowsSecurity::ensure_auto_start() {
        warn!("Failed to add WristKey to Windows startup: {}", e);
    }
}
#[cfg(windows)]{
    // Credential Provider installation is explicit only. Do not mutate
    // Windows logon registration or trigger UAC on every app startup.
    if service::win_service::is_elevated() {
        if let Err(e) = service::win_service::try_start_service() {
            warn!("Service auto-start: {}", e);
        }
    }
}tauri::Builder::default().manage(app_state).invoke_handler(tauri::generate_handler![get_session_status,get_wifi_status,wifi_admin,get_status,get_paired_devices,get_proximity_status,scan_devices,pair_device,forget_device,calibrate_device,start_daemon,stop_daemon,set_windows_password,clear_windows_password,get_config,update_config,set_config,get_msa_config,set_msa_config,check_msa_connection,start_msa_server,stop_msa_server,msa_server_status,get_logs,get_log_dir,lock_screen,register_credential_provider,unregister_credential_provider,train_pc_touch,get_pc_touch_status,clear_pc_touch,verify_pc_touch,start_watch_training,subscribe_watch_training,get_watch_training_status,install_windows_service,uninstall_windows_service,get_windows_service_status,get_local_lan_address,get_lan_bootstrap,fix_signin_tiles,get_cp_registered,set_cp_registered]).setup(|app|{let s:tauri::State<Arc<AppState>>=app.state();let session=s.session.clone();let ble=s.ble.clone();let platform=s.platform.clone();let conn_mgr=s.conn_mgr.clone();#[cfg(windows)]let service_running=service::win_service::get_service_status().map(|st|st=="Running"||st=="StartPending").unwrap_or(false);#[cfg(not(windows))]let service_running=false;if service_running{info!("Windows service is running; skipping in-process daemon to avoid pipe/BLE conflict")}else{tauri::async_runtime::spawn(async move{let (_shutdown_tx,shutdown_rx)=watch::channel(());let daemon=Daemon::new(session,ble,platform,conn_mgr);if let Err(e)=daemon.run(shutdown_rx).await{error!("Background daemon error: {}",e)}});}let handle=app.handle().clone();let quit_item=MenuItem::with_id(&handle,"quit","Quit",true,None::<&str>)?;let menu=Menu::with_items(&handle,&[&PredefinedMenuItem::separator(&handle)?,&quit_item])?;let _tray=TrayIconBuilder::new().icon(handle.default_window_icon().unwrap().clone()).menu(&menu).on_menu_event(|app,event|{if event.id().as_ref()=="quit"{app.exit(0)}}).on_tray_icon_event(|tray,event|{if matches!(event, TrayIconEvent::DoubleClick { .. }) {let app=tray.app_handle();if let Some(window)=app.get_webview_window("main"){let _=window.show();let _=window.set_focus();}}}).build(&handle)?;Ok(())}).on_window_event(|window,event|{if let tauri::WindowEvent::CloseRequested{api,..}=event{window.hide().ok();api.prevent_close()}}).build(tauri::generate_context!()).expect("error while running tauri application").run(|_app_handle,event|{if let RunEvent::ExitRequested{api,..}=event{api.prevent_exit()}});}
