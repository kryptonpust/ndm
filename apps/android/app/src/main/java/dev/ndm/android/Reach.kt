package dev.ndm.android

import android.content.Context
import android.net.wifi.WifiManager
import android.os.Build
import android.provider.Settings
import dev.ndm.android.work.Availability
import dev.ndm.android.work.Runner
import dev.ndm.android.work.Transfers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch

/**
 * When the person's other devices can reach this phone: while the app is open, a pairing is
 * under way or a transfer runs, and with "Stay available to my devices" whenever it is on Wi-Fi
 * or Ethernet. The rest of the time nothing listens. Battery is the reason, and Android would
 * stop it anyway.
 */
class Reach(private val context: Context, private val ndm: Ndm) {
    /** What the phone is called in the system's settings. */
    private fun name(): String =
        Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)?.takeIf { it.isNotBlank() }
            ?: "${Build.MANUFACTURER} ${Build.MODEL}"

    fun start() {
        val pairing = { ndm.devices.value?.pairing?.over == false }
        ndm.scope.launch {
            combine(ndm.visible, Transfers.runner, ndm.devices, Availability.holding) { open, runner, _, held ->
                open || held || runner != Runner.NONE || pairing()
            }
                .distinctUntilChanged()
                .collectLatest { present ->
                    // Turning the phone, or a moment in another app, is no reason to hang up.
                    if (!present) delay(5000)
                    ndm.ready().setPresent(present, name())
                }
        }
        ndm.scope.launch {
            val lock = context.applicationContext.getSystemService(WifiManager::class.java)
                .createMulticastLock("ndm:devices").apply { setReferenceCounted(false) }
            combine(ndm.showsDevices, ndm.visible, ndm.activity, Transfers.runner, ndm.devices) { screen, open, a, runner, d ->
                // Costs battery: only while someone looks for a device or bytes come from one.
                val copying = a?.meshTransfer == true && (open || runner != Runner.NONE)
                d != null && (screen && open || copying || pairing())
            }
                // To be found while the app is closed, the phone has to hear the question.
                .combine(Availability.holding) { wanted, held -> wanted || held }
                .distinctUntilChanged().collect { if (it) lock.acquire() else if (lock.isHeld) lock.release() }
        }
    }
}
