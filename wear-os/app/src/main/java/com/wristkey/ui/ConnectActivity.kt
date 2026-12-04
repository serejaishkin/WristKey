package com.wristkey.ui

import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.wear.compose.material.Chip
import androidx.wear.compose.material.ChipDefaults
import androidx.wear.compose.material.MaterialTheme
import androidx.wear.compose.material.ScalingLazyColumn
import androidx.wear.compose.material.Text
import com.wristkey.R
import com.wristkey.ble.WristKeyBleService
import kotlinx.coroutines.delay

/**
 * One place to connect the watch to a PC. Wi-Fi and Bluetooth are independent, both can be on;
 * the PC tries Wi-Fi first, then Bluetooth, then BLE. Pairing code / crypto logic lives in the
 * two sub-screens (unchanged).
 */
class ConnectActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val prefs = getSharedPreferences(WristKeyBleService.PREFS_NAME, Context.MODE_PRIVATE)
        setContent {
            MaterialTheme {
                var wifi by remember { mutableStateOf(false) }
                var bt by remember { mutableStateOf(false) }
                LaunchedEffect(Unit) {
                    while (true) {
                        wifi = !prefs.getString("link_wifi_host", null).isNullOrBlank() && !prefs.getString("link_pc_fp", null).isNullOrBlank()
                        bt = !prefs.getString("link_rfcomm_addr", null).isNullOrBlank()
                        delay(700)
                    }
                }
                ScalingLazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(top = 28.dp, bottom = 28.dp, start = 8.dp, end = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    item { Text(getString(R.string.connect_title), style = MaterialTheme.typography.title3, textAlign = TextAlign.Center) }
                    item {
                        Chip(
                            label = { Text("Wi‑Fi") },
                            secondaryLabel = { Text(getString(if (wifi) R.string.connect_on else R.string.connect_off)) },
                            onClick = { startActivity(Intent(this@ConnectActivity, WifiPairActivity::class.java)) },
                            colors = if (wifi) ChipDefaults.primaryChipColors() else ChipDefaults.secondaryChipColors(),
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                    item {
                        Chip(
                            label = { Text("Bluetooth") },
                            secondaryLabel = { Text(getString(if (bt) R.string.connect_on else R.string.connect_off)) },
                            onClick = { startActivity(Intent(this@ConnectActivity, BluetoothLinkActivity::class.java)) },
                            colors = if (bt) ChipDefaults.primaryChipColors() else ChipDefaults.secondaryChipColors(),
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                    item {
                        Chip(
                            label = { Text(getString(R.string.dist_title)) },
                            onClick = { startActivity(Intent(this@ConnectActivity, DistanceActivity::class.java)) },
                            colors = ChipDefaults.secondaryChipColors(),
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                    item { Text(getString(R.string.connect_order), style = MaterialTheme.typography.caption3, textAlign = TextAlign.Center) }
                }
            }
        }
    }
}
