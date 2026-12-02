/* WristKey Desktop Frontend */

let currentState = 'disconnected';
let currentDeviceCount = 0;
let daemonEnabled = false;
let cpRegistered = false;

async function invoke(cmd, args) {
    args = args || {};
    try { return await window.__TAURI__.core.invoke(cmd, args); }
    catch (e) { console.error('Invoke ' + cmd + ' failed:', e); throw e; }
}

function t(key, params) { return window.WristKeyI18n ? window.WristKeyI18n.t(key, params) : key; }

async function refreshStatus() {
    try {
        const status = await invoke('get_status');
        currentState = status.state; currentDeviceCount = status.device_count;
        daemonEnabled = status.daemon_enabled; cpRegistered = status.cp_registered || false;
        document.getElementById('statusState').textContent = status.detail;
        document.getElementById('statusDot').className = 'status-dot ' + status.state;
        document.getElementById('deviceCount').textContent = status.device_count;
        document.getElementById('daemonToggle').checked = status.daemon_enabled;
        const cpTabBtn = document.getElementById('tab-btn-cp'); if (cpTabBtn) cpTabBtn.classList.remove('hidden');
        const cpStatus = document.getElementById('cpStatus');
        if (cpStatus) { cpStatus.textContent = cpRegistered ? '✅ Registered' : '❌ Not registered'; cpStatus.className = cpRegistered ? 'status-ok' : 'status-warn'; }
        const cpBtn = document.getElementById('cpRegisterBtn');
        if (cpBtn) cpBtn.textContent = cpRegistered ? '🔁 Re-register CP' : '📝 Register Credential Provider';
        const storageType = document.getElementById('storageType');
        if (storageType && status.storage_type) {
            storageType.textContent = status.storage_type;
            if (status.storage_type.includes('TPM')) storageType.innerHTML = '🔒 TPM 2.0';
            else if (status.storage_type.includes('Software')) storageType.innerHTML = '💻 Software';
        }
    } catch (e) { document.getElementById('statusState').textContent = 'Error: ' + e; }
}

async function refreshDevices() {
    try {
        const devices = await invoke('get_paired_devices');
        const list = document.getElementById('pairedList'); const calList = document.getElementById('calibrateList');
        list.innerHTML = ''; if (calList) calList.innerHTML = '';
        if (devices.length === 0) {
            list.innerHTML = '<div class="empty-state">No paired devices. Scan to pair.</div>';
        } else {
            devices.forEach(d => {
                const div = document.createElement('div'); div.className = 'device-card';
                div.innerHTML = `<div class="device-info"><h4>${d.name}</h4><p>${d.address} • RSSI baseline: ${d.baseline_rssi} dBm</p></div><div><button class="btn btn-secondary" onclick="calibrateDevice('${d.id}')">📡 Calibrate</button><button class="btn btn-danger" onclick="forgetDevice('${d.id}')" style="margin-left:6px;">🗑</button></div>`;
                list.appendChild(div);
                if (calList) {
                    const cdiv = document.createElement('div'); cdiv.style.marginBottom = '8px';
                    cdiv.innerHTML = `<div style="display:flex;justify-content:space-between;align-items:center;"><span style="font-size:14px;">${d.name}</span><button class="btn btn-secondary" onclick="calibrateDevice('${d.id}')">📡 Calibrate</button></div>`;
                    calList.appendChild(cdiv);
                }
            });
        }
    } catch (e) { console.error('refreshDevices failed:', e); }
}

async function scanDevices() {
    const btn = document.getElementById('scanBtn'); btn.disabled = true; btn.textContent = '🔍 Scanning...';
    try {
        const found = await invoke('scan_devices'); const list = document.getElementById('scanList'); list.innerHTML = '';
        const uniqueDevices = new Map();
        found.forEach(d => { if (!uniqueDevices.has(d.address) || (d.rssi > uniqueDevices.get(d.address).rssi)) uniqueDevices.set(d.address, d); });
        const deduplicated = Array.from(uniqueDevices.values());
        if (deduplicated.length === 0) list.innerHTML = '<div class="empty-state">No WristKey devices found. Make sure watch app is open and advertising.</div>';
        else deduplicated.forEach(d => {
            const div = document.createElement('div'); div.className = 'device-card';
            const pinDisplay = d.pin ? `<span style="color:#00ff00;font-weight:bold;font-size:16px;">PIN: ${d.pin}</span>` : '';
            div.innerHTML = `<div class="device-info"><h4>${d.name}</h4><p>${pinDisplay} RSSI: ${d.rssi} dBm • ${d.address}</p></div><button class="btn" onclick="pairDevice('${d.id}', '${d.name.replace(/'/g, "\\'")}', ${d.rssi}, '${d.address}', this)">🔗 Pair</button>`;
            list.appendChild(div);
        });
    } catch (e) { alert('Scan failed: ' + e); }
    finally { btn.disabled = false; btn.textContent = '🔍 Scan for New Device'; }
}

async function measureRssi() {
    const btn = document.getElementById('diagRefreshBtn');
    if (!btn) return;
    btn.disabled = true; btn.textContent = '⏳ Measuring...';
    const stateEl = document.getElementById('diagState');
    try {
        const d = await invoke('get_proximity_status');
        document.getElementById('diagWatch').textContent = d.watch || '—';
        document.getElementById('diagAddress').textContent = d.address || '—';
        document.getElementById('diagRssi').textContent = d.raw_rssi == null ? '—' : `${d.raw_rssi}`;
        document.getElementById('diagBaseline').textContent = d.baseline_rssi == null ? '—' : `${d.baseline_rssi}`;
        document.getElementById('diagDelta').textContent = d.delta_db == null ? '—' : `${d.delta_db > 0 ? '+' : ''}${d.delta_db.toFixed(1)}`;
        if (d.proximity_state === 'PRESENT' || d.proximity_state === 'NEAR') stateEl.className = 'status-ok';
        else stateEl.className = 'status-warn';
        stateEl.textContent = d.connected ? `${d.proximity_state} • filtered ${d.filtered_rssi == null ? '—' : d.filtered_rssi.toFixed(1)} dBm` : `${d.proximity_state} / link unavailable`;
    } catch (e) {
        stateEl.textContent = 'Measurement failed: ' + e; stateEl.className = 'status-warn';
    } finally { btn.disabled = false; btn.textContent = '📡 Measure RSSI'; }
}

async function pairDevice(id, name, rssi, address, btnElement) {
    const btn = btnElement || event.target;
    try {
        btn.disabled = true; btn.textContent = '⏳ Waiting for watch confirmation...';
        await invoke('pair_device', { req: { id, name, rssi, address } });
        alert('✅ Paired successfully!'); await refreshDevices(); await refreshStatus();
    } catch (e) { alert('❌ Pairing failed: ' + e); }
    finally { btn.disabled = false; btn.textContent = '🔗 Pair'; }
}

async function forgetDevice(id) {
    if (!confirm('Forget this device?')) return;
    try { await invoke('forget_device', { id }); await refreshDevices(); await refreshStatus(); }
    catch (e) { alert('Forget failed: ' + e); }
}

async function calibrateDevice(id) {
    const btn = event.target; btn.disabled = true; btn.textContent = '⏳ Calibrating...';
    try {
        const result = await invoke('calibrate_device', { id });
        alert(`📡 Calibration complete!\nAverage: ${result.avg} dBm\nThreshold: ${result.threshold} dBm\nSamples: ${result.samples}`);
        await refreshDevices();
    } catch (e) { alert('Calibration failed: ' + e); }
    finally { btn.disabled = false; btn.textContent = '📡 Calibrate'; }
}


function esc(t) { return String(t).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c])); }

async function refreshSession() {
    const el = document.getElementById('sessionState'); if (!el) return;
    const T = (k, d) => { const v = window.WristKeyI18n && window.WristKeyI18n.t ? window.WristKeyI18n.t(k) : k; return (!v || v === k) ? d : v; };
    const names = {
        unlocked: T('session_unlocked', 'Idle'), locked: T('session_locked', 'Lock screen — looking for the watch'),
        preauth: T('session_preauth', 'Checking the watch…'), preauth_tap: T('session_preauth_tap', 'Confirm on the watch'),
        grant_ready: T('session_grant', 'Ready — signing in'), failed: T('session_failed', 'Paused after a failed sign-in'),
        disabled: T('session_disabled', 'Auto sign-in off until you sign in with the password')
    };
    try {
        const r = await invoke('get_session_status');
        const s = r.status;
        if (!s || s.stale) {
            el.textContent = T('session_service_off', 'Service not running'); el.className = 'status-warn';
            document.getElementById('sessionDetail').textContent = '';
        } else {
            el.textContent = names[s.state] || s.state;
            el.className = (s.state === 'disabled' || s.state === 'failed') ? 'status-bad' : 'status-ok';
            const bits = [T('session_mode', 'Mode') + ': ' + s.mode, s.present ? T('session_present', 'watch nearby') : T('session_absent', 'watch not seen')];
            if (s.failures) bits.push(T('session_failures', 'failures') + ': ' + s.failures);
            if (s.remaining_secs) bits.push(s.remaining_secs + ' s');
            if (s.mock) bits.push('MOCK');
            document.getElementById('sessionDetail').textContent = bits.join(' · ');
        }
        document.getElementById('sessionRecent').innerHTML = (r.recent || []).map(e =>
            esc(new Date(e.ts_ms).toLocaleTimeString()) + ' — <b>' + esc(e.event) + '</b> ' + esc(e.detail || '')).join('<br>');
    } catch (e) { console.error('refreshSession failed:', e); }
}

async function loadConfig() {
    try {
        const cfg = await invoke('get_config');
        document.getElementById('timeoutInput').value = cfg.auto_lock_timeout_sec;
        document.getElementById('rssiInput').value = cfg.rssi_threshold_offset_dbm;
        document.getElementById('challengeInput').value = cfg.challenge_timeout_sec;
        document.getElementById('logFileToggle').checked = cfg.log_to_file;
        document.getElementById('logConsoleToggle').checked = cfg.log_to_console;
        document.getElementById('logLevelSelect').value = cfg.log_level;
        document.getElementById('autoSigninToggle').checked = !!(cfg.auto_unlock && cfg.auto_unlock_on_resume);
        document.getElementById('unlockModeSelect').value = cfg.unlock_mode || 'confirm';
        document.getElementById('lockOnLeaveToggle').checked = cfg.lock_on_leave !== false;
    } catch (e) { console.error('loadConfig failed:', e); }
}

async function saveConfig() {
    try {
        // Start from the stored config: it has fields this form does not show
        // (auto_unlock, unlock_mode, MSA...) that a fresh object would reset.
        const cfg = await invoke('get_config');
        cfg.auto_lock_timeout_sec = parseInt(document.getElementById('timeoutInput').value);
        cfg.rssi_threshold_offset_dbm = parseInt(document.getElementById('rssiInput').value);
        cfg.challenge_timeout_sec = parseInt(document.getElementById('challengeInput').value);
        cfg.log_to_file = document.getElementById('logFileToggle').checked;
        cfg.log_to_console = document.getElementById('logConsoleToggle').checked;
        cfg.log_level = document.getElementById('logLevelSelect').value;
        const auto = document.getElementById('autoSigninToggle').checked;
        cfg.auto_unlock = auto; cfg.auto_unlock_on_resume = auto;
        cfg.unlock_mode = document.getElementById('unlockModeSelect').value;
        cfg.lock_on_leave = document.getElementById('lockOnLeaveToggle').checked;
        // Carry the MSA fields through: Config uses serde defaults, so omitting
        // them here would silently wipe the LAN settings on every Save.
        const msa = await invoke('get_msa_config');
        cfg.msa_server_url = msa.msa_server_url; cfg.msa_token = msa.msa_token; cfg.msa_account = msa.msa_account;
        await invoke('set_config', { config: cfg }); alert('💾 Saved!');
    } catch (e) { alert('❌ Save failed: ' + e); }
}

function msaStatusEl() { return document.getElementById('msaStatus'); }

function setMsaStatus(kind, text) {
    const el = msaStatusEl(); if (!el) return;
    el.textContent = text;
    el.className = kind === 'ok' ? 'status-ok' : (kind === 'bad' ? 'status-bad' : 'status-warn');
}

async function loadMsaConfig() {
    try {
        const msa = await invoke('get_msa_config');
        document.getElementById('msaServerUrlInput').value = msa.msa_server_url || '';
        document.getElementById('msaTokenInput').value = msa.msa_token || '';
        document.getElementById('msaAccountInput').value = msa.msa_account || '';
        // Old MSA relay is superseded by the Wi-Fi link: show it only when already configured.
        const sec = document.getElementById('msaSection'); if (sec) sec.style.display = (msa.msa_server_url || msa.linked) ? '' : 'none';
    } catch (e) { console.error('loadMsaConfig failed:', e); }
}

async function saveMsaConfig() {
    try {
        await invoke('set_msa_config', { cfg: {
            msa_server_url: document.getElementById('msaServerUrlInput').value,
            msa_token: document.getElementById('msaTokenInput').value,
            msa_account: document.getElementById('msaAccountInput').value,
        }});
        setMsaStatus('warn', window.WristKeyI18n ? window.WristKeyI18n.t('msa_status_saved') : 'Saved');
    } catch (e) { setMsaStatus('bad', (window.WristKeyI18n ? window.WristKeyI18n.t('msa_status_error') : 'Error') + ': ' + e); }
}

async function checkMsaConnection() {
    const btn = document.getElementById('msaCheckBtn');
    const t = (k, f) => (window.WristKeyI18n ? window.WristKeyI18n.t(k) : f);
    // Persist first so the check uses exactly what the user typed.
    await saveMsaConfig();
    btn.disabled = true;
    setMsaStatus('warn', t('msa_status_checking', 'Checking…'));
    try {
        const r = await invoke('check_msa_connection');
        if (r.status !== 'success') setMsaStatus('bad', t('msa_status_error', 'Error') + ': ' + r.message);
        else if (r.linked) setMsaStatus('ok', t('msa_status_linked', 'Linked') + ': ' + r.binding.wristkey_id);
        else setMsaStatus('warn', t('msa_status_unlinked', 'Watch not registered yet'));
    } catch (e) { setMsaStatus('bad', t('msa_status_error', 'Error') + ': ' + e); }
    finally { btn.disabled = false; }
}

async function refreshMsaServerStatus() {
    const t = (k, f) => (window.WristKeyI18n ? window.WristKeyI18n.t(k) : f);
    try {
        const s = await invoke('msa_server_status');
        const el = document.getElementById('msaProcStatus');
        el.textContent = s.running ? t('msa_proc_running', 'running') : t('msa_proc_stopped', 'stopped');
        el.className = s.running ? 'status-ok' : 'status-warn';
        document.getElementById('msaExePath').textContent = s.executable || t('msa_proc_noexe', 'wristkey-msa.exe not found next to the app; build it with server/build-server.cmd build');
    } catch (e) { console.error('refreshMsaServerStatus failed:', e); }
}

async function startMsaServer() {
    const btn = document.getElementById('msaStartBtn');
    const t = (k, f) => (window.WristKeyI18n ? window.WristKeyI18n.t(k) : f);
    btn.disabled = true;
    try {
        // Reuse the saved token when the field is blank: the watch needs the
        // same one, and typing it twice is a good way to get it wrong.
        const msa = await invoke('get_msa_config');
        const token = document.getElementById('msaTokenInput').value.trim() || (msa.msa_token || '');
        const info = await invoke('start_msa_server', {
            listen: document.getElementById('msaListenInput').value.trim() || null, token: token || null,
        });
        await refreshMsaServerStatus();
        await checkMsaConnection();
        if (!token) setMsaStatus('warn', t('msa_proc_no_token', 'Started without a token: the watch cannot register.'));
        else setMsaStatus('ok', t('msa_proc_started', 'Server started') + ' (' + info + ')');
    } catch (e) { setMsaStatus('bad', '❌ ' + e); }
    finally { btn.disabled = false; }
}

async function stopMsaServer() {
    const btn = document.getElementById('msaStopBtn');
    btn.disabled = true;
    try { await invoke('stop_msa_server'); await refreshMsaServerStatus(); }
    catch (e) { setMsaStatus('bad', '❌ ' + e); }
    finally { btn.disabled = false; }
}

async function detectLanAddress() {
    const btn = document.getElementById('msaDetectBtn');
    btn.disabled = true;
    try {
        const addr = await invoke('get_local_lan_address');
        document.getElementById('msaLocalAddressInput').value = addr;
        setMsaStatus('ok', 'Detected: ' + addr);
    } catch (e) { setMsaStatus('bad', 'Detection failed: ' + e); }
    finally { btn.disabled = false; }
}

async function bootstrapLan() {
    try {
        const b = await invoke('get_lan_bootstrap');
        if (b.token && document.getElementById('msaTokenInput').value.trim() === '') {
            document.getElementById('msaTokenInput').value = b.token;
        }
        if (b.pc_name && document.getElementById('msaAccountInput').value.trim() === '') {
            document.getElementById('msaAccountInput').value = b.pc_name;
        }
        setMsaStatus('ok', 'LAN bootstrap ready — token generated, PC: ' + b.pc_name);
    } catch (e) { console.error('bootstrapLan failed:', e); }
}

async function fixSigninTiles() {
    try {
        const r = await invoke('fix_signin_tiles');
        if (r === 'elevating') { alert('🛡 Approve the administrator (UAC) prompt. The repair finishes automatically in the elevated window.'); return; }
        alert('✅ Sign-in tiles repaired. WristKey should appear once on the lock screen.');
        await refreshStatus();
    } catch (e) { alert('❌ Fix failed: ' + e); }
}

async function toggleDaemon() {
    const enabled = document.getElementById('daemonToggle').checked;
    try { await invoke(enabled ? 'start_daemon' : 'stop_daemon'); daemonEnabled = enabled; await refreshStatus(); }
    catch (e) { alert('Toggle daemon failed: ' + e); document.getElementById('daemonToggle').checked = !enabled; }
}
async function lockNow() { try { await invoke('lock_screen'); } catch (e) { alert('Lock failed: ' + e); } }
async function setWindowsPassword() {
    const pwd = document.getElementById('winPasswordInput').value;
    if (!pwd) { alert('Enter your Windows password'); return; }
    try { await invoke('set_windows_password', { password: pwd }); alert('💾 Windows password encrypted and saved!'); document.getElementById('winPasswordInput').value = ''; }
    catch (e) { alert('❌ Failed: ' + e); }
}
async function registerCP() { try { const r = await invoke('register_credential_provider'); if (r === 'elevating') { alert('🛡 Approve the administrator (UAC) prompt. Setup finishes automatically in the elevated window — then check Sign-in options and press Refresh.'); return; } alert('✅ Credential Provider registered! Restart PC to apply.'); await refreshStatus(); } catch (e) { alert('❌ Registration failed: ' + e); } }
async function unregisterCP() { if (!confirm('Unregister Credential Provider?')) return; try { const r = await invoke('unregister_credential_provider'); if (r === 'elevating') { alert('🛡 Approve the administrator (UAC) prompt. Setup finishes automatically in the elevated window — then check Sign-in options and press Refresh.'); return; } alert('✅ Unregistered. Restart PC to apply.'); await refreshStatus(); } catch (e) { alert('❌ Failed: ' + e); } }
async function loadLogDir() { try { const path = await invoke('get_log_dir'); const el = document.getElementById('logDirPath'); if (el) el.textContent = path; } catch (e) { console.error('loadLogDir failed:', e); } }
function copyLogDir() { const el = document.getElementById('logDirPath'); if (!el || el.textContent === 'Loading…') return; navigator.clipboard.writeText(el.textContent).then(() => { const btn = document.getElementById('copyLogDirBtn'); const old = btn.textContent; btn.textContent = '✅ Copied!'; setTimeout(() => btn.textContent = old, 1500); }); }
function showTab(tab) { document.querySelectorAll('.tab-content').forEach(el => el.classList.remove('active')); document.querySelectorAll('.tab-btn').forEach(el => el.classList.remove('active')); document.getElementById('tab-' + tab).classList.add('active'); document.querySelector(`[data-tab="${tab}"]`).classList.add('active'); }

let pcTouchTrainingActive = false;
let pcTouchTrained = false;
let watchTrainingSubscribed = false;

async function refreshPcTouchStatus() { /* kept for backward compat */ }

async function startWatchTraining() {
    const btn = document.getElementById('watchTrainStartBtn');
    btn.disabled = true; btn.textContent = '⏳ Starting...';
    try {
        await invoke('start_watch_training');
        document.getElementById('watchTrainLabel').textContent = 'Starting...';
        document.getElementById('watchTrainLabel').className = 'status-warn';
        // Auto-subscribe if not already
        if (!watchTrainingSubscribed) await subscribeWatchTraining();
    } catch (e) { alert('Failed: ' + e); }
    finally { btn.disabled = false; btn.textContent = '🎯 Start Training on Watch'; }
}

async function subscribeWatchTraining() {
    const btn = document.getElementById('watchTrainSubBtn');
    btn.disabled = true; btn.textContent = '⏳ Subscribing...';
    try {
        await invoke('subscribe_watch_training');
        watchTrainingSubscribed = true;
        btn.textContent = '📡 Subscribed';
        // Start polling
        if (!window._trainingPollInterval) {
            window._trainingPollInterval = setInterval(pollWatchTraining, 500);
        }
    } catch (e) { alert('Subscribe failed: ' + e); }
    finally { btn.disabled = false; }
}

async function pollWatchTraining() {
    try {
        const s = await invoke('get_watch_training_status');
        const label = document.getElementById('watchTrainLabel');
        const detail = document.getElementById('watchTrainDetail');
        if (!label) return;
        label.textContent = s.state;
        if (s.state === 'idle') { label.className = 'status-warn'; detail.style.display = 'none'; }
        else if (s.state === 'prep') { label.className = 'status-warn'; detail.style.display = 'block'; detail.textContent = `Phase 1/2 — Hold your hand near the zone\nCountdown: ${s.countdown}s\nRemember: no taps are needed`; }
        else if (s.state === 'record') { label.className = 'status-ok'; detail.style.display = 'block'; detail.textContent = `Phase 2/2 — Hold the watch in the zone\nCountdown: ${s.countdown}s\nRSSI: ${s.zone_rssi ?? '—'} dBm · samples: ${s.samples || 0}`; }
        else if (s.state === 'done') { label.className = 'status-ok'; detail.style.display = 'block'; detail.textContent = `Zone trained!\nBaseline RSSI: ${s.zone_rssi ?? '—'} dBm`; }
        else if (s.state === 'starting') { label.className = 'status-warn'; detail.style.display = 'block'; detail.textContent = 'Watch is starting training...'; }
        else if (s.state === 'cancelled') { label.className = 'status-warn'; detail.style.display = 'block'; detail.textContent = 'Training cancelled'; }
    } catch (e) { console.error('pollWatchTraining failed:', e); }
}

function startPcTouchTraining() { /* removed */ }
async function clearPcTouchPoint() { /* removed */ }
async function testPcTouchPoint() { /* removed */ }

async function refreshServiceStatus() {
    try {
        const status = await invoke('get_windows_service_status');
        const el = document.getElementById('svcStatus');
        if (el) {
            el.textContent = status;
            if (status.includes('Running')) { el.className = 'status-ok'; }
            else if (status.includes('Stopped')) { el.className = 'status-warn'; }
            else if (status.includes('not installed') || status.includes('not available')) { el.className = 'status-warn'; }
            else { el.className = 'status-warn'; }
        }
    } catch (e) {
        const el = document.getElementById('svcStatus');
        if (el) { el.textContent = 'Error: ' + e; el.className = 'status-warn'; }
    }
}

async function installService() {
    const btn = document.getElementById('svcInstallBtn');
    btn.disabled = true; btn.textContent = '⏳ Installing...';
    try {
        await invoke('install_windows_service');
        alert('✅ Service installed! Start it with: net start WristKey');
        await refreshServiceStatus();
    } catch (e) { alert('❌ Install failed: ' + e); }
    finally { btn.disabled = false; btn.textContent = '📦 Install Service'; }
}

async function uninstallService() {
    if (!confirm('Uninstall WristKey service?')) return;
    const btn = document.getElementById('svcUninstallBtn');
    btn.disabled = true; btn.textContent = '⏳ Uninstalling...';
    try {
        await invoke('uninstall_windows_service');
        alert('✅ Service uninstalled.');
        await refreshServiceStatus();
    } catch (e) { alert('❌ Uninstall failed: ' + e); }
    finally { btn.disabled = false; btn.textContent = '🗑 Uninstall Service'; }
}


// ---- Wi-Fi (LAN) link: server state comes from the service via wifi_status.json; changes go through an elevated helper ----
let wifiLast = null;
async function refreshWifi() {
    const st = document.getElementById('wifiState'); if (!st) return;
    let v; try { v = await invoke('get_wifi_status'); } catch (e) { return; }
    wifiLast = v;
    const on = v && v.enabled && v.fresh;
    st.textContent = on ? t('wifi_running') : (v && v.configured ? t('wifi_restart_needed') : t('wifi_off'));
    const btn = document.getElementById('wifiToggleBtn'); btn.textContent = (v && (v.enabled || v.configured)) ? t('wifi_disable') : t('wifi_enable_btn');
    document.getElementById('wifiInfo').style.display = on ? 'block' : 'none';
    if (!on) return;
    document.getElementById('wifiAddr').textContent = (v.address || '?') + ':' + v.port;
    document.getElementById('wifiFp').textContent = v.fingerprint || '';
    const left = v.pairing_remaining || 0;
    document.getElementById('wifiCodeBox').style.display = (left > 0 && v.code) ? 'block' : 'none';
    document.getElementById('wifiPairStopBtn').style.display = left > 0 ? 'inline-block' : 'none';
    if (v.code) document.getElementById('wifiCode').textContent = v.code;
    document.getElementById('wifiCodeLeft').textContent = left;
    const box = document.getElementById('wifiPeers'); box.innerHTML = '';
    const peers = v.peers || [];
    if (!peers.length) { box.innerHTML = '<p class="hint">' + t('wifi_no_peers') + '</p>'; return; }
    for (const p of peers) {
        const row = document.createElement('div'); row.className = 'toggle-row';
        const info = document.createElement('div'); const name = document.createElement('strong'); name.textContent = p.name || '?';
        const fp = document.createElement('p'); fp.className = 'hint'; fp.style.fontSize = '11px'; fp.textContent = (p.fingerprint || '').slice(0, 16) + '…';
        info.append(name, fp);
        const rm = document.createElement('button'); rm.className = 'btn'; rm.type = 'button'; rm.textContent = t('wifi_remove');
        rm.addEventListener('click', () => wifiAdmin('remove', p.fingerprint));
        row.append(info, rm); box.appendChild(row);
    }
}
async function wifiAdmin(action, arg) {
    try { await invoke('wifi_admin', { action, arg: arg || null }); setTimeout(refreshWifi, 1500); }
    catch (e) { alert(String(e)); }
}

document.addEventListener('DOMContentLoaded', function() {
    window.WristKeyI18n.init().then(function() {
        window.WristKeyI18n.applyTranslations();
    });

    var langSelect = document.getElementById('langSelect');
    if (langSelect) {
        langSelect.value = window.WristKeyI18n.getCurrentLang();
        langSelect.addEventListener('change', function(e) {
            window.WristKeyI18n.loadLanguage(e.target.value).then(function() {
                window.WristKeyI18n.applyTranslations();
            });
        });
    }

    document.querySelectorAll('.tab-btn').forEach(function(btn) {
        btn.addEventListener('click', function() { showTab(btn.dataset.tab); });
    });
    document.getElementById('daemonToggle').addEventListener('change', toggleDaemon);
    document.getElementById('scanBtn').addEventListener('click', scanDevices);
    document.getElementById('diagRefreshBtn').addEventListener('click', measureRssi);
    document.getElementById('saveConfigBtn').addEventListener('click', saveConfig);
    document.getElementById('lockNowBtn').addEventListener('click', lockNow);
    const cpBtn = document.getElementById('cpRegisterBtn'); if (cpBtn) cpBtn.addEventListener('click', registerCP);
    const cpUnregBtn = document.getElementById('cpUnregisterBtn'); if (cpUnregBtn) cpUnregBtn.addEventListener('click', unregisterCP);
    const winPwdBtn = document.getElementById('winPasswordBtn'); if (winPwdBtn) winPwdBtn.addEventListener('click', setWindowsPassword);
    const copyLogBtn = document.getElementById('copyLogDirBtn'); if (copyLogBtn) copyLogBtn.addEventListener('click', copyLogDir);
    const msaSaveBtn = document.getElementById('msaSaveBtn'); if (msaSaveBtn) msaSaveBtn.addEventListener('click', saveMsaConfig);
    const msaCheckBtn = document.getElementById('msaCheckBtn'); if (msaCheckBtn) msaCheckBtn.addEventListener('click', checkMsaConnection);
    const msaStartBtn = document.getElementById('msaStartBtn'); if (msaStartBtn) msaStartBtn.addEventListener('click', startMsaServer);
    const msaStopBtn = document.getElementById('msaStopBtn'); if (msaStopBtn) msaStopBtn.addEventListener('click', stopMsaServer);
    const svcInstallBtn = document.getElementById('svcInstallBtn'); if (svcInstallBtn) svcInstallBtn.addEventListener('click', installService);
    const svcUninstallBtn = document.getElementById('svcUninstallBtn'); if (svcUninstallBtn) svcUninstallBtn.addEventListener('click', uninstallService);
    // Auto-detect LAN address and bootstrap token on load
    detectLanAddress();
    bootstrapLan();
    document.getElementById('msaDetectBtn')?.addEventListener('click', detectLanAddress);
    document.getElementById('cpFixBtn')?.addEventListener('click', fixSigninTiles);
    document.getElementById('wifiToggleBtn')?.addEventListener('click', () => { const v = wifiLast || {}; wifiAdmin((v.enabled || v.configured) ? 'disable' : 'enable'); });
    document.getElementById('wifiPairBtn')?.addEventListener('click', () => wifiAdmin('pair_start'));
    document.getElementById('wifiPairStopBtn')?.addEventListener('click', () => wifiAdmin('pair_stop'));
    refreshWifi(); setInterval(refreshWifi, 2000);
    refreshStatus(); refreshDevices(); loadConfig(); loadMsaConfig(); refreshMsaServerStatus(); loadLogDir(); refreshServiceStatus(); setInterval(refreshStatus, 3000); refreshSession(); setInterval(refreshSession, 2000); setInterval(measureRssi, 5000); setInterval(refreshServiceStatus, 10000);
});
