package com.wristkey.ui

import android.content.Intent
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.LaunchedEffect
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
import androidx.wear.compose.material.ButtonDefaults
import androidx.wear.compose.material.MaterialTheme
import androidx.wear.compose.material.Text
import com.wristkey.R
import com.wristkey.ble.WristKeyBleService
import com.wristkey.net.LinkClient
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Wi-Fi pairing, like Portal's flow: find the PC on the LAN, type the 6-digit code the PC shows
 * (WristKey app on the PC -> "Wi-Fi (LAN) link" -> "Pair a new device"), done. On success the PC's
 * certificate fingerprint is pinned and the link service starts connecting.
 * Written without an Android toolchain: expect compile fixes.
 */
class WifiPairActivity : ComponentActivity() {
    private sealed class Step {
        object Searching : Step()
        data class Pick(val pcs: List<LinkClient.Pc>) : Step()
        data class Code(val pc: LinkClient.Pc, val digits: String = "") : Step()
        data class Working(val pc: LinkClient.Pc) : Step()
        data class Done(val pc: LinkClient.Pc) : Step()
        data class Failed(val pc: LinkClient.Pc?, val why: String) : Step()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        setContent {
            MaterialTheme {
                val scope = rememberCoroutineScope()
                var step by remember { mutableStateOf<Step>(Step.Searching) }

                fun search() {
                    step = Step.Searching
                    scope.launch {
                        val pcs = withContext(Dispatchers.IO) { runCatching { LinkClient.discover() }.getOrDefault(emptyList()) }
                        step = Step.Pick(pcs)
                    }
                }
                LaunchedEffect(Unit) { search() }

                Column(
                    modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(horizontal = 14.dp, vertical = 22.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.Center,
                ) {
                    when (val s = step) {
                        is Step.Searching -> Text(getString(R.string.wifi_searching), textAlign = TextAlign.Center)
                        is Step.Pick -> {
                            Text(getString(if (s.pcs.isEmpty()) R.string.wifi_none_found else R.string.wifi_pick_pc), textAlign = TextAlign.Center)
                            Spacer(Modifier.height(6.dp))
                            for (pc in s.pcs) {
                                Button(onClick = { step = Step.Code(pc) }, modifier = Modifier.fillMaxWidth(0.9f)) {
                                    Text(pc.name.ifBlank { pc.host }, maxLines = 1)
                                }
                            }
                            Button(onClick = { search() }, colors = ButtonDefaults.secondaryButtonColors(), modifier = Modifier.fillMaxWidth(0.9f)) {
                                Text(getString(R.string.wifi_search_again))
                            }
                        }
                        is Step.Code -> {
                            Text(s.pc.name.ifBlank { s.pc.host }, maxLines = 1)
                            Text(
                                (s.digits + "······").take(6).chunked(3).joinToString(" "),
                                style = MaterialTheme.typography.title1, textAlign = TextAlign.Center,
                            )
                            val rows = listOf("123", "456", "789")
                            for (r in rows) {
                                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                                    for (d in r) KeyButton(d.toString()) { if (s.digits.length < 6) step = s.copy(digits = s.digits + d) }
                                }
                            }
                            Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                                KeyButton("⌫") { if (s.digits.isNotEmpty()) step = s.copy(digits = s.digits.dropLast(1)) }
                                KeyButton("0") { if (s.digits.length < 6) step = s.copy(digits = s.digits + "0") }
                                KeyButton("✓", enabled = s.digits.length == 6) {
                                    val pc = s.pc; val code = s.digits
                                    step = Step.Working(pc)
                                    scope.launch {
                                        val result = withContext(Dispatchers.IO) {
                                            runCatching { LinkClient.pair(pc.host, pc.port, "WristKeyECDSA", code, android.os.Build.MODEL ?: "Watch") }
                                        }
                                        result.onSuccess { fp ->
                                            startService(
                                                Intent(this@WifiPairActivity, WristKeyBleService::class.java)
                                                    .setAction("com.wristkey.CONFIGURE_LINKS")
                                                    .putExtra("wifi_host", pc.host).putExtra("wifi_port", pc.port).putExtra("pc_fp", fp)
                                            )
                                            step = Step.Done(pc)
                                        }.onFailure { step = Step.Failed(pc, it.message ?: "error") }
                                    }
                                }
                            }
                        }
                        is Step.Working -> Text(getString(R.string.wifi_pairing), textAlign = TextAlign.Center)
                        is Step.Done -> {
                            Text(getString(R.string.wifi_paired_ok, s.pc.name.ifBlank { s.pc.host }), textAlign = TextAlign.Center)
                            Spacer(Modifier.height(8.dp))
                            Button(onClick = { finish() }) { Text(getString(R.string.btn_confirm)) }
                        }
                        is Step.Failed -> {
                            Text(getString(R.string.wifi_pair_failed, s.why), textAlign = TextAlign.Center)
                            Spacer(Modifier.height(8.dp))
                            Button(onClick = { s.pc?.let { step = Step.Code(it) } ?: search() }) { Text(getString(R.string.wifi_retry)) }
                        }
                    }
                }
            }
        }
    }

    @androidx.compose.runtime.Composable
    private fun KeyButton(label: String, enabled: Boolean = true, onClick: () -> Unit) {
        Button(onClick = onClick, enabled = enabled, colors = ButtonDefaults.secondaryButtonColors(), modifier = Modifier.size(38.dp)) {
            Text(label)
        }
    }
}
