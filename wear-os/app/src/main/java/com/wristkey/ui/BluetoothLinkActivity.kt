package com.wristkey.ui

import android.annotation.SuppressLint
import android.bluetooth.BluetoothManager
import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.wear.compose.material.Button
import androidx.wear.compose.material.ButtonDefaults
import androidx.wear.compose.material.MaterialTheme
import androidx.wear.compose.material.Text
import com.wristkey.R
import com.wristkey.ble.WristKeyBleService

/**
 * Bluetooth-classic (RFCOMM) link: choose which already-paired device is your PC. Pair the watch
 * with the PC first (Windows Bluetooth settings / watch Bluetooth settings). The PC must have
 * "Bluetooth link" enabled in the WristKey app. Written without an Android toolchain.
 */
class BluetoothLinkActivity : ComponentActivity() {
    @SuppressLint("MissingPermission")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val adapter = (getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager)?.adapter
        val bonded = runCatching { adapter?.bondedDevices?.toList() ?: emptyList() }.getOrDefault(emptyList())
        val prefs = getSharedPreferences(WristKeyBleService.PREFS_NAME, Context.MODE_PRIVATE)
        setContent {
            MaterialTheme {
                var chosen by remember { mutableStateOf(prefs.getString("link_rfcomm_addr", null)) }
                Column(
                    modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(horizontal = 14.dp, vertical = 22.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.Center,
                ) {
                    Text(getString(if (bonded.isEmpty()) R.string.bt_none else R.string.bt_pick_pc), textAlign = TextAlign.Center)
                    for (d in bonded) {
                        val name = runCatching { d.name }.getOrNull().orEmpty().ifBlank { d.address }
                        Button(
                            onClick = {
                                startService(Intent(this@BluetoothLinkActivity, WristKeyBleService::class.java)
                                    .setAction("com.wristkey.CONFIGURE_LINKS").putExtra("rfcomm_addr", d.address))
                                chosen = d.address
                            },
                            colors = if (chosen == d.address) ButtonDefaults.primaryButtonColors() else ButtonDefaults.secondaryButtonColors(),
                            modifier = Modifier.fillMaxWidth(0.92f),
                        ) { Text(name, maxLines = 1) }
                    }
                    if (chosen != null) {
                        Button(
                            onClick = {
                                startService(Intent(this@BluetoothLinkActivity, WristKeyBleService::class.java)
                                    .setAction("com.wristkey.CONFIGURE_LINKS").putExtra("rfcomm_addr", ""))
                                chosen = null
                            },
                            colors = ButtonDefaults.secondaryButtonColors(),
                            modifier = Modifier.fillMaxWidth(0.92f),
                        ) { Text(getString(R.string.bt_disable)) }
                    }
                }
            }
        }
    }
}
