package dev.ndm.android

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.app.job.JobParameters
import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.annotation.RequiresApi
import dev.ndm.android.work.Notifications
import dev.ndm.android.work.Runner
import dev.ndm.android.work.Transfers
import dev.ndm.core.AskFacts
import dev.ndm.core.askAboutBackground
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.launch

/** What Android lets NDM do while it is not on the screen. */
data class BackgroundState(
    /** Battery optimisation applies to NDM. */
    val optimised: Boolean = false,
    /** The person, or the system for them, restricted NDM in the background. */
    val restricted: Boolean = false,
    val notifications: Boolean = true,
) {
    val limited get() = optimised || restricted
}

/** Makers whose phones need more than Android's own setting. Others can be added here. */
enum class Maker(
    private val names: Set<String>,
    /** Message ids, one for each step. */
    val steps: List<String>,
    /** Message id of the button that opens [page]. */
    val button: String,
    private val page: ComponentName,
) {
    // Android has no way to read Autostart: nothing may say that it is on or off.
    XIAOMI(
        setOf("xiaomi", "redmi", "poco"),
        listOf("background-xiaomi-autostart", "background-xiaomi-battery"),
        "background-autostart",
        ComponentName("com.miui.securitycenter", "com.miui.permcenter.autostart.AutoStartManagementActivity"),
    ),
    ;

    /** The maker's page, or NDM's own details page where that cannot be opened. */
    fun open(context: Context) {
        if (!context.tryOpen(Intent().setComponent(page))) context.tryOpen(Background.details(context))
    }

    companion object {
        fun current(): Maker? = entries.firstOrNull { Build.MANUFACTURER.lowercase() in it.names }
    }
}

private fun Context.tryOpen(intent: Intent): Boolean = try {
    startActivity(intent)
    true
} catch (_: ActivityNotFoundException) {
    false
} catch (_: SecurityException) {
    false
}

/**
 * Reads the limits, and remembers what is needed to ask about them at the right time: the
 * rule itself is `ask_about_background` in `ndm-ffi`.
 */
object Background {
    private const val ASKED = "background-asked"
    private const val LEFT = "background-left-running"
    private const val INTERRUPTED = "background-interrupted"
    private const val RUNNING = "background-transfer-running"

    private val stateFlow = MutableStateFlow(BackgroundState())
    private val askFlow = MutableStateFlow(false)

    val state: StateFlow<BackgroundState> = stateFlow

    /** The question is due: show it when the app is on the screen. */
    val ask: StateFlow<Boolean> = askFlow

    private fun prefs(context: Context): SharedPreferences = context.getSharedPreferences("app", Context.MODE_PRIVATE)

    fun refresh(context: Context) {
        val power = context.getSystemService(PowerManager::class.java)
        val activities = context.getSystemService(ActivityManager::class.java)
        stateFlow.value = BackgroundState(
            optimised = !power.isIgnoringBatteryOptimizations(context.packageName),
            restricted = activities.isBackgroundRestricted,
            notifications = Notifications.allowed(context),
        )
    }

    /** Keeps note of a running transfer, for a process that does not live to say so itself. */
    fun watch(context: Context, ndm: Ndm) {
        ndm.scope.launch {
            combine(Transfers.runner, ndm.activity.filterNotNull()) { runner, a ->
                runner to when {
                    a.active > 0u && runner != Runner.NONE -> true
                    a.active == 0u && !a.stoppedWithWork -> false
                    // Between the two nothing changes.
                    else -> null
                }
            }.distinctUntilChanged().collect { (_, running) ->
                if (running != null) prefs(context).edit().putBoolean(RUNNING, running).apply()
            }
        }
    }

    /** The app is on the screen: read again, and see whether the question is due. */
    fun returned(context: Context) {
        refresh(context)
        evaluate(context)
    }

    /** The app leaves the screen. */
    fun left(context: Context, ndm: Ndm) {
        // Its own picker or settings page on top is not the person leaving.
        if ((ndm.activity.value?.active ?: 0u) == 0u || somethingOnTop(context)) return
        refresh(context)
        if (stateFlow.value.limited) prefs(context).edit().putBoolean(LEFT, true).apply()
    }

    /** Whether something NDM opened lies on top of it. */
    fun somethingOnTop(context: Context): Boolean =
        context.getSystemService(ActivityManager::class.java).appTasks.any {
            runCatching { it.taskInfo.numActivities > 1 }.getOrDefault(false)
        }

    /** The system, or the person, stopped the transfer job. */
    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    fun jobStopped(context: Context, reason: Int) {
        // Not the network, not heat, not the person.
        val bySystem = when (reason) {
            JobParameters.STOP_REASON_UNDEFINED,
            JobParameters.STOP_REASON_PREEMPT,
            JobParameters.STOP_REASON_TIMEOUT,
            JobParameters.STOP_REASON_QUOTA,
            JobParameters.STOP_REASON_BACKGROUND_RESTRICTION,
            JobParameters.STOP_REASON_APP_STANDBY,
            -> true
            else -> false
        }
        if (bySystem) interrupted(context) else prefs(context).edit().putBoolean(RUNNING, false).apply()
    }

    /** A transfer was ended under NDM's feet. Counts if it was in the background with work left. */
    fun interrupted(context: Context) {
        val ndm = NdmApp.ndm(context)
        if (ndm.visible.value || (ndm.activity.value?.active ?: 0u) == 0u) return
        prefs(context).edit().putBoolean(INTERRUPTED, true).putBoolean(RUNNING, false).apply()
        returned(context)
    }

    /** Why the last process ended, read once at the start of this one. */
    @RequiresApi(Build.VERSION_CODES.R)
    fun processEnded(context: Context, reason: Int) {
        val bySystem = when (reason) {
            ApplicationExitInfo.REASON_LOW_MEMORY,
            ApplicationExitInfo.REASON_SIGNALED,
            ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE,
            ApplicationExitInfo.REASON_DEPENDENCY_DIED,
            ApplicationExitInfo.REASON_OTHER,
            -> true
            else -> false
        }
        val prefs = prefs(context)
        if (bySystem && prefs.getBoolean(RUNNING, false)) prefs.edit().putBoolean(INTERRUPTED, true).apply()
        prefs.edit().putBoolean(RUNNING, false).apply()
        returned(context)
    }

    private fun evaluate(context: Context) {
        val prefs = prefs(context)
        val limited = stateFlow.value.limited
        // Nothing to ask for: what happened meanwhile is no reason to ask later.
        if (!limited) prefs.edit().remove(LEFT).remove(INTERRUPTED).apply()
        askFlow.value = askAboutBackground(
            AskFacts(
                limited = limited,
                asked = prefs.getInt(ASKED, 0).toUInt(),
                leftRunning = prefs.getBoolean(LEFT, false),
                interrupted = prefs.getBoolean(INTERRUPTED, false),
            ),
        )
    }

    /** "Not now", "Open settings" or dismissed. */
    fun answered(context: Context) {
        val prefs = prefs(context)
        prefs.edit().putInt(ASKED, prefs.getInt(ASKED, 0) + 1).remove(LEFT).remove(INTERRUPTED).apply()
        askFlow.value = false
    }

    /** "Display over other apps" for NDM. Android 11 and later show the list of apps instead. */
    fun openOverlaySettings(context: Context) {
        val own = Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, Uri.fromParts("package", context.packageName, null))
        if (!context.tryOpen(own)) context.tryOpen(details(context))
    }

    fun details(context: Context): Intent =
        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null))

    /**
     * The battery list, or NDM's details page when it is restricted. Not the one-tap request:
     * Google Play restricts the permission it needs.
     */
    fun openSettings(context: Context) {
        val first = if (stateFlow.value.restricted) {
            details(context)
        } else {
            Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
        }
        if (!context.tryOpen(first)) context.tryOpen(details(context))
    }
}
