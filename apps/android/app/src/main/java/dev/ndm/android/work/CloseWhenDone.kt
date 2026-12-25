package dev.ndm.android.work

import android.app.ActivityManager
import android.content.Context
import android.os.SystemClock
import android.util.Log
import dev.ndm.android.Background
import dev.ndm.android.Ndm
import dev.ndm.android.NdmApp
import dev.ndm.core.Core
import dev.ndm.core.Notice
import dev.ndm.core.PhoneState
import dev.ndm.core.WhenIdle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * The choice "Close NDM" ([Availability.choice]). Whether it may is `Core.mayClose`; this asks it while
 * the app is out of sight, and does the closing.
 *
 * The process is not ended: once the engine is stopped, the mesh is down and the task is
 * gone, Android reclaims it when it likes. Ending it here could cut short a worker, a
 * notification button or the tile that arrives in it, and the stopped engine starts again
 * in the same process when one does.
 */
object CloseWhenDone {
    /** When NDM last closed itself, so that the next start does not take it for the person. */
    const val CLOSED_AT = "closed-itself"
    private const val GRACE_MS = 6_000L
    private const val HELD = 20

    /** What ended while the app was on the screen, and so has no notification yet. */
    private val held = ArrayDeque<Notice>()

    fun seen(ndm: Ndm, notice: Notice) {
        if (Availability.choice.value != WhenIdle.CLOSE) return
        synchronized(held) {
            held.addLast(notice)
            if (held.size > HELD) held.removeFirst()
        }
    }

    fun watch(context: Context, ndm: Ndm) {
        ndm.scope.launch {
            combine(ndm.visible, Transfers.runner, ndm.activity, ndm.changed, Availability.choice) { visible, runner, _, _, _ ->
                !visible && runner == Runner.NONE
            }.collectLatest { outOfSight ->
                if (!outOfSight) return@collectLatest
                val core = ndm.ready()
                // Some reasons to stay end without a word (helping another device): ask again.
                while (Availability.choice.value == WhenIdle.CLOSE) {
                    val from = SystemClock.elapsedRealtime()
                    delay(GRACE_MS)
                    // Frozen or asleep meanwhile: the person may be on the way back in.
                    if (SystemClock.elapsedRealtime() - from > 2 * GRACE_MS) continue
                    if (core.mayClose(phone(context, ndm))) {
                        withContext(NonCancellable) { close(context, ndm, core) }
                        break
                    }
                }
            }
        }
    }

    private fun phone(context: Context, ndm: Ndm) = PhoneState(
        visible = ndm.visible.value,
        running = Transfers.runner.value != Runner.NONE,
        otherScreen = Background.somethingOnTop(context),
        whenIdle = Availability.choice.value,
    )

    private suspend fun close(context: Context, ndm: Ndm, core: Core) {
        Log.i(NdmApp.TAG, "everything is done: closing")
        try {
            // First: once the app is gone, the wake-ups are all that brings it back.
            ndm.activity.value?.let { a -> withContext(Dispatchers.IO) { Transfers.planNow(context, a) } }
        } catch (e: Exception) {
            Log.w(NdmApp.TAG, "could not plan the wake-ups: staying", e)
            return
        }
        synchronized(held) {
            held.forEach { Notifications.announce(context, it) }
            held.clear()
        }
        core.closeDown()
        val closed = withContext(Dispatchers.Main) {
            // The person, or a button of theirs, was quicker.
            if (ndm.visible.value || Transfers.runner.value != Runner.NONE || (ndm.activity.value?.active ?: 0u) > 0u) {
                false
            } else {
                Notifications.hideRunning(context)
                // Written before the task goes: Android may end the process with it.
                context.getSharedPreferences("app", Context.MODE_PRIVATE)
                    .edit().putLong(CLOSED_AT, System.currentTimeMillis()).commit()
                context.getSystemService(ActivityManager::class.java).appTasks.forEach {
                    runCatching { it.finishAndRemoveTask() }
                }
                true
            }
        }
        if (!closed) core.reopen()
    }
}
