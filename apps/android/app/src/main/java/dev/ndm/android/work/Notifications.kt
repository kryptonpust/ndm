package dev.ndm.android.work

import android.Manifest
import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import dev.ndm.android.MainActivity
import dev.ndm.android.NdmApp
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.core.ActResult
import dev.ndm.core.Action
import dev.ndm.core.ActiveJob
import dev.ndm.core.Activity
import dev.ndm.core.Notice
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** The notification while downloads run, the one after a pause, and "finished" / "failed". */
object Notifications {
    const val RUNNING_ID = 1
    private const val PAUSED_ID = 2
    /** The transfer job's running notification, apart from the services'. */
    const val JOB_ID = 3
    private const val HOT_ID = 4
    const val AVAILABLE_ID = 5
    private const val AVAILABLE = "available"
    private const val RUNNING = "running"
    private const val ENDED = "ended"
    // From the clock: a notification that outlives its process is not written over by the next.
    private val nextId = AtomicInteger(100 + (System.currentTimeMillis() / 1000 % 1_000_000).toInt())

    fun createChannels(context: Context) {
        val m = context.getSystemService(NotificationManager::class.java)
        m.createNotificationChannel(
            NotificationChannel(RUNNING, t("notify-channel-running"), NotificationManager.IMPORTANCE_LOW)
                .apply { setShowBadge(false) },
        )
        m.createNotificationChannel(
            NotificationChannel(AVAILABLE, t("notify-channel-available"), NotificationManager.IMPORTANCE_LOW)
                .apply { setShowBadge(false) },
        )
        m.createNotificationChannel(
            NotificationChannel(ENDED, t("notify-channel-done"), NotificationManager.IMPORTANCE_DEFAULT),
        )
    }

    fun allowed(context: Context): Boolean = NotificationManagerCompat.from(context).areNotificationsEnabled() &&
        (
            Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
            )

    private fun base(context: Context, channel: String): NotificationCompat.Builder {
        val open = Intent(context, MainActivity::class.java).setFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        return NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_mark)
            .setColor(context.getColor(R.color.accent))
            .setContentIntent(PendingIntent.getActivity(context, 0, open, PendingIntent.FLAG_IMMUTABLE))
    }

    private fun NotificationCompat.Builder.button(
        context: Context,
        icon: Int,
        label: String,
        command: String,
        key: String = "",
    ) = addAction(
        NotificationCompat.Action.Builder(
            icon,
            label,
            PendingIntent.getBroadcast(
                context,
                (command + key).hashCode(),
                Intent(context, NotificationActions::class.java).setAction(command).putExtra(NotificationActions.KEY, key),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            ),
        )
            // Not for whoever holds a locked phone.
            .setAuthenticationRequired(command == NotificationActions.CANCEL)
            .build(),
    )

    fun running(context: Context, a: Activity?): Notification {
        val b = base(context, RUNNING)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
        val only = a?.only
        when {
            only != null -> {
                b.setContentTitle(only.name).setContentText(only.text)
                val p = only.permille
                b.setProgress(1000, p?.toInt() ?: 0, p == null)
                if (only.canPause) {
                    b.button(context, R.drawable.ic_pause, t("action-pause"), NotificationActions.PAUSE, only.key)
                }
                b.button(context, R.drawable.ic_x, t("action-cancel"), NotificationActions.CANCEL, only.key)
            }
            a != null && a.active > 0u -> {
                b.setContentTitle(a.summary)
                b.button(context, R.drawable.ic_pause, t("action-pause-all"), NotificationActions.PAUSE_ALL)
            }
            else -> b.setContentTitle(t("notify-starting"))
        }
        return b.build()
    }

    fun show(context: Context, a: Activity) = post(context, RUNNING_ID, running(context, a))

    fun hideRunning(context: Context) = NotificationManagerCompat.from(context).cancel(RUNNING_ID)

    /** Why nothing runs, while it is too hot. */
    fun tooHot(context: Context, on: Boolean) {
        if (!on) {
            NotificationManagerCompat.from(context).cancel(HOT_ID)
            return
        }
        val b = base(context, RUNNING)
            .setContentTitle(t("notify-hot-title"))
            .setContentText(t("notify-hot"))
            .setStyle(NotificationCompat.BigTextStyle().bigText(t("notify-hot")))
            .setOnlyAlertOnce(true)
        post(context, HOT_ID, b.build())
    }

    /** The permanent one of [AvailableService]. */
    fun available(context: Context, reachable: Boolean): Notification {
        val off = Intent(context, AvailableService::class.java).setAction(AvailableService.TURN_OFF)
        return base(context, AVAILABLE)
            .setContentTitle(t("notify-available"))
            .setContentText(t(if (reachable) "notify-available-on" else "notify-available-waiting"))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .addAction(
                R.drawable.ic_x,
                t("notify-available-off"),
                PendingIntent.getService(context, 0, off, PendingIntent.FLAG_IMMUTABLE),
            )
            .build()
    }

    fun showAvailable(context: Context, reachable: Boolean) =
        post(context, AVAILABLE_ID, available(context, reachable))

    private fun paused(context: Context, job: ActiveJob) {
        val b = base(context, RUNNING)
            .setContentTitle(job.name)
            .setContentText(job.text)
            .setOnlyAlertOnce(true)
            .setAutoCancel(true)
        job.permille?.let { b.setProgress(1000, it.toInt(), false) }
        b.button(context, R.drawable.ic_play, t("action-resume"), NotificationActions.RESUME, job.key)
        b.button(context, R.drawable.ic_x, t("action-cancel"), NotificationActions.CANCEL, job.key)
        post(context, PAUSED_ID, b.build())
    }

    fun hidePaused(context: Context) = NotificationManagerCompat.from(context).cancel(PAUSED_ID)

    /** After a pause from outside the app: a way to go on without opening it. */
    suspend fun offerResume(context: Context) {
        val ndm = NdmApp.ndm(context)
        val job = withTimeoutOrNull(5000) { ndm.activity.filterNotNull().first { it.paused != null }.paused }
        if (job != null) paused(context, job)
    }

    fun announce(context: Context, n: Notice) {
        val b = base(context, ENDED)
            .setContentTitle(n.title)
            .setContentText(n.text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(n.text))
            .setAutoCancel(true)
        post(context, nextId.incrementAndGet(), b.build())
    }

    // Checked in `allowed`; without the permission there is nothing to do.
    @SuppressLint("MissingPermission")
    private fun post(context: Context, id: Int, n: Notification) {
        if (allowed(context)) NotificationManagerCompat.from(context).notify(id, n)
    }
}

/** The buttons of the notifications. */
class NotificationActions : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val key = intent.getStringExtra(KEY).orEmpty()
        val command = intent.action
        Log.i(NdmApp.TAG, "notification button: $command")
        val ndm = NdmApp.ndm(context)
        val pending = goAsync()
        ndm.scope.launch {
            try {
                val core = ndm.ready()
                Notifications.hidePaused(context)
                val said = when (command) {
                    PAUSE -> core.actOnKey(key, Action.PAUSE)
                    RESUME -> core.actOnKey(key, Action.RESUME)
                    CANCEL -> core.actOnKey(key, Action.CANCEL)
                    PAUSE_ALL -> core.bulk(false)?.let { ActResult.Say(it) }
                    else -> null
                }
                if (said is ActResult.Say) ndm.say(said.text)
                if (command == PAUSE || command == PAUSE_ALL) Notifications.offerResume(context)
            } finally {
                pending.finish()
            }
        }
    }

    companion object {
        const val KEY = "key"
        const val PAUSE = "dev.ndm.android.PAUSE"
        const val RESUME = "dev.ndm.android.RESUME"
        const val CANCEL = "dev.ndm.android.CANCEL"
        const val PAUSE_ALL = "dev.ndm.android.PAUSE_ALL"
    }
}
