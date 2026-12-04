package com.wristkey.ui

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.net.wifi.WifiManager
import android.os.Bundle
import android.os.IBinder
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.wear.compose.material.Button
import androidx.wear.compose.material.MaterialTheme
import androidx.wear.compose.material.ScalingLazyColumn
import androidx.wear.compose.material.Text
import com.wristkey.R
import com.wristkey.ble.WristKeyBleService
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.net.InetSocketAddress
import java.net.Socket
import kotlin.math.pow

/**
 * On-request distance estimate (nothing runs in the background). Shown only for the Bluetooth and
 * Wi-Fi channels:
 *  - Bluetooth: filtered RSSI of the BLE link to the PC -> rough metres (log-distance model).
 *  - Wi-Fi: the watch's own Wi-Fi signal (dBm) and TCP round-trip to the PC. Wi-Fi signal is the
 *    watch<->router level, so it is a coarse proxy; the number is not a ranging result.
 * Estimates only; never used for the unlock decision.
 */
class DistanceActivity : ComponentActivity() {
    private var svc: WristKeyBleService? = null
    private val conn = object : ServiceConnection {
        override fun onServiceConnected(n: ComponentName?, b: IBinder?) { svc = (b as WristKeyBleService.LocalBinder).getService() }
        override fun onServiceDisconnected(n: ComponentName?) { svc = null }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        bindService(Intent(this, WristKeyBleService::class.java), conn, Context.BIND_AUTO_CREATE)
        val prefs = getSharedPreferences(WristKeyBleService.PREFS_NAME, Context.MODE_PRIVATE)
        setContent {
            MaterialTheme {
                var btText by remember { mutableStateOf("—") }
                var wifiText by remember { mutableStateOf("—") }
                var busy by remember { mutableStateOf(false) }
                val scope = rememberCoroutineScope()

                fun measure() {
                    busy = true
                    scope.launch {
                        // Bluetooth
                        val rssi = svc?.getFilteredRssi()
                        btText = when {
                            !(svc?.bluetoothConfigured() == true || svc?.isPaired() == true) -> getString(R.string.dist_off)
                            rssi == null -> getString(R.string.dist_no_signal)
                            else -> "%.0f dBm ≈ %.1f %s".format(rssi, metres(rssi), getString(R.string.dist_m))
                        }
                        // Wi-Fi
                        val host = prefs.getString("link_wifi_host", null)
                        val port = prefs.getInt("link_wifi_port", 29170)
                        wifiText = if (host.isNullOrBlank()) getString(R.string.dist_off) else withContext(Dispatchers.IO) {
                            val dbm = runCatching {
                                @Suppress("DEPRECATION")
                                (applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager).connectionInfo.rssi
                            }.getOrNull()
                            val ms = runCatching {
                                val t = System.nanoTime()
                                Socket().use { it.connect(InetSocketAddress(host, port), 1500) }
                                (System.nanoTime() - t) / 1_000_000
                            }.getOrNull()
                            buildString {
                                append(if (dbm != null && dbm > -127) "$dbm dBm" else "— dBm")
                                append(" · ")
                                append(if (ms != null) "$ms ms" else getString(R.string.dist_unreachable))
                            }
                        }
                        busy = false
                    }
                }

                ScalingLazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(top = 28.dp, bottom = 28.dp, start = 10.dp, end = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    item { Text(getString(R.string.dist_title), style = MaterialTheme.typography.title3) }
                    item { Text("Bluetooth", style = MaterialTheme.typography.caption2) }
                    item { Text(btText, textAlign = TextAlign.Center) }
                    item { Text("Wi‑Fi", style = MaterialTheme.typography.caption2) }
                    item { Text(wifiText, textAlign = TextAlign.Center) }
                    item {
                        Button(onClick = { if (!busy) measure() }, modifier = Modifier.fillMaxWidth(0.9f)) {
                            Text(getString(if (busy) R.string.dist_measuring else R.string.dist_measure))
                        }
                    }
                }
            }
        }
    }

    /** Log-distance path loss, 1 m reference -59 dBm, n = 2.2 (indoor). Coarse. */
    private fun metres(rssi: Double): Double = 10.0.pow((-59.0 - rssi) / (10.0 * 2.2))

    override fun onDestroy() { runCatching { unbindService(conn) }; super.onDestroy() }
}
