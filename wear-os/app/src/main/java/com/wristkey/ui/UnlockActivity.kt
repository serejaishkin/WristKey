package com.wristkey.ui

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.wear.compose.material.*
import com.wristkey.R
import com.wristkey.security.TouchPointStore

/**
 * Standalone watch-side approval surface inspired by Portal's incoming-request UX.
 *
 * The UI deliberately talks only to WristKey's local service. It does not use
 * Wear Data Layer or a phone relay; the service decides whether the response
 * belongs to a pending BLE/Wi-Fi/Bluetooth challenge.
 */
class UnlockActivity : ComponentActivity() {

    private var decided = false
    private var incomingChallenge = false
    private var challengeId: String? = null
    private val trainedVersion = mutableIntStateOf(0)

    private val trainingLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        if (result.resultCode == Activity.RESULT_OK) trainedVersion.intValue++
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(
            WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON or
                WindowManager.LayoutParams.FLAG_TURN_SCREEN_ON
        )
        setShowWhenLocked(true)
        setTurnScreenOn(true)

        val pcName = intent.getStringExtra(EXTRA_USER)
            ?: getString(R.string.default_user)
        incomingChallenge = intent.getBooleanExtra(
            com.wristkey.ble.WristKeyBleService.EXTRA_CHALLENGE_CONFIRM,
            false
        )
        challengeId = intent.getStringExtra(
            com.wristkey.ble.WristKeyBleService.EXTRA_CHALLENGE_ID
        )

        setContent {
            MaterialTheme {
                IncomingRequestScreen(
                    pcName = pcName,
                    isIncomingRequest = incomingChallenge,
                    trainedVersion = trainedVersion.intValue,
                    onTrainRequested = {
                        trainingLauncher.launch(Intent(this, TrainingActivity::class.java))
                    },
                    onApprove = { decide(true) },
                    onDeny = { decide(false) }
                )
            }
        }
    }

    private fun decide(approved: Boolean) {
        if (decided) return
        decided = true
        sendUnlockBroadcast(approved)
        setResult(if (approved) Activity.RESULT_OK else Activity.RESULT_CANCELED)
        finish()
    }

    override fun onDestroy() {
        // Closing/dismissing an unresolved request is a denial, never approval.
        if (!decided) {
            decided = true
            sendUnlockBroadcast(approved = false)
        }
        super.onDestroy()
    }

    private fun sendUnlockBroadcast(approved: Boolean) {
        sendBroadcast(Intent(ACTION_UNLOCK).apply {
            setPackage(packageName)
            putExtra(EXTRA_APPROVED, approved)
            putExtra(com.wristkey.ble.WristKeyBleService.EXTRA_CHALLENGE_CONFIRM, incomingChallenge)
            putExtra(com.wristkey.ble.WristKeyBleService.EXTRA_CHALLENGE_ID, challengeId)
        })
    }

    companion object {
        const val ACTION_UNLOCK = "com.wristkey.UNLOCK_ACTION"
        const val EXTRA_APPROVED = "approved"
        const val EXTRA_USER = "user"
    }
}

@Composable
private fun IncomingRequestScreen(
    pcName: String,
    isIncomingRequest: Boolean,
    trainedVersion: Int,
    onTrainRequested: () -> Unit,
    onApprove: () -> Unit,
    onDeny: () -> Unit
) {
    val context = androidx.compose.ui.platform.LocalContext.current
    val touchPointTrained = remember(trainedVersion) {
        TouchPointStore(context).isTrained()
    }

    Scaffold(
        timeText = { TimeText() },
        vignette = { Vignette(vignettePosition = VignettePosition.TopAndBottom) }
    ) {
        ScalingLazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(
                horizontal = 12.dp,
                vertical = 22.dp
            ),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            item {
                Text(
                    text = if (isIncomingRequest) {
                        context.getString(R.string.incoming_request_title)
                    } else {
                        context.getString(R.string.manual_unlock_title)
                    },
                    style = MaterialTheme.typography.title2,
                    textAlign = TextAlign.Center
                )
            }
            item {
                Text(
                    text = pcName,
                    style = MaterialTheme.typography.title3,
                    textAlign = TextAlign.Center
                )
            }
            item {
                Text(
                    text = context.getString(R.string.incoming_request_description),
                    style = MaterialTheme.typography.caption1,
                    textAlign = TextAlign.Center
                )
            }
            item {
                Chip(
                    modifier = Modifier.fillMaxWidth(),
                    onClick = onApprove,
                    label = {
                        Text(
                            context.getString(R.string.btn_approve_unlock),
                            textAlign = TextAlign.Center
                        )
                    },
                    colors = ChipDefaults.primaryChipColors()
                )
            }
            item {
                Chip(
                    modifier = Modifier.fillMaxWidth(),
                    onClick = onDeny,
                    label = {
                        Text(
                            context.getString(R.string.btn_cancel_unlock),
                            textAlign = TextAlign.Center
                        )
                    },
                    colors = ChipDefaults.secondaryChipColors()
                )
            }
            item {
                Chip(
                    modifier = Modifier.fillMaxWidth(),
                    onClick = onTrainRequested,
                    label = {
                        Text(
                            if (touchPointTrained) {
                                context.getString(R.string.btn_retrain_point_unlock)
                            } else {
                                context.getString(R.string.btn_train_point_unlock)
                            },
                            textAlign = TextAlign.Center
                        )
                    },
                    colors = ChipDefaults.secondaryChipColors()
                )
            }
            item {
                Text(
                    text = context.getString(
                        if (touchPointTrained) R.string.unlock_zone_ready
                        else R.string.unlock_zone_optional
                    ),
                    style = MaterialTheme.typography.caption2,
                    textAlign = TextAlign.Center
                )
            }
        }
    }
}
