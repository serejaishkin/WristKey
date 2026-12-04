package com.wristkey

import android.Manifest
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.app.AlertDialog
import android.widget.EditText
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.wear.compose.material.*
import com.wristkey.ble.WristKeyBleService
import kotlinx.coroutines.delay

class MainActivity : ComponentActivity() {
    private var bleService: WristKeyBleService? = null
    private var serviceBound = false

    private val serviceConnection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
            val binder = service as WristKeyBleService.LocalBinder
            bleService = binder.getService()
            serviceBound = true
        }

        override fun onServiceDisconnected(name: ComponentName?) {
            bleService = null
            serviceBound = false
        }
    }

    private val permissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions()
    ) { permissions ->
        if (!permissions.entries.all { it.value }) {
            Toast.makeText(this, R.string.bluetooth_permissions_required, Toast.LENGTH_LONG).show()
        } else {
            bindAndStartService()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        if (!hasRequiredPermissions()) requestPermissions() else bindAndStartService()

        setContent {
            MaterialTheme {
                MainScreen()
            }
        }
    }

    override fun onDestroy() {
        if (serviceBound) {
            unbindService(serviceConnection)
            serviceBound = false
        }
        super.onDestroy()
    }

    private fun hasRequiredPermissions(): Boolean {
        val permissions = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            arrayOf(
                Manifest.permission.BLUETOOTH_ADVERTISE,
                Manifest.permission.BLUETOOTH_CONNECT,
                Manifest.permission.BLUETOOTH_SCAN
            )
        } else {
            arrayOf(
                Manifest.permission.BLUETOOTH,
                Manifest.permission.BLUETOOTH_ADMIN,
                Manifest.permission.ACCESS_FINE_LOCATION
            )
        }
        return permissions.all {
            ContextCompat.checkSelfPermission(this, it) == PackageManager.PERMISSION_GRANTED
        }
    }

    private fun requestPermissions() {
        val permissions = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            arrayOf(
                Manifest.permission.BLUETOOTH_ADVERTISE,
                Manifest.permission.BLUETOOTH_CONNECT,
                Manifest.permission.BLUETOOTH_SCAN
            )
        } else {
            arrayOf(
                Manifest.permission.BLUETOOTH,
                Manifest.permission.BLUETOOTH_ADMIN,
                Manifest.permission.ACCESS_FINE_LOCATION
            )
        }
        permissionLauncher.launch(permissions)
    }

    private fun bindAndStartService() {
        val intent = Intent(this, WristKeyBleService::class.java)
        bindService(intent, serviceConnection, Context.BIND_AUTO_CREATE)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            startForegroundService(intent)
        } else {
            startService(intent)
        }
    }

    private fun linkName(l: String) = when (l) { "wifi" -> "Wi‑Fi"; "bluetooth" -> "Bluetooth"; else -> "BLE" }

    @Composable
    private fun MainScreen() {
        var pin by remember { mutableStateOf("----") }
        var statusText by remember { mutableStateOf(getString(R.string.status_launching)) }
        var paired by remember { mutableStateOf(false) }
        var pairedPcName by remember { mutableStateOf<String?>(null) }
        var advertising by remember { mutableStateOf(false) }
        var pairingRequested by remember { mutableStateOf(false) }
        var showNewPcConfirm by remember { mutableStateOf(false) }
        var newSetupMode by remember { mutableStateOf(false) }
        var links by remember { mutableStateOf(emptyList<String>()) }
        var wifiCfg by remember { mutableStateOf(false) }
        var btCfg by remember { mutableStateOf(false) }
        var onBody by remember { mutableStateOf<Boolean?>(null) }

        LaunchedEffect(Unit) {
            while (true) {
                val svc = bleService
                paired = svc?.isPaired() == true
                pairedPcName = if (paired) svc?.getPairedDeviceName() else null
                pairingRequested = svc?.pairingRequested?.get() == true
                advertising = svc?.isAdvertising() == true
                links = svc?.connectedLinks() ?: emptyList()
                wifiCfg = svc?.wifiConfigured() == true
                btCfg = svc?.bluetoothConfigured() == true
                onBody = svc?.isOnBody()
                pin = if (!paired || newSetupMode) svc?.getAdvertisePin() ?: "----" else "----"

                val pcName = svc?.getRequestingPcName()
                statusText = when {
                    svc == null -> getString(R.string.status_loading_service)
                    pairingRequested -> if (pcName != null) getString(R.string.status_pc_requesting_pairing, pcName) else getString(R.string.status_pc_requesting_pairing_no_name)
                    paired -> getString(R.string.status_last_pc, svc.getPairedDeviceName() ?: getString(R.string.label_pc))
                    else -> getString(R.string.status_no_pc)
                }
                delay(500)
            }
        }

        Box(modifier = Modifier.fillMaxSize()) {
            val listState = rememberScalingLazyListState()

            Scaffold(
                timeText = { TimeText() },
                vignette = { Vignette(vignettePosition = VignettePosition.TopAndBottom) },
                positionIndicator = { PositionIndicator(scalingLazyListState = listState) }
            ) {
                ScalingLazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    state = listState,
                    contentPadding = PaddingValues(top = 10.dp, bottom = 28.dp, start = 6.dp, end = 6.dp),
                    verticalArrangement = Arrangement.spacedBy(5.dp),
                    horizontalAlignment = Alignment.CenterHorizontally
                ) {
                    item {
                        val ok = links.isNotEmpty()
                        val configured = paired || wifiCfg || btCfg
                        val color = when { ok -> Color(0xFF4CAF50); configured -> Color(0xFFFFB300); else -> Color(0xFF9E9E9E) }
                        Column(horizontalAlignment = Alignment.CenterHorizontally, modifier = Modifier.padding(vertical = 4.dp)) {
                            Text(if (ok) "●" else "○", color = color, style = MaterialTheme.typography.display2)
                            Text(
                                when { ok -> getString(R.string.hero_connected); configured -> getString(R.string.hero_no_link); else -> getString(R.string.hero_not_set) },
                                color = color, style = MaterialTheme.typography.title3, textAlign = TextAlign.Center
                            )
                            if (ok) Text(links.joinToString(" · ") { linkName(it) }, style = MaterialTheme.typography.caption1, textAlign = TextAlign.Center)
                            if (configured) Text(
                                (pairedPcName ?: getString(R.string.label_pc)) + when (onBody) { false -> " · " + getString(R.string.hero_off_wrist); else -> "" },
                                style = MaterialTheme.typography.caption3, textAlign = TextAlign.Center
                            )
                        }
                    }
                    if (statusText.isNotEmpty() && (pairingRequested || !paired)) item {
                        Text(statusText, style = MaterialTheme.typography.caption2, textAlign = TextAlign.Center, modifier = Modifier.padding(horizontal = 12.dp))
                    }
                    if (!paired || newSetupMode) {
                        item { Text(getString(R.string.label_setup_code), style = MaterialTheme.typography.caption3) }
                        item { Text(pin, style = MaterialTheme.typography.display1, color = MaterialTheme.colors.primary) }
                    }
                    if (pairingRequested) {
                        item {
                            Button(
                                onClick = {
                                    // The watch only DISPLAYS the setup code; confirmPairing() takes no PIN.
                                    val ok = bleService?.confirmPairing() == true
                                    if (ok) {
                                        newSetupMode = false
                                        Toast.makeText(this@MainActivity, R.string.toast_paired, Toast.LENGTH_SHORT).show()
                                    } else {
                                        Toast.makeText(this@MainActivity, R.string.toast_pairing_failed, Toast.LENGTH_SHORT).show()
                                    }
                                },
                                modifier = Modifier.fillMaxWidth(0.82f)
                            ) { Text(getString(R.string.btn_confirm)) }
                        }
                    }
                    if (paired) {
                        item {
                            Button(
                                onClick = { startActivity(Intent(this@MainActivity, com.wristkey.ui.UnlockActivity::class.java)) },
                                modifier = Modifier.fillMaxWidth(0.92f)
                            ) { Text(getString(R.string.btn_unlock)) }
                        }
                        item {
                            Chip(
                                label = { Text(getString(R.string.chip_paired_pc)) },
                                secondaryLabel = { Text(pairedPcName ?: getString(R.string.label_pc)) },
                                onClick = {
                                    startActivity(
                                        Intent(this@MainActivity, SettingsActivity::class.java)
                                            .putExtra(SettingsActivity.EXTRA_START_ROUTE, SettingsActivity.ROUTE_PAIRED_DEVICES)
                                    )
                                },
                                modifier = Modifier.fillMaxWidth(0.92f)
                            )
                        }
                        item {
                            Chip(
                                label = { Text(if (advertising) getString(R.string.chip_reconnect) else getString(R.string.chip_connect)) },
                                onClick = {
                                    bleService?.startAdvertising()
                                    Toast.makeText(this@MainActivity, R.string.toast_waiting_connect, Toast.LENGTH_SHORT).show()
                                },
                                colors = ChipDefaults.secondaryChipColors(),
                                modifier = Modifier.fillMaxWidth(0.82f)
                            )
                        }
                        item {
                            Chip(
                                label = { Text(getString(R.string.chip_training)) },
                                onClick = { startActivity(Intent(this@MainActivity, com.wristkey.ui.TrainingActivity::class.java)) },
                                modifier = Modifier.fillMaxWidth(0.82f)
                            )
                        }
                    }
                    item {
                        Chip(
                            label = { Text(getString(R.string.chip_connect_pc)) },
                            secondaryLabel = { Text(getString(R.string.chip_connect_pc_sub)) },
                            onClick = { startActivity(Intent(this@MainActivity, com.wristkey.ui.ConnectActivity::class.java)) },
                            modifier = Modifier.fillMaxWidth(0.92f)
                        )
                    }
                    item {
                            Chip(
                                label = { Text(getString(R.string.chip_settings)) },
                            onClick = { startActivity(Intent(this@MainActivity, SettingsActivity::class.java)) },
                            modifier = Modifier.fillMaxWidth(0.82f)
                        )
                    }
                    item {
                            Chip(
                                label = { Text(getString(R.string.chip_new_pc)) },
                            onClick = { showNewPcConfirm = true },
                            colors = ChipDefaults.secondaryChipColors(),
                            modifier = Modifier.fillMaxWidth(0.82f)
                        )
                    }
                }
            }

            if (showNewPcConfirm) {
                Box(
                    modifier = Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.92f)),
                    contentAlignment = Alignment.Center
                ) {
                    Column(horizontalAlignment = Alignment.CenterHorizontally, modifier = Modifier.fillMaxWidth().padding(14.dp)) {
                        Text(getString(R.string.dialog_new_pc_title), style = MaterialTheme.typography.title3, textAlign = TextAlign.Center)
                        Spacer(Modifier.height(8.dp))
                        Text(getString(R.string.dialog_new_pc_body), style = MaterialTheme.typography.body2, textAlign = TextAlign.Center)
                        Spacer(Modifier.height(14.dp))
                        Button(
                            onClick = {
                                bleService?.forgetDevice()
                                newSetupMode = true
                                showNewPcConfirm = false
                                Toast.makeText(this@MainActivity, R.string.toast_new_code_created, Toast.LENGTH_SHORT).show()
                            },
                            modifier = Modifier.fillMaxWidth(0.78f)
                        ) { Text(getString(R.string.btn_start)) }
                        Spacer(Modifier.height(7.dp))
                        Button(
                            onClick = { showNewPcConfirm = false },
                            colors = ButtonDefaults.secondaryButtonColors(),
                            modifier = Modifier.fillMaxWidth(0.78f)
                        ) { Text(getString(R.string.btn_cancel)) }
                    }
                }
            }
        }
    }
}
