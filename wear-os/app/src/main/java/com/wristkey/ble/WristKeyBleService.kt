package com.wristkey.ble

import android.app.*
import android.bluetooth.*
import android.bluetooth.le.*
import android.content.*
import android.os.*
import android.util.*
import androidx.core.app.NotificationCompat
import com.wristkey.R
import com.wristkey.WristKeySettings
import com.wristkey.net.LanClient
import com.wristkey.net.LinkClient
import com.wristkey.security.KeyStoreManager
import com.wristkey.sensors.MotionDetector
import com.wristkey.sensors.OnBodyDetector
import com.wristkey.ui.PairingActivity
import com.wristkey.ui.TrainingActivity
import com.wristkey.ui.UnlockActivity
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

class WristKeyBleService : Service() {
    companion object {
        private const val TAG = "WristKeyBleService"
        private const val DEBUG_TAG = "WristKeyBLE"
        private const val NOTIFICATION_ID = 1
        private const val CHALLENGE_NOTIFICATION_ID = 2
        private const val CHANNEL_ID = "wristkey_ble_channel"
        private const val CHALLENGE_CHANNEL_ID = "wristkey_confirm_channel"
        private const val CHALLENGE_CONFIRM_TIMEOUT_MS = 10_000L
        // Unlock challenge = nonce(16) + timestamp(8). A PC in "confirm" mode appends
        // one flags byte; the watch strips it before signing (the PC verifies the 24 bytes).
        private const val UNLOCK_CHALLENGE_LEN = 24
        private const val FLAG_REQUIRE_TAP = 1
        // Shared with the settings UI so the paired PC list reflects reality.
        const val PREFS_NAME = "WristKeyPrefs"
        const val PREFS_PAIRED_ADDRESS = "paired_device_address"
        const val PREFS_PAIRED_NAME = "paired_device_name"
        private const val PREFS_PAIRING_KEY = "pairing_key"
        private const val PREFS_PAIRING_PIN = "pairing_pin"
        // Sent by the settings UI to forget the current paired PC and return
        // the watch to new-PC pairing mode.
        const val ACTION_FORGET_DEVICE = "com.wristkey.FORGET_DEVICE"
        // Extra on UnlockActivity marking it as a challenge confirmation
        // (no recent wrist motion) rather than a password-unlock request.
        const val EXTRA_CHALLENGE_CONFIRM = "challenge_confirm"
        private val CCCD_UUID = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb")
        val SERVICE_UUID = UUID.fromString("a1b2c3d4-e5f6-7890-abcd-ef1234567890")
        val CHALLENGE_CHAR_UUID = UUID.fromString("a1b2c3d4-e5f6-7890-abcd-ef1234567891")
        val RESPONSE_CHAR_UUID = UUID.fromString("a1b2c3d4-e5f6-7890-abcd-ef1234567892")
        val PUBLIC_KEY_CHAR_UUID = UUID.fromString("a1b2c3d4-e5f6-7890-abcd-ef1234567893")
        val CONFIG_CHAR_UUID = UUID.fromString("a1b2c3d4-e5f6-7890-abcd-ef1234567894")
        val UNLOCK_REQUEST_UUID = UUID.fromString("a1b2c3d4-e5f6-7890-abcd-ef1234567895")
        val UNLOCK_RESPONSE_UUID = UUID.fromString("a1b2c3d4-e5f6-7890-abcd-ef1234567896")
        val PAIRING_KEY_CHAR_UUID = UUID.fromString("a1b2c3d4-e5f6-7890-abcd-ef1234567897")
        val PC_NAME_CHAR_UUID = UUID.fromString("a1b2c3d4-e5f6-7890-abcd-ef1234567898")
        val TRAINING_CONTROL_UUID = UUID.fromString("a1b2c3d4-e5f6-7890-abcd-ef1234567899")
    }

    private val binder = LocalBinder()
    private var bluetoothAdapter: BluetoothAdapter? = null
    private var gattServer: BluetoothGattServer? = null
    private var advertiseCallback: AdvertiseCallback? = null
    private var responseCharacteristic: BluetoothGattCharacteristic? = null
    private var challengeCharacteristic: BluetoothGattCharacteristic? = null
    private var publicKeyCharacteristic: BluetoothGattCharacteristic? = null
    private var configCharacteristic: BluetoothGattCharacteristic? = null
    private var unlockRequestCharacteristic: BluetoothGattCharacteristic? = null
    private var unlockResponseCharacteristic: BluetoothGattCharacteristic? = null
    private var pairingKeyCharacteristic: BluetoothGattCharacteristic? = null
    private var pcNameCharacteristic: BluetoothGattCharacteristic? = null
    private var trainingControlCharacteristic: BluetoothGattCharacteristic? = null
    private var connectedDevice: BluetoothDevice? = null
    private var pairingDeviceAddress: String? = null
    private var requestingPcName: String? = null
    private var currentChallenge: ByteArray? = null
    // Challenge awaiting explicit user confirmation on the watch (motion gate).
    private var pendingChallenge: ByteArray? = null
    /** Set while a challenge that arrived over Wi-Fi/RFCOMM is being answered; null => answer over BLE. */
    @Volatile private var activeLinkReply: LinkClient.Reply? = null
    private var wifiLink: LinkClient.Handle? = null
    private var rfcommLink: LinkClient.Handle? = null
    @Volatile private var linkLabel: String = ""
    fun activeLinkLabel(): String = linkLabel

    private val linkListener = object : LinkClient.Listener {
        override fun onChallenge(challenge: ByteArray, reply: LinkClient.Reply) {
            mainHandler.post {
                activeLinkReply = reply
                if (!respondToPairedChallenge(null, challenge)) { activeLinkReply = null; reply.reject("not paired") }
            }
        }
        override fun onCancel() { mainHandler.post { activeLinkReply = null } }
        override fun onState(connected: Boolean, label: String) { linkLabel = if (connected) label else ""; debug("Link $label ${if (connected) "connected" else "down"}") }
    }

    /** Save and (re)start Wi-Fi / RFCOMM links. Pass null/blank to disable a link. */
    fun configureLinks(wifiHost: String?, wifiPort: Int, pcFingerprint: String?, rfcommAddress: String?) {
        prefs.edit().putString("link_wifi_host", wifiHost).putInt("link_wifi_port", wifiPort)
            .putString("link_pc_fp", pcFingerprint).putString("link_rfcomm_addr", rfcommAddress).apply()
        startLinks()
    }

    private fun startLinks() {
        wifiLink?.close(); rfcommLink?.close(); wifiLink = null; rfcommLink = null
        val alias = "WristKeyECDSA"
        val host = prefs.getString("link_wifi_host", null); val fp = prefs.getString("link_pc_fp", null)
        if (!host.isNullOrBlank() && !fp.isNullOrBlank())
            wifiLink = LinkClient.start(LinkClient.Target.Wifi(host, prefs.getInt("link_wifi_port", 47653), fp), alias, linkListener)
        val bt = prefs.getString("link_rfcomm_addr", null)
        if (!bt.isNullOrBlank()) rfcommLink = LinkClient.start(LinkClient.Target.Rfcomm(bt), alias, linkListener)
    }
    private val mainHandler = Handler(Looper.getMainLooper())
    private val challengeTimeoutRunnable = object : Runnable { override fun run() { onChallengeConfirmationTimeout() } }
    private var challengeTimeoutScheduled = false
    private var wakeLock: PowerManager.WakeLock? = null
    private val keyStoreManager = KeyStoreManager()
    private val motionDetector by lazy { MotionDetector(this) }
    private val onBodyDetector by lazy { OnBodyDetector(this) }
    private val prefs by lazy { getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE) }
    private val settings by lazy { WristKeySettings(this) }
    // Live LAN/MSA unlock: a PC without Bluetooth asks the wristkey-msa
    // server for a presence proof instead of handing the password over on a
    // stale binding alone. Polled on a background coroutine, same
    // motion-gate / explicit-confirmation split as the BLE challenge path.
    private val lanScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var lanPollJob: kotlinx.coroutines.Job? = null
    private var lastHandledLanNonce: String? = null
    private data class PendingLanUnlock(val url: String, val token: String?, val wristkeyId: String, val nonceB64: String)
    private var pendingLanUnlock: PendingLanUnlock? = null
    private val lanChallengeTimeoutRunnable = object : Runnable { override fun run() { onLanChallengeConfirmationTimeout() } }
    private var lanChallengeTimeoutScheduled = false
    private var pairedDeviceAddress: String? = null
    private var pairedDeviceName: String? = null
    private var currentPin = 0
    private var lastRssi = 0
    private var previousRssi: Int? = null
    private val proximityTracker = ProximityRssiTracker()
    private var proximityState = ProximityRssiTracker.State.UNKNOWN
    private var knownDeviceConnected = false
    private val pairingMode = AtomicBoolean(false)
    private val _pairingRequested = AtomicBoolean(false)
    val pairingRequested get() = _pairingRequested
    private val _userPresent = AtomicBoolean(false)
    val userPresent get() = _userPresent
    private val _userPresentCountdown = AtomicInteger(0)
    val userPresentCountdown get() = _userPresentCountdown
    // Training state broadcast to connected PC
    var trainingState: String = "idle"
        private set

    inner class LocalBinder : Binder() { fun getService() = this@WristKeyBleService }
    private fun debug(message: String) = Log.i(DEBUG_TAG, message)

    override fun onCreate() {
        super.onCreate()
        pairedDeviceAddress = prefs.getString(PREFS_PAIRED_ADDRESS, null)
        pairedDeviceName = prefs.getString(PREFS_PAIRED_NAME, null)
        currentPin = prefs.getInt(PREFS_PAIRING_PIN, 0).let { saved ->
            if (saved in 1000..9999) saved else (1000..9999).random().also { prefs.edit().putInt(PREFS_PAIRING_PIN, it).apply() }
        }
        val manager = getSystemService(Context.BLUETOOTH_SERVICE) as BluetoothManager
        bluetoothAdapter = manager.adapter
        if (bluetoothAdapter == null) { stopSelf(); return }
        startLinks()
        val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
        wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "WristKey::BleWakeLock")
        wakeLock?.acquire(10 * 60 * 1000L)
        createNotificationChannel()
        startForeground(NOTIFICATION_ID, buildNotification())
        startGattServer()
        if (isPaired()) startAdvertising()
        registerBluetoothStateReceiver(); registerUnlockReceiver(); registerForgetReceiver()
        motionDetector.start()
        onBodyDetector.start()
        startLanUnlockPolling()
        debug("BLE service created; paired=${isPaired()} advertising=${isAdvertising()} pinPersisted=true pairingMode=${pairingMode.get()}")
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // adb shell am startservice -n com.wristkey/.ble.WristKeyBleService -a com.wristkey.CONFIGURE_LINKS \
        //   --es wifi_host 192.168.1.10 --ei wifi_port 47653 --es pc_fp <hex> --es rfcomm_addr AA:BB:..
        if (intent?.action == "com.wristkey.CONFIGURE_LINKS") {
            configureLinks(intent.getStringExtra("wifi_host"), intent.getIntExtra("wifi_port", 47653),
                intent.getStringExtra("pc_fp"), intent.getStringExtra("rfcomm_addr"))
        }
        wakeLock?.let { if (!it.isHeld) it.acquire(10 * 60 * 1000L) }
        if (gattServer == null) startGattServer()
        if (isPaired() && advertiseCallback == null) startAdvertising()
        return START_STICKY
    }

    override fun onBind(intent: Intent): IBinder = binder

    private fun createNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val manager = getSystemService(NotificationManager::class.java)
            manager.createNotificationChannel(NotificationChannel(CHANNEL_ID, getString(R.string.notification_channel_ble), NotificationManager.IMPORTANCE_LOW))
            manager.createNotificationChannel(NotificationChannel(CHALLENGE_CHANNEL_ID, getString(R.string.notification_channel_confirm), NotificationManager.IMPORTANCE_HIGH))
        }
    }
    private fun buildNotification() = NotificationCompat.Builder(this, CHANNEL_ID)
        .setContentTitle(getString(R.string.notification_title))
        .setContentText(if (isPaired()) getString(R.string.notification_paired, getPairedDeviceAddress()) else getString(R.string.notification_setup, getAdvertisePin()))
        .setSmallIcon(R.drawable.ic_launcher).setOngoing(true).build()
    fun updateNotification() = getSystemService(NotificationManager::class.java).notify(NOTIFICATION_ID, buildNotification())
    fun getAdvertisePin() = String.format("%04d", currentPin)
    fun getPairedDeviceAddress() = pairedDeviceAddress
    fun getCurrentBluetoothAddress() = bluetoothAdapter?.address
    fun getRequestingPcName() = requestingPcName
    fun getPairedDeviceName() = pairedDeviceName
    fun getPairingDeviceAddress() = pairingDeviceAddress ?: "--"
    fun getCurrentChallengeSize() = currentChallenge?.size ?: 0
    fun hasPendingPairing() = pairingDeviceAddress != null && currentChallenge != null
    fun getLastRssi() = lastRssi
    fun getProximityState() = proximityState.name
    fun getFilteredRssi(): Double? = proximityTracker.snapshot().filteredRssi
    fun isPaired() = pairedDeviceAddress != null
    fun isAdvertising() = advertiseCallback != null
    fun getPairedDeviceCount() = if (isPaired()) 1 else 0
    fun getConnectedDeviceAddress() = connectedDevice?.address ?: "--"
    fun getDeviceName() = pairedDeviceName ?: pairedDeviceAddress ?: getString(R.string.default_unknown)

    fun setPairedDevice(address: String, name: String) {
        pairedDeviceAddress = address; pairedDeviceName = name; pairingMode.set(false)
        prefs.edit().putString(PREFS_PAIRED_ADDRESS, address).putString(PREFS_PAIRED_NAME, name).apply()
        stopAdvertising(); startAdvertising(); updateNotification()
    }
    fun setPairedDeviceAddress(address: String) { pairedDeviceAddress = address; prefs.edit().putString(PREFS_PAIRED_ADDRESS, address).apply() }
    fun clearPairedDevice() { pairedDeviceAddress = null; pairedDeviceName = null; prefs.edit().remove(PREFS_PAIRED_ADDRESS).remove(PREFS_PAIRED_NAME).remove(PREFS_PAIRING_KEY).apply(); proximityTracker.reset(); proximityState = ProximityRssiTracker.State.UNKNOWN; updateNotification() }
    fun forgetDevice() { stopAdvertising(); clearPairedDevice(); stopGattServer(); resetPin(); pairingMode.set(true); startGattServer(); startAdvertising(); updateNotification(); debug("New PC pairing mode enabled") }
    fun resetPin() {
        currentPin = (1000..9999).random()
        prefs.edit().putInt(PREFS_PAIRING_PIN, currentPin).apply()
        updateNotification()
        debug("Pairing PIN regenerated for new PC setup")
    }
    fun rejectPairing() { _pairingRequested.set(false); currentChallenge = null; pairingDeviceAddress = null; requestingPcName = null }

    fun sendTrainingState(state: String, extras: Map<String, Any> = emptyMap()) {
        trainingState = state
        val json = org.json.JSONObject().apply {
            put("state", state)
            extras.forEach { (k, v) -> put(k, v) }
        }
        val data = json.toString().toByteArray()
        trainingControlCharacteristic?.value = data
        connectedDevice?.let { device ->
            try { gattServer?.notifyCharacteristicChanged(device, trainingControlCharacteristic, false) }
            catch (e: Exception) { Log.e(TAG, "Training state notify failed", e) }
        }
        debug("Training state -> $state ${extras}")
    }

    private fun showPairingActivity() {
        if (!pairingMode.get() || isPaired()) return
        try { startActivity(Intent(this, PairingActivity::class.java).apply { flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP; putExtra("pcName", requestingPcName ?: getString(R.string.default_pc_name)); putExtra("pcAddress", pairingDeviceAddress ?: "") }) }
        catch (e: Exception) { Log.e(TAG, "Failed to open pairing UI", e) }
    }

    fun startAdvertising() {
        val adapter = bluetoothAdapter ?: return
        if (advertiseCallback != null || !adapter.isEnabled) return
        val advertiser = adapter.bluetoothLeAdvertiser ?: return
        val builder = AdvertiseData.Builder().addServiceUuid(ParcelUuid(SERVICE_UUID)).setIncludeDeviceName(false)
        if (pairingMode.get() && !isPaired()) builder.addManufacturerData(0xFFFF, getAdvertisePin().toByteArray())
        val data = builder.build()
        val callback = object : AdvertiseCallback() {
            override fun onStartSuccess(settingsInEffect: AdvertiseSettings?) { debug("Advertising started mode=${if (pairingMode.get()) "NEW_PAIRING" else "RECONNECT"} pinVisible=${pairingMode.get() && !isPaired()}") }
            override fun onStartFailure(errorCode: Int) { Log.e(TAG, "Advertising failed: $errorCode"); advertiseCallback = null }
        }
        advertiser.startAdvertising(AdvertiseSettings.Builder().setAdvertiseMode(AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY).setConnectable(true).setTimeout(0).setTxPowerLevel(AdvertiseSettings.ADVERTISE_TX_POWER_HIGH).build(), data, AdvertiseData.Builder().setIncludeDeviceName(true).build(), callback)
        advertiseCallback = callback
    }
    fun stopAdvertising() { advertiseCallback?.let { bluetoothAdapter?.bluetoothLeAdvertiser?.stopAdvertising(it) }; advertiseCallback = null }
    private fun cccd() = BluetoothGattDescriptor(CCCD_UUID, BluetoothGattDescriptor.PERMISSION_READ or BluetoothGattDescriptor.PERMISSION_WRITE)

    private fun startGattServer() {
        if (gattServer != null) return
        val manager = getSystemService(Context.BLUETOOTH_SERVICE) as BluetoothManager
        gattServer = manager.openGattServer(this, gattServerCallback) ?: return
        val service = BluetoothGattService(SERVICE_UUID, BluetoothGattService.SERVICE_TYPE_PRIMARY)
        challengeCharacteristic = BluetoothGattCharacteristic(CHALLENGE_CHAR_UUID, BluetoothGattCharacteristic.PROPERTY_WRITE or BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE, BluetoothGattCharacteristic.PERMISSION_WRITE)
        responseCharacteristic = BluetoothGattCharacteristic(RESPONSE_CHAR_UUID, BluetoothGattCharacteristic.PROPERTY_NOTIFY or BluetoothGattCharacteristic.PROPERTY_READ, BluetoothGattCharacteristic.PERMISSION_READ).also { it.addDescriptor(cccd()) }
        publicKeyCharacteristic = BluetoothGattCharacteristic(PUBLIC_KEY_CHAR_UUID, BluetoothGattCharacteristic.PROPERTY_READ, BluetoothGattCharacteristic.PERMISSION_READ)
        configCharacteristic = BluetoothGattCharacteristic(CONFIG_CHAR_UUID, BluetoothGattCharacteristic.PROPERTY_READ or BluetoothGattCharacteristic.PROPERTY_WRITE, BluetoothGattCharacteristic.PERMISSION_READ or BluetoothGattCharacteristic.PERMISSION_WRITE)
        unlockRequestCharacteristic = BluetoothGattCharacteristic(UNLOCK_REQUEST_UUID, BluetoothGattCharacteristic.PROPERTY_WRITE, BluetoothGattCharacteristic.PERMISSION_WRITE)
        unlockResponseCharacteristic = BluetoothGattCharacteristic(UNLOCK_RESPONSE_UUID, BluetoothGattCharacteristic.PROPERTY_NOTIFY or BluetoothGattCharacteristic.PROPERTY_READ, BluetoothGattCharacteristic.PERMISSION_READ).also { it.addDescriptor(cccd()) }
        pairingKeyCharacteristic = BluetoothGattCharacteristic(PAIRING_KEY_CHAR_UUID, BluetoothGattCharacteristic.PROPERTY_WRITE, BluetoothGattCharacteristic.PERMISSION_WRITE)
        pcNameCharacteristic = BluetoothGattCharacteristic(PC_NAME_CHAR_UUID, BluetoothGattCharacteristic.PROPERTY_WRITE, BluetoothGattCharacteristic.PERMISSION_WRITE)
        trainingControlCharacteristic = BluetoothGattCharacteristic(TRAINING_CONTROL_UUID, BluetoothGattCharacteristic.PROPERTY_NOTIFY or BluetoothGattCharacteristic.PROPERTY_READ, BluetoothGattCharacteristic.PERMISSION_READ).also { it.addDescriptor(cccd()) }
        listOf(challengeCharacteristic, responseCharacteristic, publicKeyCharacteristic, configCharacteristic, unlockRequestCharacteristic, unlockResponseCharacteristic, pairingKeyCharacteristic, pcNameCharacteristic, trainingControlCharacteristic).forEach { service.addCharacteristic(it) }
        if (gattServer?.addService(service) != true) Log.e(TAG, "GATT addService failed")
    }

    private fun stopGattServer() {
        gattServer?.close(); gattServer = null; connectedDevice = null
        challengeCharacteristic = null; responseCharacteristic = null; publicKeyCharacteristic = null; configCharacteristic = null; unlockRequestCharacteristic = null; unlockResponseCharacteristic = null; pairingKeyCharacteristic = null; pcNameCharacteristic = null; trainingControlCharacteristic = null
        proximityTracker.reset(); proximityState = ProximityRssiTracker.State.UNKNOWN; previousRssi = null
    }

    private fun updateProximity(device: BluetoothDevice?, rssi: Int) {
        if (device == null || !isPaired() || device != connectedDevice) return
        lastRssi = rssi
        val abrupt = previousRssi?.let { ProximityRssiTracker.isAbruptChange(it, rssi) } ?: false
        previousRssi = rssi
        val snapshot = proximityTracker.update(rssi)
        proximityState = snapshot.state
        debug("RSSI address=${device.address} raw=$rssi filtered=${"%.1f".format(snapshot.filteredRssi)} state=${snapshot.state} abrupt=$abrupt")
    }

    private val gattServerCallback = object : BluetoothGattServerCallback() {
        override fun onConnectionStateChange(device: BluetoothDevice?, status: Int, newState: Int) {
            if (device == null) return
            when (newState) {
                BluetoothGatt.STATE_CONNECTED -> {
                    connectedDevice = device; pairingDeviceAddress = device.address
                    knownDeviceConnected = isPaired()
                    debug("PC connected address=${device.address} paired=$knownDeviceConnected pairingMode=${pairingMode.get()}")
                    if (!knownDeviceConnected && pairingMode.get()) { _pairingRequested.set(true); showPairingActivity() }
                    else if (knownDeviceConnected) { _pairingRequested.set(false); currentChallenge = null; proximityTracker.reset(); proximityState = ProximityRssiTracker.State.UNKNOWN; previousRssi = null; debug("Known device reconnected; pairing UI suppressed") }
                    else { _pairingRequested.set(false); debug("Unknown device ignored outside new pairing mode") }
                }
                BluetoothGatt.STATE_DISCONNECTED -> {
                    if (device == connectedDevice) { connectedDevice = null; knownDeviceConnected = false; proximityTracker.reset(); proximityState = ProximityRssiTracker.State.UNKNOWN; previousRssi = null; debug("Known device disconnected; proximity reset, pairing retained") }
                    if (pairingDeviceAddress == device.address) pairingDeviceAddress = null
                    _pairingRequested.set(false)
                    // Legacy AdvertiseCallback advertising stops when a central
                    // connects and usually does NOT resume after it disconnects
                    // (Samsung/Wear OS included). Without this restart the PC can
                    // never rediscover the watch, so reconnect silently dies here.
                    if (gattServer != null && connectedDevice == null && advertiseCallback != null) {
                        stopAdvertising()
                        startAdvertising()
                        debug("Advertising restarted after peer disconnect")
                    }
                }
            }
        }
        override fun onDescriptorWriteRequest(device: BluetoothDevice?, requestId: Int, descriptor: BluetoothGattDescriptor?, preparedWrite: Boolean, responseNeeded: Boolean, offset: Int, value: ByteArray?) {
            val desc = descriptor ?: run { if (responseNeeded) gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_FAILURE, offset, null); return }
            if (desc.uuid != CCCD_UUID) { if (responseNeeded) gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_FAILURE, offset, null); return }
            desc.value = value
            if (responseNeeded) gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_SUCCESS, offset, null)
        }
        override fun onCharacteristicWriteRequest(device: BluetoothDevice?, requestId: Int, characteristic: BluetoothGattCharacteristic?, preparedWrite: Boolean, responseNeeded: Boolean, offset: Int, value: ByteArray?) {
            when (characteristic?.uuid) {
                CHALLENGE_CHAR_UUID -> { activeLinkReply = null; currentChallenge = value; pairingDeviceAddress = device?.address ?: pairingDeviceAddress; connectedDevice = device ?: connectedDevice; responseCharacteristic?.value = ByteArray(0); when { !isPaired() && pairingMode.get() -> { _pairingRequested.set(true); showPairingActivity() } isPaired() -> { val answered = respondToPairedChallenge(device, value); debug("Challenge from paired PC: ${if (answered) "signed or confirmation UI shown" else "not answered (not paired / UI failed)"}") } else -> debug("Challenge ignored outside new pairing mode") } }
                CONFIG_CHAR_UUID -> debug("Config write bytes=${value?.size ?: 0}")
                UNLOCK_REQUEST_UUID -> handleUnlockRequest(value)
                PAIRING_KEY_CHAR_UUID -> value?.let { setPairingKey(it) }
                PC_NAME_CHAR_UUID -> value?.let { requestingPcName = String(it, Charsets.UTF_8).trim('\u0000') }
                TRAINING_CONTROL_UUID -> handleTrainingCommand(value)
                else -> { if (responseNeeded) gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_FAILURE, offset, null); return }
            }
            if (responseNeeded) gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_SUCCESS, offset, null)
        }
        override fun onCharacteristicReadRequest(device: BluetoothDevice?, requestId: Int, offset: Int, characteristic: BluetoothGattCharacteristic?) {
            when (characteristic?.uuid) {
                PUBLIC_KEY_CHAR_UUID -> try { val key = keyStoreManager.getPublicKey(); if (offset >= key.size) gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_INVALID_OFFSET, offset, null) else gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_SUCCESS, offset, key.copyOfRange(offset, minOf(offset + 512, key.size))) } catch (e: Exception) { gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_FAILURE, offset, null) }
                CONFIG_CHAR_UUID -> { val data = byteArrayOf(1, (currentPin shr 8).toByte(), currentPin.toByte(), if (isPaired()) 1 else 0); if (offset >= data.size) gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_INVALID_OFFSET, offset, null) else gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_SUCCESS, offset, data.copyOfRange(offset, data.size)) }
                // Readable so the PC can poll for the answer when notify delivery is flaky.
                RESPONSE_CHAR_UUID -> { val v = responseCharacteristic?.value ?: ByteArray(0); if (offset >= v.size) gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_INVALID_OFFSET, offset, null) else gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_SUCCESS, offset, v.copyOfRange(offset, v.size)) }
                else -> gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_FAILURE, offset, null)
            }
        }
    }

    /**
     * Silent reconnect auth: the paired PC writes a challenge and expects
     * signature || user_present back over RESPONSE_CHAR. Sign ONLY for the
     * persisted peer and ONLY when wrist motion was seen recently -- this is
     * both the identity check (paired address) and the anti-relay gate.
     * Without recent motion, fall back to an explicit on-watch confirmation
     * instead of staying silent (silence left the PC on a 10 s timeout).
     */
    private fun respondToPairedChallenge(device: BluetoothDevice?, rawChallenge: ByteArray?): Boolean {
        if (rawChallenge == null) return false
        if (!isPaired()) return false
        // Optional flags byte after the 24-byte challenge (see UNLOCK_CHALLENGE_LEN).
        val forceTap = rawChallenge.size > UNLOCK_CHALLENGE_LEN &&
            (rawChallenge[UNLOCK_CHALLENGE_LEN].toInt() and FLAG_REQUIRE_TAP) != 0
        val challenge = if (rawChallenge.size > UNLOCK_CHALLENGE_LEN) rawChallenge.copyOf(UNLOCK_CHALLENGE_LEN) else rawChallenge
        // Tap-less signing needs the watch ON the wrist (when the sensor exists) AND recent
        // motion; the PC asking for "confirm" mode always forces the on-watch tap.
        val worn = onBodyDetector.isOnBody() != false
        if (!forceTap && worn && motionDetector.hasRecentMotion()) {
            val answered = answerChallenge(challenge)
            if (answered) debug("Paired challenge signed for ${device?.address ?: "link"} (on wrist, recent motion)")
            return answered
        }
        debug("Paired challenge needs a tap (forceTap=$forceTap onBody=${onBodyDetector.isOnBody()})")
        return requestExplicitChallengeConfirmation(challenge)
    }

    private fun answerChallenge(challenge: ByteArray): Boolean {
        return try {
            val signature = keyStoreManager.signChallenge(challenge)
            val viaLink = activeLinkReply
            if (viaLink != null) {
                activeLinkReply = null
                viaLink.sign(signature + byteArrayOf(1))
            } else {
                responseCharacteristic?.value = signature + byteArrayOf(1)
                val target = connectedDevice
                gattServer?.notifyCharacteristicChanged(target, responseCharacteristic, false)
            }
            _userPresent.set(true)
            true
        } catch (e: Exception) {
            Log.e(TAG, "Failed to sign paired challenge", e)
            false
        }
    }

    /** Explicit refusal: a short answer the PC reads as a failed unlock
     *  immediately instead of waiting out its response timeout. */
    private fun refuseChallenge() {
        try {
            val viaLink = activeLinkReply
            if (viaLink != null) { activeLinkReply = null; viaLink.reject("refused"); debug("Challenge refused (link)"); return }
            responseCharacteristic?.value = byteArrayOf(0)
            connectedDevice?.let { gattServer?.notifyCharacteristicChanged(it, responseCharacteristic, false) }
            debug("Challenge refused by user")
        } catch (e: Exception) { Log.e(TAG, "Failed to notify challenge refusal", e) }
    }

    private fun requestExplicitChallengeConfirmation(challenge: ByteArray): Boolean {
        pendingChallenge = challenge
        _userPresentCountdown.set(10)
        val notifier = getSystemService(NotificationManager::class.java)
        val bodyIntent = Intent(this, UnlockActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK
            putExtra("user", pairedDeviceName ?: getString(R.string.default_pc_name))
            putExtra(EXTRA_CHALLENGE_CONFIRM, true)
        }
        val approveIntent = Intent(UnlockActivity.ACTION_UNLOCK).apply { setPackage(packageName); putExtra(UnlockActivity.EXTRA_APPROVED, true) }
        val refuseIntent = Intent(UnlockActivity.ACTION_UNLOCK).apply { setPackage(packageName); putExtra(UnlockActivity.EXTRA_APPROVED, false) }
        val notification = NotificationCompat.Builder(this, CHALLENGE_CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_launcher)
            .setContentTitle(getString(R.string.confirm_unlock_notification_title))
            .setContentText(pairedDeviceName ?: getString(R.string.default_pc_name))
            .setContentIntent(PendingIntent.getActivity(this, 0, bodyIntent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE))
            .addAction(0, getString(R.string.btn_confirm), PendingIntent.getBroadcast(this, 1, approveIntent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE))
            .addAction(0, getString(R.string.btn_cancel), PendingIntent.getBroadcast(this, 2, refuseIntent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setLocalOnly(true)
            .setAutoCancel(true)
            .setTimeoutAfter(CHALLENGE_CONFIRM_TIMEOUT_MS)
            .build()
        if (!challengeTimeoutScheduled) {
            challengeTimeoutScheduled = true
            mainHandler.postDelayed(challengeTimeoutRunnable, CHALLENGE_CONFIRM_TIMEOUT_MS)
        }
        notifier.notify(CHALLENGE_NOTIFICATION_ID, notification)
        debug("Challenge confirmation notification shown")
        return true
    }

    /** Timeout fallback: without an explicit user decision the PC must not be
     *  left waiting out its own 10 s timeout -- answer with an explicit
     *  refusal so it fails fast instead of hanging silently. */
    private fun onChallengeConfirmationTimeout() {
        challengeTimeoutScheduled = false
        if (pendingChallenge == null) return
        debug("Challenge confirmation timed out -- explicit refusal sent")
        pendingChallenge = null
        try { getSystemService(NotificationManager::class.java).cancel(CHALLENGE_NOTIFICATION_ID) } catch (_: Exception) {}
        refuseChallenge()
    }

    fun confirmPairing(): Boolean {
        return try {
            val challenge = currentChallenge ?: return false
            val pc = connectedDevice ?: pairingDeviceAddress?.let { bluetoothAdapter?.getRemoteDevice(it) } ?: return false
            val signature = keyStoreManager.signChallenge(challenge)
            responseCharacteristic?.value = signature + byteArrayOf(1)
            setPairedDevice(pc.address, requestingPcName ?: getString(R.string.default_pc_name))
            setPairingKey(UnlockProtocol.generatePasswordKey())
            _userPresent.set(true); _pairingRequested.set(false)
            proximityTracker.reset(); proximityState = ProximityRssiTracker.State.UNKNOWN; previousRssi = null
            gattServer?.notifyCharacteristicChanged(pc, responseCharacteristic, false)
            debug("Pairing confirmed for ${pc.address}; pairing persisted")
            true
        } catch (e: Exception) { Log.e(TAG, "Pairing confirmation failed", e); false }
    }

    fun requestUserPresence(): Boolean { if (_userPresent.get()) return true; _userPresentCountdown.set(10); return false }
    fun setUserPresent(present: Boolean) { _userPresent.set(present) }

    /** Starts the background poll loop; a no-op per tick until LAN mode is
     *  configured and registered (checked fresh every tick, so turning LAN
     *  mode on/off in Settings takes effect without restarting the service). */
    private fun startLanUnlockPolling() {
        lanPollJob = lanScope.launch {
            while (isActive) {
                try {
                    pollLanUnlockOnce()
                } catch (e: Exception) {
                    Log.w(TAG, "LAN unlock poll iteration failed", e)
                }
                delay(2000)
            }
        }
    }

    private fun pollLanUnlockOnce() {
        val url = settings.lanServerUrl
        val wristkeyId = settings.lanWristkeyId
        if (url.isBlank() || wristkeyId.isNullOrBlank()) { lastHandledLanNonce = null; return }
        val token = settings.lanToken.takeIf { it.isNotBlank() }
        val nonceB64 = LanClient.pollPendingUnlock(url, token, wristkeyId)
        if (nonceB64 == null) { lastHandledLanNonce = null; return }
        // Same nonce as last tick: either already answered (in flight) or
        // already showing its confirmation notification -- don't re-trigger.
        if (nonceB64 == lastHandledLanNonce) return
        lastHandledLanNonce = nonceB64
        if (motionDetector.hasRecentMotion()) {
            debug("LAN unlock: signing with recent wrist motion")
            submitLanAnswer(PendingLanUnlock(url, token, wristkeyId, nonceB64), approved = true)
            _userPresent.set(true)
        } else {
            requestExplicitLanConfirmation(url, token, wristkeyId, nonceB64)
        }
    }

    /** Mirrors requestExplicitChallengeConfirmation for the LAN path: no
     *  recent wrist motion, so ask on-watch instead of silently signing. */
    private fun requestExplicitLanConfirmation(url: String, token: String?, wristkeyId: String, nonceB64: String) {
        pendingLanUnlock = PendingLanUnlock(url, token, wristkeyId, nonceB64)
        _userPresentCountdown.set(10)
        val notifier = getSystemService(NotificationManager::class.java)
        val pcName = settings.lanPcName.ifBlank { getString(R.string.default_pc_name) }
        val bodyIntent = Intent(this, UnlockActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK
            putExtra("user", pcName)
            putExtra(EXTRA_CHALLENGE_CONFIRM, true)
        }
        val approveIntent = Intent(UnlockActivity.ACTION_UNLOCK).apply { setPackage(packageName); putExtra(UnlockActivity.EXTRA_APPROVED, true) }
        val refuseIntent = Intent(UnlockActivity.ACTION_UNLOCK).apply { setPackage(packageName); putExtra(UnlockActivity.EXTRA_APPROVED, false) }
        val notification = NotificationCompat.Builder(this, CHALLENGE_CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_launcher)
            .setContentTitle(getString(R.string.confirm_unlock_notification_title))
            .setContentText(pcName)
            .setContentIntent(PendingIntent.getActivity(this, 0, bodyIntent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE))
            .addAction(0, getString(R.string.btn_confirm), PendingIntent.getBroadcast(this, 1, approveIntent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE))
            .addAction(0, getString(R.string.btn_cancel), PendingIntent.getBroadcast(this, 2, refuseIntent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setLocalOnly(true)
            .setAutoCancel(true)
            .setTimeoutAfter(CHALLENGE_CONFIRM_TIMEOUT_MS)
            .build()
        if (!lanChallengeTimeoutScheduled) {
            lanChallengeTimeoutScheduled = true
            mainHandler.postDelayed(lanChallengeTimeoutRunnable, CHALLENGE_CONFIRM_TIMEOUT_MS)
        }
        notifier.notify(CHALLENGE_NOTIFICATION_ID, notification)
        debug("LAN unlock: no recent wrist motion -- confirmation notification shown")
    }

    /** Same fail-fast reasoning as onChallengeConfirmationTimeout: an
     *  explicit refusal lets the waiting PC's poll fail immediately instead
     *  of running out its own timeout. */
    private fun onLanChallengeConfirmationTimeout() {
        lanChallengeTimeoutScheduled = false
        val pending = pendingLanUnlock ?: return
        pendingLanUnlock = null
        debug("LAN unlock confirmation timed out -- explicit refusal sent")
        try { getSystemService(NotificationManager::class.java).cancel(CHALLENGE_NOTIFICATION_ID) } catch (_: Exception) {}
        submitLanAnswer(pending, approved = false)
    }

    private fun submitLanAnswer(pending: PendingLanUnlock, approved: Boolean) {
        lanScope.launch {
            try {
                LanClient.submitUnlockResponse(
                    baseUrl = pending.url, token = pending.token, wristkeyId = pending.wristkeyId,
                    nonceB64 = pending.nonceB64, userPresent = approved,
                    sign = keyStoreManager::signChallenge
                )
                debug("LAN unlock response submitted (user_present=$approved)")
            } catch (e: Exception) {
                Log.w(TAG, "Failed to submit LAN unlock response", e)
            }
        }
    }

    private fun handleTrainingCommand(data: ByteArray?) {
        if (data == null) return
        try {
            val json = JSONObject(String(data))
            val action = json.optString("action", "")
            when (action) {
                "start_training" -> {
                    debug("PC requested training start")
                    sendTrainingState("starting")
                    startActivity(Intent(this, TrainingActivity::class.java).apply {
                        flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
                        putExtra("from_pc", true)
                    })
                }
                "cancel_training" -> {
                    debug("PC requested training cancel")
                    sendTrainingState("cancelled")
                }
                "get_status" -> {
                    sendTrainingState(trainingState)
                }
            }
        } catch (e: Exception) { Log.e(TAG, "Training command parse failed", e) }
    }

    private fun handleUnlockRequest(data: ByteArray?) {
        if (data == null) return
        val pairingKey = getPairingKey() ?: run { sendUnlockResponse(null, "NO_PAIRING_KEY"); return }
        try { val request = JSONObject(String(UnlockProtocol.decrypt(data, pairingKey))); val user = request.optString("user", getString(R.string.default_user)); startActivity(Intent(this, UnlockActivity::class.java).apply { putExtra("user", user); flags = Intent.FLAG_ACTIVITY_NEW_TASK }) }
        catch (e: Exception) { Log.e(TAG, "Unlock request failed", e); sendUnlockResponse(null, "DECRYPT_ERROR") }
    }
    private fun sendUnlockResponse(passwordKey: ByteArray?, error: String? = null) {
        val key = getPairingKey() ?: return
        val response = JSONObject().apply { put("token", "wristkey_unlock"); if (passwordKey != null) put("password_key", android.util.Base64.encodeToString(passwordKey, android.util.Base64.NO_WRAP)) else put("error", error ?: "UNKNOWN") }
        try { unlockResponseCharacteristic?.value = UnlockProtocol.encrypt(response.toString().toByteArray(), key); connectedDevice?.let { gattServer?.notifyCharacteristicChanged(it, unlockResponseCharacteristic, false) } } catch (e: Exception) { Log.e(TAG, "Unlock response failed", e) }
    }
    private fun getPairingKey() = prefs.getString(PREFS_PAIRING_KEY, null)?.let { android.util.Base64.decode(it, android.util.Base64.DEFAULT) }
    private fun setPairingKey(key: ByteArray) { prefs.edit().putString(PREFS_PAIRING_KEY, android.util.Base64.encodeToString(key, android.util.Base64.DEFAULT)).apply() }

    private fun registerUnlockReceiver() {
        val filter = IntentFilter("com.wristkey.UNLOCK_ACTION")
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) registerReceiver(unlockReceiver, filter, Context.RECEIVER_NOT_EXPORTED) else registerReceiver(unlockReceiver, filter)
    }
    private val unlockReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            val approved = intent?.getBooleanExtra("approved", false) == true
            val challenge = pendingChallenge
            val lan = pendingLanUnlock
            if (challenge != null) {
                // Decision for the BLE challenge-confirmation flow.
                pendingChallenge = null
                if (challengeTimeoutScheduled) { challengeTimeoutScheduled = false; mainHandler.removeCallbacks(challengeTimeoutRunnable) }
                try { getSystemService(NotificationManager::class.java).cancel(CHALLENGE_NOTIFICATION_ID) } catch (_: Exception) {}
                if (approved) answerChallenge(challenge) else refuseChallenge()
            } else if (lan != null) {
                // Decision for the LAN/MSA live-unlock confirmation flow.
                pendingLanUnlock = null
                if (lanChallengeTimeoutScheduled) { lanChallengeTimeoutScheduled = false; mainHandler.removeCallbacks(lanChallengeTimeoutRunnable) }
                try { getSystemService(NotificationManager::class.java).cancel(CHALLENGE_NOTIFICATION_ID) } catch (_: Exception) {}
                submitLanAnswer(lan, approved)
                if (approved) _userPresent.set(true)
            } else if (approved) {
                sendUnlockResponse(getPairingKey(), null)
            } else {
                sendUnlockResponse(null, "CANCEL")
            }
        }
    }
    private fun registerBluetoothStateReceiver() {
        val filter = IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) registerReceiver(bluetoothStateReceiver, filter, Context.RECEIVER_NOT_EXPORTED) else registerReceiver(bluetoothStateReceiver, filter)
    }
    private val bluetoothStateReceiver = object : BroadcastReceiver() { override fun onReceive(context: Context?, intent: Intent?) { when (intent?.getIntExtra(BluetoothAdapter.EXTRA_STATE, BluetoothAdapter.ERROR)) { BluetoothAdapter.STATE_OFF -> { stopAdvertising(); stopGattServer() }; BluetoothAdapter.STATE_ON -> { startGattServer(); if (isPaired() || pairingMode.get()) startAdvertising() } } } }
    private fun registerForgetReceiver() {
        val filter = IntentFilter(ACTION_FORGET_DEVICE)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) registerReceiver(forgetReceiver, filter, Context.RECEIVER_NOT_EXPORTED) else registerReceiver(forgetReceiver, filter)
    }
    private val forgetReceiver = object : BroadcastReceiver() { override fun onReceive(context: Context?, intent: Intent?) { if (intent?.action == ACTION_FORGET_DEVICE) { debug("Forget requested from settings UI"); forgetDevice() } } }
    override fun onDestroy() { wifiLink?.close(); rfcommLink?.close(); mainHandler.removeCallbacks(challengeTimeoutRunnable); mainHandler.removeCallbacks(lanChallengeTimeoutRunnable); lanPollJob?.cancel(); lanScope.cancel(); try { getSystemService(NotificationManager::class.java).cancel(CHALLENGE_NOTIFICATION_ID) } catch (_: Exception) {}; stopAdvertising(); stopGattServer(); motionDetector.stop(); onBodyDetector.stop(); try { unregisterReceiver(bluetoothStateReceiver) } catch (_: Exception) {}; try { unregisterReceiver(unlockReceiver) } catch (_: Exception) {}; try { unregisterReceiver(forgetReceiver) } catch (_: Exception) {}; wakeLock?.let { if (it.isHeld) it.release() }; super.onDestroy() }
}