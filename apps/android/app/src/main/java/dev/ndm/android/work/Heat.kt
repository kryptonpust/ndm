package dev.ndm.android.work

import android.annotation.SuppressLint
import android.content.Context
import android.os.Build
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import dev.ndm.android.Ndm
import dev.ndm.android.NdmApp
import dev.ndm.android.t
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * The phone's heat: which runner [keepFor] chooses now, and waiting while it is too hot, if the
 * person wants that.
 */
// The context is the application's.
@SuppressLint("StaticFieldLeak")
object Heat {
    private const val LOOK_MS = 10_000L
    private const val PREF = "pause-when-hot"

    private lateinit var context: Context
    private lateinit var power: PowerManager
    private val headroom = Headroom(::read, SystemClock::elapsedRealtime)

    private val choiceState = MutableStateFlow(false)

    /** The setting "Pause when the phone is hot". */
    val pauseWhenHot: StateFlow<Boolean> = choiceState

    /** The downloads are stopped because of the heat. */
    val waiting = MutableStateFlow(false)

    private fun read(): Float =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) power.getThermalHeadroom(0) else Float.NaN

    private fun severe() = power.currentThermalStatus >= SEVERE

    private fun prefs() = context.getSharedPreferences("app", Context.MODE_PRIVATE)

    /** Takes effect at once: what waits goes on, or what runs on a hot phone waits. */
    fun setPauseWhenHot(on: Boolean) {
        prefs().edit().putString(PREF, pauseWhenHotStored(on)).apply()
        choiceState.value = on
    }

    fun keep(): Keep {
        val status = power.currentThermalStatus
        val pause = choiceState.value
        // Only read when it decides something.
        val live = if (pause && status >= SEVERE) headroom.get() else Float.NaN
        val keep = keepFor(status, live, Transfers.sdk(context), pause, waiting.value)
        if (status >= SEVERE) {
            Log.i(NdmApp.TAG, "thermal status $status, pause when hot $pause, headroom $live: $keep")
        }
        return keep
    }

    /** Ask before resuming: false while it is too hot, and the downloads then say so. */
    suspend fun allows(ndm: Ndm): Boolean {
        if (keep() != Keep.WAIT) {
            waiting.value = false
            return true
        }
        hold(ndm)
        return false
    }

    /** Too hot: stop what runs or waits to go on, until it has cooled. */
    suspend fun hold(ndm: Ndm) {
        val a = ndm.activity.filterNotNull().first()
        if (a.active == 0u && !a.stoppedWithWork) return
        waiting.value = true
        ndm.ready().stop(t("wait-hot"))
    }

    fun watch(app: Context, ndm: Ndm) {
        context = app.applicationContext
        power = context.getSystemService(PowerManager::class.java)
        choiceState.value = pauseWhenHotOf(prefs().getString(PREF, null))
        val changes = MutableStateFlow(0)
        power.addThermalStatusListener(context.mainExecutor) { changes.update { it + 1 } }
        val active = ndm.activity.map { (it?.active ?: 0u) > 0u }.distinctUntilChanged()
        ndm.scope.launch {
            combine(changes, waiting, Transfers.runner, active, choiceState) { _, held, runner, busy, _ ->
                held || busy || runner != Runner.NONE
            }.collectLatest { matters ->
                // A stuck status never changes, and so says nothing when the phone cools.
                while (matters && (waiting.value || severe())) {
                    withContext(NonCancellable) { look(ndm) }
                    delay(LOOK_MS)
                }
            }
        }
        ndm.scope.launch {
            combine(waiting, ndm.activity) { held, a -> held && a?.stoppedWithWork == true }
                .distinctUntilChanged()
                .collect { Notifications.tooHot(context, it) }
        }
    }

    private suspend fun look(ndm: Ndm) {
        val keep = keep()
        if (keep == Keep.WAIT) {
            hold(ndm)
            return
        }
        if (waiting.value) {
            val core = ndm.ready()
            core.resume()
            // Cool, but without a network: that is what is to be said then.
            if (ndm.offline.value) core.stop(t("wait-offline"))
            waiting.value = false
        }
        if (keep == Keep.SERVICE && Transfers.runner.value == Runner.JOB) Transfers.startService(context)
    }
}
