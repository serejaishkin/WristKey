//! WristKey daemon -- proximity detection, crypto unlock, and auto-lock.

pub mod conn_mgr;
pub use conn_mgr::ConnectionManager;
use std::sync::Arc;
use std::time::Duration;

/// When the paired watch was last seen in range (BLE link up AND smoothed
/// RSSI above the unlock threshold). Written by the proximity loop, read by
/// the pipe's `proximity` action so the credential provider can start the
/// unlock on its own. Purely a hint: it never authenticates anything -- the
/// watch must still sign a fresh challenge.
static LAST_IN_RANGE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
const PRESENCE_FRESH_SECS: u64 = 8;

/// Watch-assisted sign-in session (see docs/AUTOLOGIN_DESIGN.md). Events come
/// from pipe handlers and the driver; only the driver performs BLE IO.
static HUB: std::sync::OnceLock<std::sync::Mutex<wristkey_core::unlock_session::Hub>> = std::sync::OnceLock::new();

fn hub() -> std::sync::MutexGuard<'static, wristkey_core::unlock_session::Hub> {
    HUB.get_or_init(|| std::sync::Mutex::new(wristkey_core::unlock_session::Hub::new(Default::default())))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Dev/test only: WRISTKEY_MOCK_WATCH=1 in the service's environment lets
/// `wristkeyctl mock ...` stand in for the watch (no BLE pre-auth is started).
fn mock_enabled() -> bool {
    std::env::var_os("WRISTKEY_MOCK_WATCH").map_or(false, |v| v == "1")
}

/// 0 = real presence, 1 = forced present, 2 = forced absent.
static MOCK_PRESENCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn resolve_mode(c: &wristkey_core::Config) -> wristkey_core::unlock_session::UnlockMode {
    if c.auto_unlock && c.auto_unlock_on_resume { c.unlock_mode } else { wristkey_core::unlock_session::UnlockMode::Manual }
}

/// Status snapshot + audit trail for the (non-elevated) app; see core::session_audit.
fn files() -> Option<&'static wristkey_core::session_audit::SessionFiles> {
    static F: std::sync::OnceLock<Option<wristkey_core::session_audit::SessionFiles>> = std::sync::OnceLock::new();
    F.get_or_init(wristkey_core::session_audit::SessionFiles::default_dir).as_ref()
}

fn audit(event: &str, detail: &str) {
    if let Some(f) = files() { f.audit(event, detail); }
}

fn snapshot_json(s: &wristkey_core::unlock_session::Snapshot) -> serde_json::Value {
    serde_json::json!({
        "status": "success",
        "state": s.state,
        "grant_id": s.grant_id,
        "mode": serde_json::to_value(s.mode).unwrap_or(serde_json::Value::Null),
        "present": s.present,
        "failures": s.failures,
        "remaining_secs": s.remaining_secs,
    })
}

/// True once the watch has been seen nearby since the last lock. Gate for
/// lock-on-leave: without it a watch app that never connects would make the
/// PC lock itself every few seconds.
static SEEN_NEAR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called by the Windows service when the interactive session is locked
/// (WTS_SESSION_LOCK) or unlocked (WTS_SESSION_UNLOCK).
pub fn session_lock_changed(locked: bool) {
    let mut h = hub();
    if locked {
        h.handle(wristkey_core::unlock_session::Event::UserLocked);
        audit("session_lock", "WTS lock");
    } else {
        h.handle(wristkey_core::unlock_session::Event::PasswordLogin);
        audit("session_unlock", "WTS unlock");
    }
}

fn set_in_range(in_range: bool) {
    if in_range { SEEN_NEAR.store(true, std::sync::atomic::Ordering::Relaxed); }
    if let Ok(mut g) = LAST_IN_RANGE.lock() {
        if in_range { *g = Some(std::time::Instant::now()); } else { *g = None; }
    }
}

fn watch_in_range() -> bool {
    LAST_IN_RANGE.lock().ok().and_then(|g| *g)
        .map_or(false, |t| t.elapsed() < Duration::from_secs(PRESENCE_FRESH_SECS))
}
use tokio::sync::{Mutex, watch};
use tokio::time::{interval, timeout, sleep};
use tracing::{info, warn, debug};
use uuid::Uuid;

use wristkey_core::{
    SessionManager, PlatformSecurity, Response,
    Result, WristKeyError, RssiSmoother, CryptoEngine,
};
use wristkey_core::MsaClient;
use wristkey_ble::{BleAdapter, Connection, PeripheralInfo};

const SERVICE_UUID: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567890";
const CHALLENGE_CHAR: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567891";
const RESPONSE_CHAR: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567892";
// The watch sends its explicit refusal ~10s after a challenge it cannot
// confirm. The PC must wait LONGER than that to ever see it (10s vs 10s was
// a guaranteed race that failed every unlock whose user was not already
// present). A 65-byte signed answer arrives in milliseconds when motion is
// recent, so this window only matters for negative answers.
const RESPONSE_WAIT_SECS: u64 = 25;

/// Wi-Fi link hub (mutual TLS, pinned fingerprints); started once if enabled in the config.
static WIFI: std::sync::OnceLock<wristkey_net::LinkHub> = std::sync::OnceLock::new();

/// RFCOMM link hub (links are pushed by the Windows RFCOMM acceptor).
static RFCOMM: std::sync::OnceLock<std::sync::Arc<wristkey_net::LinkHub>> = std::sync::OnceLock::new();

#[cfg(all(windows, feature = "rfcomm"))]
mod rfcomm_win;

async fn start_rfcomm(config: &wristkey_core::Config) {
    if !config.rfcomm_enabled || RFCOMM.get().is_some() { return; }
    #[cfg(all(windows, feature = "rfcomm"))]
    {
        let hub = std::sync::Arc::new(wristkey_net::LinkHub::new());
        match rfcomm_win::start(hub.clone()).await {
            Ok(()) => { let _ = RFCOMM.set(hub); }
            Err(e) => warn!("rfcomm: could not start: {}", e),
        }
    }
    #[cfg(not(all(windows, feature = "rfcomm")))]
    warn!("rfcomm_enabled is set but this build has no RFCOMM support (build with --features rfcomm on Windows)");
}

/// Everything the pipe/UI needs about the Wi-Fi server.
pub struct WifiCtx {
    pub pairing: std::sync::Arc<wristkey_net::Pairing>,
    pub peers: std::sync::Arc<wristkey_net::PeerStore>,
    pub fingerprint: String,
    pub port: u16,
}
static WIFI_CTX: std::sync::OnceLock<WifiCtx> = std::sync::OnceLock::new();

/// This PC's LAN address as the OS would route to the internet (no packets are sent).
fn local_ip() -> Option<String> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("8.8.8.8:80").ok()?;
    Some(s.local_addr().ok()?.ip().to_string())
}

fn wifi_status_json() -> serde_json::Value {
    let Some(c) = WIFI_CTX.get() else { return serde_json::json!({"status":"success","enabled":false,"configured": wifi_settings_file().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice::<WifiSettings>(&b).ok()).map(|w| w.enabled).unwrap_or(false)}) };
    serde_json::json!({
        "status": "success", "enabled": true, "port": c.port, "fingerprint": c.fingerprint,
        "address": local_ip(), "pairing_remaining": c.pairing.remaining_secs(),
        "peers": c.peers.list().iter().map(|p| serde_json::json!({"fingerprint": p.fingerprint, "name": p.name, "added": p.added_unix})).collect::<Vec<_>>(),
    })
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy)]
struct WifiSettings { enabled: bool, port: u16 }

fn wifi_settings_file() -> Option<std::path::PathBuf> {
    wristkey_core::session_audit::SessionFiles::default_dir().map(|f| f.dir().join("wifi_config.json"))
}

/// `wifi_config.json` (written by the elevated settings helper through the pipe) wins over config.toml.
fn load_wifi_settings(config: &wristkey_core::Config) -> WifiSettings {
    wifi_settings_file()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(WifiSettings { enabled: config.wifi_enabled, port: config.wifi_port })
}

/// Publish Wi-Fi state for the app (the app cannot use the admin-only pipe; see get_session_status).
pub fn publish_wifi_status() {
    let Some(files) = wristkey_core::session_audit::SessionFiles::default_dir() else { return };
    let mut v = wifi_status_json();
    if let Some(c) = WIFI_CTX.get() {
        if let Some(code) = c.pairing.current_code() { v["code"] = serde_json::json!(code); }
    }
    let path = files.dir().join("wifi_status.json");
    let tmp = files.dir().join("wifi_status.json.tmp");
    if let Ok(b) = serde_json::to_vec(&v) { if std::fs::write(&tmp, b).is_ok() { let _ = std::fs::rename(&tmp, &path); } }
}

async fn start_wifi(config: &wristkey_core::Config) {
    let settings = load_wifi_settings(config);
    if !settings.enabled || WIFI.get().is_some() { return; }
    let Some(files) = wristkey_core::session_audit::SessionFiles::default_dir() else { warn!("wifi: no data dir"); return; };
    let id = match wristkey_net::Identity::load_or_create(files.dir(), "wristkey-pc") {
        Ok(id) => id,
        Err(e) => { warn!("wifi: identity failed: {}", e); return; }
    };
    let _ = std::fs::write(files.dir().join("wifi_fingerprint.txt"), &id.fingerprint);
    let peers = std::sync::Arc::new(wristkey_net::PeerStore::open(files.dir().join("wifi_peers.json")));
    // Fingerprints typed into the old config key still count as paired.
    for legacy in &config.wifi_peers { if !peers.contains(legacy) { peers.add(legacy, "config.toml"); } }
    let pairing = std::sync::Arc::new(wristkey_net::Pairing::new());
    let allow_peers = peers.clone();
    let allow: std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync> = std::sync::Arc::new(move |fp: &str| allow_peers.contains(fp));
    let paired_peers = peers.clone();
    let on_paired: std::sync::Arc<dyn Fn(&str, &str) + Send + Sync> = std::sync::Arc::new(move |fp: &str, name: &str| {
        info!("Wi-Fi: paired new device '{}' ({})", name, fp);
        audit("wifi_pair", name);
        paired_peers.add(fp, name);
    });
    let bind = format!("0.0.0.0:{}", settings.port);
    match wristkey_net::LinkHub::start(&bind, &id, allow, pairing.clone(), on_paired).await {
        Ok(hub) => {
            info!("Wi-Fi link listening on {} (pc fingerprint {})", bind, id.fingerprint);
            let _ = WIFI.set(hub);
            let _ = WIFI_CTX.set(WifiCtx { pairing, peers, fingerprint: id.fingerprint.clone(), port: settings.port });
            let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "WristKey PC".into());
            let udp = format!("0.0.0.0:{}", settings.port);
            tokio::spawn(async move { if let Err(e) = wristkey_net::discovery::serve(&udp, settings.port, host).await { warn!("wifi discovery stopped: {}", e); } });
            tokio::spawn(async { loop { publish_wifi_status(); tokio::time::sleep(Duration::from_secs(1)).await; } });
        }
        Err(e) => warn!("wifi: could not start on {}: {}", bind, e),
    }
}

/// Wait for a watch response to a written challenge.
///
/// Delivery is polled by READING the response characteristic (the Android
/// GattServer always serves fresh reads) with the NOTIFY stream as a cheap
/// auxiliary path; btleplug's WinRT notifications have proven unreliable
/// across reconnects, so nothing may depend on them alone.
///
/// Every poll read runs inside its own spawned task and is awaited for at
/// most a short slice: a WinRT call that blocks its worker synchronously must
/// not be able to freeze the shared daemon worker (which kills cycle caps).
pub async fn wait_for_response(
    ble: &Arc<dyn BleAdapter>,
    conn: &Connection,
    response_char: Uuid,
    wait_secs: u64,
) -> Result<Vec<u8>> {
    let mut rx = ble.notify(conn, response_char).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_secs);
    let mut read_attempts = 0usize;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(WristKeyError::Ble("unlock response timeout".into()));
        }
        if read_attempts < 24 {
            read_attempts += 1;
            let ble = ble.clone();
            let conn = conn.clone();
            let read_task = tokio::spawn(async move { ble.read(&conn, response_char).await });
            if let Ok(join_result) = timeout(Duration::from_millis(1500), read_task).await {
                if let Ok(read_result) = join_result {
                    if let Ok(data) = read_result {
                        if !data.is_empty() {
                            debug!("response via read: {} bytes", data.len());
                            return Ok(data);
                        }
                    }
                }
            }
        }
        // Bounded peek at the notify stream so a working notification does
        // not have to wait for the next poll epoch.
        if let Ok(Ok(data)) = timeout(Duration::from_millis(250), rx.recv()).await {
            if !data.is_empty() {
                debug!("response via notify: {} bytes", data.len());
                return Ok(data);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ProximityAction {
    Lock,
    Unlock,
    None,
}

pub struct DebounceCounter {
    threshold: usize,
    count: usize,
}

impl DebounceCounter {
    pub fn new(threshold: usize) -> Self { Self { threshold, count: 0 } }
    pub fn tick(&mut self, weak: bool) -> bool {
        if weak { self.count += 1; self.count >= self.threshold }
        else { self.count = 0; false }
    }
    pub fn reset(&mut self) { self.count = 0; }
}

pub struct Daemon {
    session: Arc<SessionManager>,
    ble: Arc<dyn BleAdapter>,
    platform: Arc<dyn PlatformSecurity>,
    conn_mgr: Arc<ConnectionManager>,
    smoother: Mutex<RssiSmoother>,
    debounce: Mutex<DebounceCounter>,
    last_unlock: Mutex<Option<std::time::Instant>>,
}

impl Daemon {
    pub fn new(
        session: Arc<SessionManager>,
        ble: Arc<dyn BleAdapter>,
        platform: Arc<dyn PlatformSecurity>,
        conn_mgr: Arc<ConnectionManager>,
    ) -> Self {
        Self {
            session,
            ble,
            platform,
            conn_mgr,
            smoother: Mutex::new(RssiSmoother::new(-60i16)),
            debounce: Mutex::new(DebounceCounter::new(3)),
            last_unlock: Mutex::new(None),
        }
    }

    /// Run the daemon loop. The loop exits cleanly when `shutdown_rx`
    /// receives a closed signal (i.e. the sender was dropped / aborted).
    pub async fn run(&self, mut shutdown_rx: watch::Receiver<()>) -> Result<()> {
        let service_uuid = Uuid::parse_str(SERVICE_UUID).unwrap();
        // Collapse any duplicate records of the same watch left behind by
        // earlier re-pairs, so unlock always uses the record with the live key.
        if let Err(e) = self.session.dedupe_devices().await { warn!("duplicate cleanup failed: {}", e); }
        let mut ticker = interval(Duration::from_secs(2));
        if let Ok(cfg) = self.session.load_config().await { start_wifi(&cfg).await; start_rfcomm(&cfg).await; }

        #[cfg(windows)]
        let _pipe_handle = {
            let session = self.session.clone();
            let ble = self.ble.clone();
            let conn_mgr = self.conn_mgr.clone();
            let shutdown = shutdown_rx.clone();
            tokio::spawn(pipe_server::run(session, ble, conn_mgr, shutdown))
        };

        #[cfg(windows)]
        let _session_driver = {
            let session = self.session.clone();
            let ble = self.ble.clone();
            let conn_mgr = self.conn_mgr.clone();
            let shutdown = shutdown_rx.clone();
            tokio::spawn(pipe_server::session_driver(session, ble, conn_mgr, shutdown))
        };

        #[cfg(windows)]
        let _pipe_handle_unlock = {
            let session = self.session.clone();
            let ble = self.ble.clone();
            let conn_mgr = self.conn_mgr.clone();
            let shutdown = shutdown_rx.clone();
            tokio::spawn(pipe_server::run_named(session, ble, conn_mgr, shutdown, r"\\.\pipe\WristKeyUnlock"))
        };

        let devices = self.session.list_paired_devices().await?;
        if !devices.is_empty() {
            let state = self.session.state().await;
            if !state.is_authenticated() {
                info!("Daemon started with paired device -- attempting silent reconnect");
                match timeout(Duration::from_secs(45), self.authenticate_device(&service_uuid, &devices)).await {
                    Ok(Ok(())) => info!("Silent reconnect successful"),
                    Ok(Err(e)) => warn!("Silent reconnect failed: {}", e),
                    Err(_) => warn!("Silent reconnect exceeded 45s; abandoned (daemon keeps cycling)"),
                }
            }
        }

        let mut last_cycle = std::time::Instant::now();
        loop {
            let cycle_start = std::time::Instant::now();
            if cycle_start.duration_since(last_cycle) > Duration::from_secs(10) {
                info!("daemon loop: previous cycle stalled for {}s", cycle_start.duration_since(last_cycle).as_secs());
            }
            tokio::select! {
                _ = ticker.tick() => {},
                _ = shutdown_rx.changed() => {
                    info!("Daemon shutting down via signal");
                    return Ok(());
                }
            }
            let devices = self.session.list_paired_devices().await?;
            if devices.is_empty() { sleep(Duration::from_secs(5)).await; continue; }

            let is_locked = self.platform.is_locked().await.unwrap_or(false);
            let session_state = self.session.state().await;
            // Run the proximity cycle under a hard slice. A wedged WinRT/
            // btleplug call must never be able to stall the daemon loop: the
            // future is abandoned and the loop keeps cycling (reconnecting).
            let action = match timeout(Duration::from_secs(45), self.check_proximity(&service_uuid, &devices, is_locked)).await {
                Ok(Ok(a)) => a,
                Ok(Err(e)) => { warn!("proximity cycle error: {}", e); ProximityAction::None }
                Err(_) => { warn!("proximity cycle exceeded 45s; abandoned (daemon keeps cycling)"); ProximityAction::None }
            };
            last_cycle = cycle_start;

            match action {
                ProximityAction::Unlock if is_locked => {
                    // Debounce repeated challenges: while the PC stays locked
                    // and the watch in range, each 2s cycle would otherwise
                    // fire another concurrent unlock exchange.
                    let allow_unlock = {
                        let mut last = self.last_unlock.lock().await;
                        match *last {
                            Some(t) if t.elapsed() < Duration::from_secs(15) => false,
                            _ => { *last = Some(std::time::Instant::now()); true }
                        }
                    };
                    if allow_unlock {
                        info!("Watch nearby and locked -> crypto unlock");
                        if let Err(e) = self.unlock_with_crypto(&service_uuid, &devices).await { warn!("Unlock failed: {}", e); }
                    }
                }
                ProximityAction::Lock if !is_locked => {
                    let enabled = self.session.load_config().await.map(|c| c.lock_on_leave).unwrap_or(true);
                    let seen = SEEN_NEAR.swap(false, std::sync::atomic::Ordering::Relaxed);
                    if enabled && (seen || session_state.is_authenticated()) {
                        info!("Watch left (seen_near={}) -> locking workstation", seen);
                        audit("lock_on_leave", "watch left range");
                        if let Err(e) = self.platform.lock_screen().await { warn!("Lock failed: {}", e); }
                        self.session.disconnect().await;
                    } else {
                        // Not eligible: keep the flag as it was.
                        if seen { SEEN_NEAR.store(true, std::sync::atomic::Ordering::Relaxed); }
                    }
                }
                _ => {}
            }
        }
    }

    async fn authenticate_device(&self, service_uuid: &Uuid, devices: &[wristkey_core::PairedDevice]) -> Result<()> {
        let device = devices.first().ok_or_else(|| WristKeyError::Session("no paired devices".into()))?;
        let info = PeripheralInfo { id: device.address.clone(), name: Some(device.name.clone()), pin: device.pairing_pin.clone(),
            device_id: device.device_id.as_ref().and_then(|v| String::from_utf8(v.clone()).ok()), rssi: None,
            service_uuids: vec![*service_uuid], raw_manufacturer_data: None };
        let conn = self.conn_mgr.get_or_connect(&self.ble, &info).await?;
        let challenge_char = Uuid::parse_str(CHALLENGE_CHAR).unwrap();
        let response_char = Uuid::parse_str(RESPONSE_CHAR).unwrap();
        let challenge = self.session.begin_unlock(device.id).await?;
        let mut write_ok = false;
        for attempt in 1..=3 {
            if self.ble.write(&conn, challenge_char, &challenge.to_bytes()).await.is_ok() { write_ok = true; break; }
            warn!("Auth write attempt {} failed", attempt); sleep(Duration::from_millis(300)).await;
        }
        if !write_ok { let _ = self.ble.disconnect(&conn).await; return Err(WristKeyError::Ble("auth write failed".into())); }
        let response_data = wait_for_response(&self.ble, &conn, response_char, RESPONSE_WAIT_SECS).await?;
        if response_data.len() < 65 {
            // The watch sends a 1-byte refusal ([0]) when the user declines or
            // the confirmation UI times out. The session is healthy: keep the
            // cached connection so the next cycle does not force a reconnect.
            warn!("auth: watch returned {} bytes (user denied?) -- keeping connection", response_data.len());
            return Err(WristKeyError::Protocol(format!("auth response too short: {} bytes", response_data.len())));
        }
        let response = Response { signature: response_data[..64].to_vec(), user_present: response_data[64] != 0, timestamp: chrono::Utc::now() };
        self.session.verify_unlock(&response).await?;
        info!("Silent authenticate OK for {}", device.name);
        Ok(())
    }

    /// Proximity is measured on the Windows/desktop side because btleplug can
    /// read the RSSI of the connected Watch. The Watch is a GATT server and
    /// Android's GattServer callback does not expose the peer RSSI.
    ///
    /// Therefore RSSI is sampled from the *existing ConnectionManager connection*
    /// instead of relying on scan advertisements. This avoids a second adapter,
    /// avoids scan/connect races, and gives us RSSI for the actual paired link.
    async fn check_proximity(&self, service_uuid: &Uuid, devices: &[wristkey_core::PairedDevice], _is_locked: bool) -> Result<ProximityAction> {
        let device = devices.first().ok_or_else(|| WristKeyError::Session("no paired devices".into()))?;
        let info = PeripheralInfo {
            id: device.address.clone(), name: Some(device.name.clone()), pin: device.pairing_pin.clone(),
            device_id: device.device_id.as_ref().and_then(|v| String::from_utf8(v.clone()).ok()), rssi: None,
            service_uuids: vec![*service_uuid], raw_manufacturer_data: None,
        };

        let conn = match self.conn_mgr.get_or_connect(&self.ble, &info).await {
            Ok(c) => c,
            Err(e) => {
                debug!("proximity connection unavailable: {}", e);
                set_in_range(false);
                let should_lock = self.debounce.lock().await.tick(true);
                return if should_lock { Ok(ProximityAction::Lock) } else { Ok(ProximityAction::None) };
            }
        };

        let rssi = match self.ble.read_rssi(&conn).await {
            Ok(v) => v,
            Err(e) => {
                debug!("RSSI read failed: {}", e);
                set_in_range(false);
                let should_lock = self.debounce.lock().await.tick(true);
                return if should_lock { Ok(ProximityAction::Lock) } else { Ok(ProximityAction::None) };
            }
        };

        let baseline = device.baseline_rssi;
        // An unpaired/never-calibrated record has baseline_rssi == 0, which
        // would make the in-range threshold -15 dBm (unreachable). Fall back
        // to a sane default so proximity detection actually works.
        let baseline = if baseline == 0 { -60 } else { baseline };
        let mut smoother = self.smoother.lock().await;
        let current = smoother.current_rssi();
        if current.is_none() {
            *smoother = RssiSmoother::new(baseline);
        }
        let (should_unlock, changed) = smoother.update(rssi);
        let filtered = smoother.current_rssi();
        debug!("proximity {} raw_rssi={} filtered_rssi={:?} baseline={} unlock_candidate={} changed={}", device.name, rssi, filtered, baseline, should_unlock, changed);
        drop(smoother);

        let offset = self.session.load_config().await.map(|c| c.rssi_threshold_offset_dbm).unwrap_or(15);
        set_in_range(filtered.map_or(false, |f| f >= baseline - offset));

        if should_unlock {
            self.debounce.lock().await.reset();
            return Ok(ProximityAction::Unlock);
        }

        // RSSI dropped below the unlock threshold: the watch is leaving the
        // zone. Lock only when the state actually changed (away transition),
        // not every cycle while already away.
        if changed {
            self.debounce.lock().await.reset();
            return Ok(ProximityAction::Lock);
        }

        // A valid RSSI sample means the paired Watch is physically visible to
        // the connected BLE link. It must NOT by itself authenticate/unlock.
        // Existing crypto unlock flow remains the final authentication step.
        self.debounce.lock().await.reset();
        Ok(ProximityAction::None)
    }

    async fn unlock_with_crypto(&self, service_uuid: &Uuid, devices: &[wristkey_core::PairedDevice]) -> Result<()> {
        let mut last_error = None;
        for attempt in 1..=3 {
            match self.try_unlock_once(service_uuid, devices).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_error = Some(e.clone());
                    if attempt < 3 {
                        warn!("unlock attempt {}/3 failed: {}, retrying in 2s", attempt, e);
                        sleep(Duration::from_secs(2)).await;
                    }
                }
            }
        }
        Err(last_error.unwrap_or_else(|| WristKeyError::Ble("unlock failed after 3 attempts".into())))
    }

    async fn try_unlock_once(&self, service_uuid: &Uuid, devices: &[wristkey_core::PairedDevice]) -> Result<()> {
        let device = devices.first().ok_or_else(|| WristKeyError::Session("no paired devices".into()))?;
        let info = PeripheralInfo { id: device.address.clone(), name: Some(device.name.clone()), pin: device.pairing_pin.clone(),
            device_id: device.device_id.as_ref().and_then(|v| String::from_utf8(v.clone()).ok()), rssi: None,
            service_uuids: vec![*service_uuid], raw_manufacturer_data: None };
        let conn = self.conn_mgr.get_or_connect(&self.ble, &info).await?;
        let challenge_char = Uuid::parse_str(CHALLENGE_CHAR).unwrap();
        let response_char = Uuid::parse_str(RESPONSE_CHAR).unwrap();
        let challenge = self.session.begin_unlock(device.id).await?;
        let mut write_ok = false;
        for attempt in 1..=3 {
            if self.ble.write(&conn, challenge_char, &challenge.to_bytes()).await.is_ok() { write_ok = true; break; }
            warn!("Unlock write attempt {} failed", attempt); sleep(Duration::from_millis(300)).await;
        }
        if !write_ok { let _ = self.ble.disconnect(&conn).await; return Err(WristKeyError::Ble("unlock write failed".into())); }
        let response_data = wait_for_response(&self.ble, &conn, response_char, RESPONSE_WAIT_SECS).await?;
        if response_data.len() < 65 {
            warn!("unlock: watch returned {} bytes (user denied?) -- keeping connection", response_data.len());
            return Err(WristKeyError::Protocol(format!("unlock response too short: {} bytes", response_data.len())));
        }
        let response = Response { signature: response_data[..64].to_vec(), user_present: response_data[64] != 0, timestamp: chrono::Utc::now() };
        self.session.verify_unlock(&response).await?;
        self.platform.unlock_screen().await?;
        info!("Crypto unlock successful for {}", device.name);
        Ok(())
    }
}

#[cfg(windows)]
mod pipe_server {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::ServerOptions;
    use wristkey_core::vault::KeyProtector;
    use wristkey_platform_win::WindowsKeyProtector;

    /// DPAPI-protect the Windows password before it touches storage.
    /// Only the same user on the same machine can decrypt it.
    fn protect_password(password: &str) -> Result<Vec<u8>> {
        Ok(WindowsKeyProtector.protect(password.as_bytes()))
    }

    fn unprotect_password(encrypted: &[u8]) -> Result<String> {
        let plain = WindowsKeyProtector.unprotect(encrypted)
            .ok_or_else(|| WristKeyError::Storage("failed to decrypt stored password (DPAPI)".into()))?;
        String::from_utf8(plain).map_err(|_| WristKeyError::Storage("stored password is not valid UTF-8".into()))
    }

    /// Build a SECURITY_ATTRIBUTES whose descriptor grants full access only
    /// to SYSTEM and local Administrators (SDDL `SY`/`BA`). Without this, a
    /// pipe created with no explicit descriptor inherits a default DACL that
    /// any authenticated local user can open -- and since the daemon now
    /// runs as a LocalSystem service, that would let any local process send
    /// `{"action":"unlock"}` and receive the real Windows password back
    /// whenever the paired watch happens to be in range, entirely bypassing
    /// the lock screen. Restricting to SYSTEM/Administrators keeps the pipe
    /// reachable only by LogonUI (SYSTEM) and the service itself.
    ///
    /// Returns the attributes struct together with the raw descriptor
    /// pointer, which the caller must free with `LocalFree` once the pipe
    /// instance has been created (Windows copies the descriptor into the
    /// kernel object at creation time, so it need not outlive the call).
    unsafe fn restricted_security_attributes() -> std::io::Result<(windows::Win32::Security::SECURITY_ATTRIBUTES, windows::Win32::Foundation::HLOCAL)> {
        use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
        use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
        use windows::core::PCWSTR;

        // D: (DACL) -- Allow (A) Generic-All (GA) to SYSTEM (SY) and to the
        // built-in Administrators alias (BA). No other SID is granted
        // access, so ordinary interactive/standard users are refused.
        let sddl: Vec<u16> = "D:(A;;GA;;;SY)(A;;GA;;;BA)\0".encode_utf16().collect();
        let mut psd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut psd,
            None,
        )
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, format!("ConvertStringSecurityDescriptorToSecurityDescriptorW failed: {e}")))?;

        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: psd.0,
            bInheritHandle: false.into(),
        };
        Ok((sa, windows::Win32::Foundation::HLOCAL(psd.0)))
    }

    /// Create one named-pipe instance locked down to SYSTEM/Administrators.
    /// Falls back to an unrestricted instance only if building the security
    /// descriptor itself fails (logged loudly, since that should never
    /// happen in practice and silently degrading here would reopen the
    /// exposure this function exists to close).
    fn create_locked_down_pipe(pipe_name: &str) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
        unsafe {
            match restricted_security_attributes() {
                Ok((mut sa, hlocal)) => {
                    let result = ServerOptions::new().create_with_security_attributes_raw(
                        pipe_name,
                        &mut sa as *mut _ as *mut std::ffi::c_void,
                    );
                    let _ = windows::Win32::Foundation::LocalFree(hlocal);
                    result
                }
                Err(e) => {
                    warn!("failed to build restricted pipe ACL, falling back to default (INSECURE): {}", e);
                    ServerOptions::new().create(pipe_name)
                }
            }
        }
    }

    /// Drives the sign-in session: feeds presence/ticks to the hub and runs the
    /// watch pre-authentication when the hub asks for it. The credential
    /// provider never waits on BLE: it polls `session_state` and `consume`s.
    pub async fn session_driver(session: Arc<SessionManager>, ble: Arc<dyn BleAdapter>, conn_mgr: Arc<ConnectionManager>, mut shutdown: watch::Receiver<()>) {
        use wristkey_core::unlock_session::{Action, Event};
        let mut tick = interval(Duration::from_millis(500));
        let mut task: Option<tokio::task::JoinHandle<()>> = None;
        let mut n: u32 = 0;
        let mut last_state = String::from("unlocked");
        loop {
            tokio::select! {
                _ = shutdown.changed() => { if let Some(t) = task.take() { t.abort(); } return; }
                _ = tick.tick() => {}
            }
            n = n.wrapping_add(1);
            if n % 10 == 1 {
                if let Ok(c) = session.load_config().await { hub().set_mode(resolve_mode(&c)); }
            }
            let running = task.as_ref().map_or(false, |t| !t.is_finished());
            // Publish status for the app (every 2 s heartbeat, immediately on change).
            {
                let snap = hub().snapshot();
                let changed = snap.state != last_state;
                if changed {
                    audit("state", &format!("{} -> {} (mode {:?}, present {})", last_state, snap.state, snap.mode, snap.present));
                    last_state = snap.state.to_string();
                }
                if changed || n % 4 == 0 {
                    if let Some(f) = files() {
                        let mut j = snap.to_json();
                        if let Some(o) = j.as_object_mut() { o.insert("mock".into(), serde_json::json!(mock_enabled())); }
                        f.write_status(&j);
                    }
                }
            }
            let actions = {
                let mut h = hub();
                // The exchange itself proves the watch is there; don't let the
                // 8 s range hint expiring mid-exchange cancel it.
                let presence = match MOCK_PRESENCE.load(std::sync::atomic::Ordering::Relaxed) {
                    1 if mock_enabled() => true,
                    2 if mock_enabled() => false,
                    _ => watch_in_range() || running,
                };
                h.handle(Event::Presence(presence));
                h.handle(Event::Tick);
                h.take_actions()
            };
            for action in actions {
                match action {
                    Action::StartPreauth { needs_tap } => {
                        if running { continue; }
                        if mock_enabled() { info!("session: MOCK watch -- waiting for `wristkeyctl mock approve|deny`"); continue; }
                        info!("session: pre-authenticating with the watch (needs_tap={})", needs_tap);
                        let (session, ble, conn_mgr) = (session.clone(), ble.clone(), conn_mgr.clone());
                        task = Some(tokio::spawn(async move {
                            let config = session.load_config().await.unwrap_or_default();
                            match do_ble_unlock(session, ble, conn_mgr, config, None, needs_tap).await {
                                Ok(password) => {
                                    let approved = hub().approve(password).is_some();
                                    if approved { info!("session: grant ready"); audit("approved", "watch signed"); }
                                }
                                Err(e) => {
                                    warn!("session: pre-authentication failed: {}", e);
                                    audit("preauth_failed", &e.to_string());
                                    hub().handle(Event::WatchDenied);
                                }
                            }
                        }));
                    }
                    Action::CancelPreauth => { if let Some(t) = task.take() { t.abort(); } }
                    Action::NotifyGrantReady => {}
                }
            }
        }
    }

    pub async fn run_named(session: Arc<SessionManager>, ble: Arc<dyn BleAdapter>, conn_mgr: Arc<ConnectionManager>, mut shutdown: watch::Receiver<()>, pipe_name: &str) {
        loop {
            // A named-pipe instance serves exactly one client. Create a fresh
            // instance for every connection and hand the connected instance to a
            // per-connection task, so the daemon keeps accepting clients.
            let server = match create_locked_down_pipe(pipe_name) {
                Ok(server) => server,
                Err(e) => {
                    warn!("pipe server create failed: {}", e);
                    sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };

            let connected = tokio::select! {
                _ = shutdown.changed() => {
                    info!("Pipe server shutting down");
                    return;
                }
                result = server.connect() => match result {
                    Ok(()) => true,
                    Err(e) => { warn!("pipe client connect failed: {}", e); false }
                },
            };
            if !connected { continue; }

            let session = session.clone();
            let ble = ble.clone();
            let conn_mgr = conn_mgr.clone();
            tokio::spawn(async move {
                handle_client(server, session, ble, conn_mgr).await;
            });
        }
    }

    pub async fn run(session: Arc<SessionManager>, ble: Arc<dyn BleAdapter>, conn_mgr: Arc<ConnectionManager>, mut shutdown: watch::Receiver<()>) {
        run_named(session, ble, conn_mgr, shutdown, r"\\.\pipe\wristkey").await
    }

    /// Same location the Tauri app reads its config from, so the CLI edits
    /// and the app share one file.
    pub fn config_path() -> std::path::PathBuf {
        dirs_config_dir().join("WristKey/config.toml")
    }

    fn dirs_config_dir() -> std::path::PathBuf {
        std::env::var_os("APPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("."))
    }

    /// Effective MSA settings for one request: fields present in the request
    /// win, anything missing or empty falls back to the stored config.
    fn msa_settings(request: &serde_json::Value, config: &wristkey_core::Config) -> (String, String, String) {
        let pick = |key: &str| -> String {
            request.get(key).and_then(|v| v.as_str()).map(|s| s.trim()).unwrap_or("").to_owned()
        };
        let pick_or = |key: &str, fallback: &str| -> String {
            let v = pick(key);
            if v.is_empty() { fallback.to_owned() } else { v }
        };
        let account = pick_or("msa_account", &config.msa_account);
        // Windows login names arrive as DOMAIN\user; the server stores the bare
        // account, so send the part after the last separator.
        let account = match account.rsplit_once('\\') {
            Some((_, user)) if !user.is_empty() => user.to_owned(),
            _ => account,
        };
        (
            pick_or("server_url", &config.msa_server_url),
            pick_or("token", &config.msa_token),
            account,
        )
    }

    /// Resolve this PC's MSA binding over HTTP (LAN mode, no Bluetooth).
    ///
    /// A PC without BLE never learns the `wristkey_id` the server minted at
    /// register time, so it looks its own binding up by the MSA account it
    /// authenticates with. A 401 means the stored token is wrong for the
    /// server's lan mode.
    async fn msa_status(request: &serde_json::Value, config: &wristkey_core::Config) -> serde_json::Value {
        let (server_url, token, account) = msa_settings(request, config);

        if server_url.is_empty() {
            return serde_json::json!({"status":"error","message":"msa server url is not configured (set msa_server_url)"});
        }
        if account.is_empty() {
            return serde_json::json!({"status":"error","message":"msa account is not configured (set msa_account)"});
        }

        let client = MsaClient::new(server_url, Some(token).filter(|t| !t.is_empty()));
        let bindings = match client.bindings_for_account(&account).await {
            Ok(b) => b,
            Err(e) => return serde_json::json!({"status":"error","message": e.to_string()}),
        };
        match bindings.into_iter().next() {
            // No binding yet is a normal state: the watch has not registered.
            None => serde_json::json!({"status":"success","linked":false,"msa_account":account}),
            Some(b) => serde_json::json!({"status":"success","linked":true,"binding":b}),
        }
    }

    async fn handle_client(mut server: tokio::net::windows::named_pipe::NamedPipeServer, session: Arc<SessionManager>, ble: Arc<dyn BleAdapter>, conn_mgr: Arc<ConnectionManager>) {
        let mut reader = BufReader::new(&mut server);
        let mut line = String::new();
        if reader.read_line(&mut line).await.is_err() { return; }
        let request: serde_json::Value = match serde_json::from_str(line.trim()) {
            Ok(v) => v,
            Err(e) => {
                let _ = reader.get_mut().write_all(format!("{{\"status\":\"error\",\"message\":\"{}\"}}\n", e).as_bytes()).await;
                return;
            }
        };
        let config = wristkey_core::Config::from_file(&config_path()).unwrap_or_default();
        let response = match request.get("action").and_then(|v| v.as_str()).unwrap_or("") {
            "unlock" => {
                let token = request.get("token").and_then(|v| v.as_i64());
                match do_ble_unlock(session.clone(), ble.clone(), conn_mgr.clone(), config.clone(), token, false).await {
                    Ok(password) => serde_json::json!({"status":"success","password":password}),
                    Err(e) => serde_json::json!({"status":"error","message":e.to_string()}),
                }
            },
            "set_password" => {
                let password = request.get("password").and_then(|v| v.as_str()).unwrap_or("");
                if password.is_empty() {
                    serde_json::json!({"status":"error","message":"empty password"})
                } else {
                    // Paired watch first; a PC with no Bluetooth uses the LAN binding.
                    let result = match set_stored_password(session.clone(), password).await {
                        Ok(()) => Ok(()),
                        Err(e) => set_stored_password_lan(session.clone(), &request, &config).await.map_err(|_| e),
                    };
                    // Best-effort: the Tauri app sends the interactive user's
                    // own account (it runs as them, unlike this service), so
                    // the credential provider can later pick the matching
                    // tile instead of guessing at index 0. Never let a
                    // missing/failed username write fail the password save.
                    if result.is_ok() {
                        if let Some(username) = request.get("username").and_then(|v| v.as_str()) {
                            if !username.trim().is_empty() {
                                if let Some(device) = session.list_paired_devices().await.ok().and_then(|d| d.into_iter().next()) {
                                    let _ = session.set_device_username(device.id, username).await;
                                }
                            }
                        }
                    }
                    match result {
                        Ok(()) => serde_json::json!({"status":"success"}),
                        Err(e) => serde_json::json!({"status":"error","message":e.to_string()}),
                    }
                }
            }
            // Fast, local-only lookup for the credential provider: which
            // Windows account the stored password belongs to, so it can pick
            // the right tile on a multi-account sign-in screen. Must never
            // touch BLE or the network -- CreateCredentials calls this while
            // LogonUI is still building its tile list.
            "get_username" => {
                match session.primary_device_username().await {
                    Ok(username) => serde_json::json!({"status":"success","username": username.unwrap_or_default()}),
                    Err(e) => serde_json::json!({"status":"error","message":e.to_string()}),
                }
            }
            // Is the watch in range right now (and is auto-unlock enabled)?
            // Cheap, local, no BLE I/O of its own: the credential provider
            // uses it to start the unlock without a tile click. A hint only --
            // the watch still has to sign a fresh challenge.
            "proximity" => {
                let enabled = session.load_config().await.map(|c| c.auto_unlock && c.auto_unlock_on_resume).unwrap_or(false);
                serde_json::json!({"status":"success","present": enabled && watch_in_range()})
            }
            // ---- sign-in session (docs/AUTOLOGIN_DESIGN.md) ----
            "ui_shown" => {
                let mode = session.load_config().await.map(|c| resolve_mode(&c))
                    .unwrap_or(wristkey_core::unlock_session::UnlockMode::Manual);
                let mut h = hub();
                h.set_mode(mode);
                h.handle(wristkey_core::unlock_session::Event::UiShown);
                audit("ui_shown", &format!("mode {:?}", mode));
                snapshot_json(&h.snapshot())
            }
            "ui_hidden" => {
                let mut h = hub();
                h.handle(wristkey_core::unlock_session::Event::UiHidden);
                audit("ui_hidden", "");
                snapshot_json(&h.snapshot())
            }
            "user_locked" => {
                let mut h = hub();
                h.handle(wristkey_core::unlock_session::Event::UserLocked);
                snapshot_json(&h.snapshot())
            }
            "on_body" => {
                let v = request.get("value").and_then(|v| v.as_bool());
                let mut h = hub();
                h.handle(wristkey_core::unlock_session::Event::OnBody(v));
                snapshot_json(&h.snapshot())
            }
            "manual_unlock" => {
                let mut h = hub();
                h.handle(wristkey_core::unlock_session::Event::ManualUnlock);
                snapshot_json(&h.snapshot())
            }
            "wifi_status" => wifi_status_json(),
            "wifi_configure" => {
                let enabled = request.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                let port = request.get("port").and_then(|v| v.as_u64()).filter(|p| (1024..=65535).contains(p)).map(|p| p as u16)
                    .unwrap_or_else(|| load_wifi_settings(&config).port);
                if let Some(p) = wifi_settings_file() {
                    if let Some(d) = p.parent() { let _ = std::fs::create_dir_all(d); }
                    let _ = std::fs::write(p, serde_json::to_vec(&WifiSettings { enabled, port }).unwrap_or_default());
                }
                audit("wifi_configure", &format!("enabled={} port={}", enabled, port));
                start_wifi(&config).await; // starts now when newly enabled; disabling/port change apply after a service restart
                publish_wifi_status();
                let mut v = wifi_status_json();
                v["restart_required"] = serde_json::json!(!enabled && WIFI.get().is_some() || WIFI_CTX.get().map_or(false, |c| c.port != port));
                v
            }
            "wifi_pair_start" => match WIFI_CTX.get() {
                Some(c) => {
                    let code = c.pairing.start(wristkey_net::PAIRING_TTL);
                    audit("wifi_pair_window", "opened");
                    let mut v = wifi_status_json();
                    v["code"] = serde_json::json!(code);
                    v
                }
                None => serde_json::json!({"status":"error","message":"Wi-Fi server is not running (enable it in settings and restart the service)"}),
            },
            "wifi_pair_stop" => { if let Some(c) = WIFI_CTX.get() { c.pairing.stop(); } wifi_status_json() }
            "wifi_peer_remove" => {
                if let Some(c) = WIFI_CTX.get() {
                    let fp = request.get("fingerprint").and_then(|v| v.as_str()).unwrap_or("");
                    if c.peers.remove(fp) { audit("wifi_peer_removed", fp); }
                }
                wifi_status_json()
            }
            "session_state" => {
                let mut v = snapshot_json(&hub().snapshot());
                let mut link = "ble";
                if let Some(h) = WIFI.get() { if h.connected().await { link = "wifi"; } }
                if link == "ble" { if let Some(h) = RFCOMM.get() { if h.connected().await { link = "bluetooth"; } } }
                v["link"] = serde_json::json!(link);
                v
            }
            "consume" => {
                let id = request.get("grant_id").and_then(|v| v.as_str()).unwrap_or("");
                let consumed = hub().consume(id);
                match consumed {
                    Ok(password) if !password.is_empty() => { audit("consume", "ok"); serde_json::json!({"status":"success","password":password}) }
                    Ok(_) => { audit("consume", "grant carried no password"); serde_json::json!({"status":"error","message":"grant carried no password"}) }
                    Err(e) => { audit("consume", &format!("refused: {:?}", e)); serde_json::json!({"status":"error","message":format!("{:?}", e)}) }
                }
            }
            "unlock_failed" => {
                let mut h = hub();
                h.handle(wristkey_core::unlock_session::Event::UnlockFailed);
                let snap = h.snapshot();
                audit("unlock_failed", &format!("Windows rejected the sign-in; failures={} state={}", snap.failures, snap.state));
                snapshot_json(&snap)
            }
            "reset_session" => {
                let mut h = hub();
                h.handle(wristkey_core::unlock_session::Event::PasswordLogin);
                audit("reset", "session reset");
                snapshot_json(&h.snapshot())
            }
            "mock_presence" | "mock_approve" | "mock_deny" if !mock_enabled() => {
                serde_json::json!({"status":"error","message":"mock watch disabled (set WRISTKEY_MOCK_WATCH=1 for the service)"})
            }
            "mock_presence" => {
                let v = match request.get("value").and_then(|v| v.as_bool()) { Some(true) => 1, Some(false) => 2, None => 0 };
                MOCK_PRESENCE.store(v, std::sync::atomic::Ordering::Relaxed);
                serde_json::json!({"status":"success","mock_presence":v})
            }
            "mock_approve" => {
                let pw = request.get("password").and_then(|v| v.as_str()).unwrap_or("mock-password").to_string();
                let granted = hub().approve(pw);
                match granted {
                    Some(id) => serde_json::json!({"status":"success","grant_id":id}),
                    None => serde_json::json!({"status":"error","message":"no pre-authentication in progress (run ui-shown with presence on first)"}),
                }
            }
            "mock_deny" => {
                let mut h = hub();
                h.handle(wristkey_core::unlock_session::Event::WatchDenied);
                snapshot_json(&h.snapshot())
            }
            "clear_password" => match clear_stored_password(session).await {
                Ok(()) => serde_json::json!({"status":"success"}),
                Err(e) => serde_json::json!({"status":"error","message":e.to_string()}),
            },
            "has_password" => {
                let paired = session.list_paired_devices().await
                    .ok()
                    .and_then(|devices| devices.first().map(|d| d.windows_password.is_some()))
                    .unwrap_or(false);
                let linked = msa_settings(&request, &config).0 != "";
                let configured = paired || (linked && msa_status(&request, &config).await
                    .get("linked").and_then(|v| v.as_bool()).unwrap_or(false));
                serde_json::json!({"status":"success","configured":configured})
            }
            "msa_status" => msa_status(&request, &config).await,
            _ => serde_json::json!({"status":"error","message":"unknown action"}),
        };
        let _ = reader.get_mut().write_all(format!("{}\n", response).as_bytes()).await;
        let _ = reader.get_mut().flush().await;
    }

    async fn set_stored_password(session: Arc<SessionManager>, password: &str) -> Result<()> {
        let device = session.list_paired_devices().await?
            .into_iter().next().ok_or_else(|| WristKeyError::Session("no paired devices".into()))?;
        session.set_device_password(device.id, protect_password(password)?).await
    }

    async fn clear_stored_password(session: Arc<SessionManager>) -> Result<()> {
        let device = session.list_paired_devices().await?
            .into_iter().next().ok_or_else(|| WristKeyError::Session("no paired devices".into()))?;
        session.clear_device_password(device.id).await
    }

    async fn do_ble_unlock(session: Arc<SessionManager>, ble: Arc<dyn BleAdapter>, conn_mgr: Arc<ConnectionManager>, config: wristkey_core::Config, token: Option<i64>, force_tap: bool) -> Result<String> {
        let devices = session.list_paired_devices().await?;
        // No BLE watch paired: fall back to the LAN binding if one is configured.
        // Otherwise the credential provider has no way to unlock this PC.
        let device = match devices.first() {
            Some(d) => d,
            None => return unlock_via_lan(&session, &config).await,
        };
        let encrypted_password = device.windows_password.clone()
            .ok_or_else(|| WristKeyError::Session("windows password not configured; use set_password first".into()))?;
        let service_uuid = Uuid::parse_str(SERVICE_UUID).unwrap();

        let mut last_error = None;
        for attempt in 1..=3 {
            match try_do_ble_unlock(session.clone(), ble.clone(), conn_mgr.clone(), &device, service_uuid, token, force_tap).await {
                Ok(password) => return Ok(password),
                Err(e) => {
                    last_error = Some(e.clone());
                    if attempt < 3 {
                        warn!("do_ble_unlock attempt {}/3 failed: {}, retrying in 2s", attempt, e);
                        sleep(Duration::from_secs(2)).await;
                    }
                }
            }
        }
        Err(last_error.unwrap_or_else(|| WristKeyError::Ble("do_ble_unlock failed after 3 attempts".into())))
    }

    async fn try_do_ble_unlock(session: Arc<SessionManager>, ble: Arc<dyn BleAdapter>, conn_mgr: Arc<ConnectionManager>, device: &wristkey_core::PairedDevice, service_uuid: Uuid, token: Option<i64>, force_tap: bool) -> Result<String> {
        // Token freshness: reject tokens older than 30 s to prevent replay of
        // a stale unlock request captured from the pipe.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        if let Some(ts) = token {
            if now_ms - ts > 30_000 {
                return Err(WristKeyError::Protocol("unlock token expired".into()));
            }
        }

        // Wi-Fi, then RFCOMM, when a watch is connected over them (pinned/paired); first is connected over the LAN: same ECDSA challenge,
        // same verification, no BLE round trip. Any failure falls through to BLE.
        let links: [Option<&wristkey_net::LinkHub>; 2] = [WIFI.get(), RFCOMM.get().map(|h| h.as_ref())];
        for hub in links.into_iter().flatten() {
            if hub.connected().await {
                let challenge = session.begin_unlock(device.id).await?;
                let mut challenge_bytes = challenge.to_bytes();
                if force_tap { challenge_bytes.push(1); }
                let request_id = chrono::Utc::now().timestamp_millis().to_string();
                match hub.request(&request_id, &challenge_bytes, Duration::from_secs(RESPONSE_WAIT_SECS)).await {
                    Some(Ok(data)) if data.len() >= 65 => {
                        let response = Response { signature: data[..64].to_vec(), user_present: data[64] != 0, timestamp: chrono::Utc::now() };
                        session.verify_unlock(&response).await?;
                        let encrypted = device.windows_password.clone()
                            .ok_or_else(|| WristKeyError::Session("windows password not configured".into()))?;
                        return unprotect_password(&encrypted);
                    }
                    Some(Ok(data)) => warn!("wifi unlock: response too short ({} bytes); trying BLE", data.len()),
                    Some(Err(e)) => warn!("wifi unlock failed: {}; trying BLE", e),
                    None => {}
                }
            }
        }

        let info = PeripheralInfo { id: device.address.clone(), name: Some(device.name.clone()), pin: device.pairing_pin.clone(),
            device_id: device.device_id.as_ref().and_then(|v| String::from_utf8(v.clone()).ok()), rssi: None,
            service_uuids: vec![service_uuid], raw_manufacturer_data: None };
        let conn = conn_mgr.get_or_connect(&ble, &info).await?;
        let response_char = Uuid::parse_str(RESPONSE_CHAR).unwrap();
        let challenge = session.begin_unlock(device.id).await?;
        let mut challenge_bytes = challenge.to_bytes();
        // Confirm mode: ask the watch for an explicit tap. The watch strips this
        // flags byte before signing, so verification still covers the 24 bytes.
        if force_tap { challenge_bytes.push(1); }
        ble.write(&conn, Uuid::parse_str(CHALLENGE_CHAR).unwrap(), &challenge_bytes).await?;
        let data = wait_for_response(&ble, &conn, response_char, RESPONSE_WAIT_SECS).await?;
        if data.len() < 65 { return Err(WristKeyError::Protocol(format!("unlock response too short: {} bytes", data.len()))); }
        let response = Response { signature: data[..64].to_vec(), user_present: data[64] != 0, timestamp: chrono::Utc::now() };
        session.verify_unlock(&response).await?;
        // The watch confirmed presence; only now decrypt and hand over the
        // stored Windows password to the credential provider.
        let encrypted = device.windows_password.clone()
            .ok_or_else(|| WristKeyError::Session("windows password not configured".into()))?;
        unprotect_password(&encrypted)
    }

    /// Unlock for a PC without Bluetooth: resolve the binding by MSA account,
    /// then require the watch to prove it is live and present right now
    /// before handing over the stored Windows password.
    ///
    /// Earlier versions handed the password over as soon as a binding was
    /// found, which only proved the watch had registered with the server at
    /// *some* point in the past -- not that it was present, or even still
    /// owned by the same person, at unlock time. This now mirrors the BLE
    /// path: the server relays a fresh nonce to the watch, the watch signs
    /// it (gated by the same on-watch presence confirmation the BLE flow
    /// uses), and the signature is verified here, locally, against the
    /// binding's own public key -- not just trusted because the server says
    /// it checked. A watch app that hasn't been updated to answer
    /// `/unlock/.../pending` will simply time out here (fail closed) rather
    /// than silently unlock.
    async fn unlock_via_lan(session: &Arc<SessionManager>, config: &wristkey_core::Config) -> Result<String> {
        let (server_url, token, account) = msa_settings(&serde_json::json!({}), config);
        if server_url.is_empty() {
            return Err(WristKeyError::Session("no paired devices and no MSA server configured".into()));
        }
        if account.is_empty() {
            return Err(WristKeyError::Session("no paired devices and no MSA account configured".into()));
        }
        let client = MsaClient::new(server_url, Some(token).filter(|t| !t.is_empty()));
        let binding = client.resolve_own_binding(&account).await
            .map_err(|e| WristKeyError::Session(format!("msa resolve failed: {}", e)))?
            .ok_or_else(|| WristKeyError::Session("msa server has no binding for this account; register on the watch first".into()))?;
        info!("LAN unlock: requesting live presence confirmation from {} ({})", binding.wristkey_id, binding.msa_account);

        let challenge = client.request_unlock_challenge(&binding.wristkey_id).await
            .map_err(|e| WristKeyError::Session(format!("msa unlock challenge failed: {}", e)))?;
        let wait = Duration::from_secs(config.challenge_timeout_sec.max(5));
        let result = client.poll_unlock_result(&binding.wristkey_id, &challenge.nonce_b64, wait).await
            .map_err(|e| WristKeyError::Session(format!("msa unlock poll failed: {}", e)))?
            .ok_or_else(|| WristKeyError::Session(
                "watch did not confirm presence in time (make sure it's reachable and its app supports live LAN unlock)".into()
            ))?;
        if !result.user_present {
            return Err(WristKeyError::Protocol("user presence required".into()));
        }
        let pubkey = base64_decode(&binding.watch_pubkey_b64)
            .ok_or_else(|| WristKeyError::Session("binding has an invalid public key".into()))?;
        let signature = base64_decode(&result.signature_b64)
            .ok_or_else(|| WristKeyError::Session("unlock result has an invalid signature encoding".into()))?;
        let nonce = base64_decode(&challenge.nonce_b64)
            .ok_or_else(|| WristKeyError::Session("unlock challenge has an invalid nonce encoding".into()))?;
        wristkey_core::EcdsaP256Crypto
            .verify(&pubkey, &wristkey_core::msa::unlock_message(&nonce), &signature)
            .await?;
        info!("LAN unlock verified for {}", binding.wristkey_id);

        let encrypted = session.get_lan_device_password(&binding).await?
            .ok_or_else(|| WristKeyError::Session("windows password not configured; use set_password first".into()))?;
        unprotect_password(&encrypted)
    }

    fn base64_decode(s: &str) -> Option<Vec<u8>> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        STANDARD.decode(s).ok()
    }

    async fn set_stored_password_lan(session: Arc<SessionManager>, request: &serde_json::Value, config: &wristkey_core::Config) -> Result<()> {
        let (server_url, token, account) = msa_settings(request, config);
        let password = request.get("password").and_then(|v| v.as_str()).unwrap_or("");
        if password.is_empty() { return Err(WristKeyError::Session("empty password".into())); }
        let client = MsaClient::new(server_url, Some(token).filter(|t| !t.is_empty()));
        let binding = client.resolve_own_binding(&account).await
            .map_err(|e| WristKeyError::Session(format!("msa resolve failed: {}", e)))?
            .ok_or_else(|| WristKeyError::Session("msa server has no binding for this account; register on the watch first".into()))?;
        session.set_lan_device_password(&binding, protect_password(password)?).await
    }

    #[cfg(test)]
    mod msa_tests {
        use super::*;

        fn config() -> wristkey_core::Config {
            wristkey_core::Config {
                msa_server_url: "http://10.0.0.5:8787".into(),
                msa_token: "stored-token".into(),
                msa_account: "stored@outlook.com".into(),
                ..Default::default()
            }
        }

        #[test]
        fn falls_back_to_config_when_request_omits_fields() {
            let (url, token, account) = msa_settings(&serde_json::json!({"action":"msa_status"}), &config());
            assert_eq!(url, "http://10.0.0.5:8787");
            assert_eq!(token, "stored-token");
            assert_eq!(account, "stored@outlook.com");
        }

        #[test]
        fn request_fields_override_config() {
            let req = serde_json::json!({
                "server_url": "http://192.168.1.50:9000",
                "token": "req-token",
                "msa_account": "req@outlook.com",
            });
            let (url, token, account) = msa_settings(&req, &config());
            assert_eq!(url, "http://192.168.1.50:9000");
            assert_eq!(token, "req-token");
            assert_eq!(account, "req@outlook.com");
        }

        #[test]
        fn empty_and_wrong_typed_request_values_fall_back_to_config() {
            let req = serde_json::json!({
                "server_url": "",
                "token": "   ",
                "msa_account": 42,
            });
            let (url, token, account) = msa_settings(&req, &config());
            assert_eq!(url, "http://10.0.0.5:8787");
            assert_eq!(token, "stored-token");
            assert_eq!(account, "stored@outlook.com");
        }

        #[test]
        fn windows_domain_prefix_is_stripped_from_account() {
            let req = serde_json::json!({"msa_account": "WORK\\serge@outlook.com"});
            let (_, _, account) = msa_settings(&req, &config());
            assert_eq!(account, "serge@outlook.com", "server stores the bare account");

            // No username after the separator: keep the value as-is.
            let req = serde_json::json!({"msa_account": "WORK\\"});
            let (_, _, account) = msa_settings(&req, &config());
            assert_eq!(account, "WORK\\");
        }

        #[test]
        fn unconfigured_lan_yields_empty_settings() {
            let empty = wristkey_core::Config::default();
            let (url, token, account) = msa_settings(&serde_json::json!({}), &empty);
            assert!(url.is_empty(), "BLE-only PC must report LAN as unconfigured");
            assert!(token.is_empty());
            assert!(account.is_empty());
        }

        #[test]
        fn config_path_lives_next_to_the_tauri_config() {
            let p = config_path();
            assert!(p.ends_with(std::path::Path::new("WristKey").join("config.toml")), "got {}", p.display());
        }
    }
}
