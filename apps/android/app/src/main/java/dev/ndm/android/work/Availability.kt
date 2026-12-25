package dev.ndm.android.work

import android.annotation.SuppressLint
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import dev.ndm.android.Ndm
import dev.ndm.android.NdmApp
import dev.ndm.core.Devices
import dev.ndm.core.WhenIdle
import java.io.File
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.launch

/**
 * The setting "When nothing is downloading": [choice] is the person's, [set] changes it. For
 * "Stay available to my devices" [AvailableService] does the work; "Close NDM" is
 * [CloseWhenDone]'s. Kept in the app's preferences, not in the engine's store: it is read after
 * a reboot before the database is open.
 */
// The service clears itself from here when it is destroyed.
@SuppressLint("StaticFieldLeak")
object Availability {
    private const val PREF = "when-idle"

    private val choiceState = MutableStateFlow(WhenIdle.DECIDE)

    val choice: StateFlow<WhenIdle> = choiceState

    /** The service is up and on Wi-Fi or Ethernet: the others can reach this phone (`Reach.kt`). */
    val holding = MutableStateFlow(false)

    @Volatile
    var service: AvailableService? = null

    private fun prefs(context: Context) = context.getSharedPreferences("app", Context.MODE_PRIVATE)

    /** Whether there are keys for other devices; to be had without the mesh being up. */
    fun hasKeys(context: Context) = File(context.noBackupFilesDir, "data/mesh-identity.json").exists()

    /** Whether there is a device to stay available to. Before the mesh is up, the keys tell. */
    fun linked(context: Context, devices: Devices?): Boolean =
        devices?.linked ?: (devices?.removed != true && devices?.trouble == null && hasKeys(context))

    fun set(context: Context, to: WhenIdle) {
        prefs(context).edit().putString(PREF, to.stored).apply()
        choiceState.value = to
        if (to == WhenIdle.STAY) ensure(context) else service?.close()
    }

    /** There is nobody to stay available to, or the person turned it off: back to the default. */
    fun stopStaying(context: Context) {
        if (choice.value == WhenIdle.STAY) set(context, WhenIdle.DECIDE)
    }

    /** Starts the service if it is wanted. Refused: the next opening of the app tries again. */
    fun ensure(context: Context) {
        if (choice.value != WhenIdle.STAY) return
        if (!hasKeys(context)) {
            stopStaying(context)
            return
        }
        try {
            context.startForegroundService(Intent(context, AvailableService::class.java))
        } catch (e: Exception) {
            Log.w(NdmApp.TAG, "the system refused to keep NDM available", e)
        }
    }

    /** Runs what is to be downloaded under the service, if it is up. */
    fun carry(): Boolean = service?.carry() == true

    fun watch(context: Context, ndm: Ndm) {
        choiceState.value = whenIdleOf(prefs(context).getString(PREF, null))
        ndm.scope.launch {
            // `linked` is null while it cannot be told: only a clear answer counts.
            ndm.devices.filterNotNull().collect {
                if (it.removed || it.linked == false) stopStaying(context)
            }
        }
    }
}

/** After a reboot and after an update of the app. */
class AvailabilityStart : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED || intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) {
            Availability.ensure(context)
        }
    }
}
