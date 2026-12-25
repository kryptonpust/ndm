package dev.ndm.android.work

import android.app.job.JobInfo
import android.app.job.JobScheduler
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.util.Log
import androidx.annotation.RequiresApi
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.Operation
import androidx.work.WorkManager
import dev.ndm.android.BuildConfig
import dev.ndm.android.Ndm
import dev.ndm.android.NdmApp
import dev.ndm.android.t
import dev.ndm.core.Activity
import dev.ndm.core.WakePlan
import java.io.File
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.sample
import kotlinx.coroutines.launch

/** What keeps the process running right now. */
enum class Runner { NONE, JOB, SERVICE, WORKER, AVAILABLE }

/**
 * Gets the system's permission to run for as long as there is something to do:
 *
 * - downloads are active: a user-initiated data transfer job (Android 14+) or a `dataSync`
 *   foreground service (before); the service too on Android 14+ while the heat status says
 *   severe and the downloads are not to wait for it ([keepFor]); [AvailableService], if it
 *   is up, when neither can be had from the background;
 * - all that is left waits for Wi-Fi, the charger or a time: WorkManager wakes the app;
 * - the system stopped us, or the process may be killed: WorkManager looks again later.
 *
 * Nothing here decides what is downloaded: that is the engine's `Activity`.
 */
object Transfers {
    /** WorkManager counts its own job ids up from zero: far away from them. */
    const val JOB_ID = 2_000_000_000
    private const val NOW = "ndm-now"
    private const val LATER = "ndm-later"
    private const val AT = "ndm-at"
    private const val WAKE_MS = 3 * 60_000L
    private const val REARM_MS = 2 * 60_000L

    private val runnerState = MutableStateFlow(Runner.NONE)
    val runner: StateFlow<Runner> = runnerState

    fun entered(r: Runner) {
        Log.i(NdmApp.TAG, "running as $r")
        runnerState.value = r
    }

    fun left(r: Runner) {
        if (runnerState.compareAndSet(r, Runner.NONE)) Log.i(NdmApp.TAG, "no longer running as $r")
    }

    fun watch(context: Context, ndm: Ndm) {
        Heat.watch(context, ndm)
        ndm.scope.launch {
            combine(
                ndm.activity.filterNotNull().map { (it.active > 0u) }.distinctUntilChanged(),
                runnerState,
            ) { active, runner -> active && runner == Runner.NONE }
                .distinctUntilChanged()
                .collectLatest { needed ->
                    while (needed) {
                        start(context, ndm)
                        // The runner normally reports within a moment, and this block ends.
                        delay(30_000)
                    }
                }
        }
        ndm.scope.launch {
            combine(ndm.activity.filterNotNull(), runnerState) { a, r -> Later.of(a) to r }
                .distinctUntilChanged()
                .collectLatest { (later, runner) ->
                    // A worker that is running, or about to, must not lose its work to its own
                    // plan: what it waited for is over the moment it starts.
                    delay(2000)
                    if (runner == Runner.WORKER) return@collectLatest
                    plan(context, later)
                    // A job or service that dies with its process does not come back at once
                    // on every Android version. While this process lives it keeps putting the
                    // wake-up off; once it is gone, the wake-up comes.
                    while (later.unfinished) {
                        delay(REARM_MS)
                        wakeLater(context)
                    }
                }
        }
        ndm.scope.launch {
            ndm.notices.collect {
                if (ndm.visible.value) CloseWhenDone.seen(ndm, it) else Notifications.announce(context, it)
            }
        }
    }

    /** Debug builds can be told to use the way of older Android versions (see the README). */
    private fun oldWay(context: Context) =
        BuildConfig.DEBUG && File(context.noBackupFilesDir, "use-foreground-service").exists()

    /** The Android version whose way of running is used. */
    fun sdk(context: Context) =
        if (oldWay(context)) Build.VERSION_CODES.TIRAMISU else Build.VERSION.SDK_INT

    private suspend fun start(context: Context, ndm: Ndm) {
        val a = ndm.activity.value ?: return
        // Started while NDM is closed: the service that is there takes it.
        if (!ndm.visible.value && Availability.service != null) {
            if (Heat.allows(ndm) && Availability.carry()) return
        }
        val keep = Heat.keep()
        val started = when (keep) {
            Keep.WAIT -> return Heat.hold(ndm)
            Keep.JOB -> Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE && scheduleJob(context, a)
            Keep.SERVICE -> startService(context)
        }
        if (started || Availability.carry()) return
        // The job that the status may hold back is still better than none.
        val jobs = sdk(context) >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
        if (jobs && keep == Keep.SERVICE && Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            scheduleJob(context, a)
        }
        // Not allowed from the background: a plain worker gets ten minutes at a time.
        runNow(context)
    }

    /**
     * The app is about to leave the screen: the last moment at which Android surely allows the
     * foreground service, if the job is not going to be left to run.
     */
    fun leaving(context: Context) {
        val ndm = NdmApp.ndm(context)
        val runner = runnerState.value
        if (runner == Runner.SERVICE || runner == Runner.AVAILABLE) return
        if ((ndm.activity.value?.active ?: 0u) == 0u) return
        if (sdk(context) >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE && Heat.keep() == Keep.SERVICE) startService(context)
    }

    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private fun scheduleJob(context: Context, a: Activity): Boolean {
        val scheduler = context.getSystemService(JobScheduler::class.java)
        if (scheduler.getPendingJob(JOB_ID) != null) return true
        val network = NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET).build()
        val job = JobInfo.Builder(JOB_ID, ComponentName(context, TransferJob::class.java))
            .setUserInitiated(true)
            .setRequiredNetwork(network)
            .apply {
                val left = a.bytesLeft.toLong()
                if (left > 0) setEstimatedNetworkBytes(left, 0)
            }
            .build()
        return try {
            (scheduler.schedule(job) == JobScheduler.RESULT_SUCCESS).also {
                Log.i(NdmApp.TAG, if (it) "transfer job scheduled" else "the system refused the transfer job")
            }
        } catch (e: Exception) {
            Log.w(NdmApp.TAG, "the system refused the transfer job", e)
            false
        }
    }

    fun startService(context: Context): Boolean = try {
        context.startForegroundService(Intent(context, TransferService::class.java))
        true
    } catch (e: Exception) {
        Log.w(NdmApp.TAG, "the system refused the foreground service", e)
        false
    }

    fun runNow(context: Context) {
        val work = OneTimeWorkRequestBuilder<WakeWorker>()
            .setConstraints(Constraints(requiredNetworkType = NetworkType.CONNECTED))
            .build()
        WorkManager.getInstance(context).enqueueUniqueWork(NOW, ExistingWorkPolicy.KEEP, work)
    }

    /** When to wake the app if its process is gone. */
    data class Later(val wake: WakePlan, val unfinished: Boolean) {
        companion object {
            fun of(a: Activity) = Later(a.wake, a.active > 0u || a.stoppedWithWork)
        }
    }

    /** Schedule the wake-ups now and wait until they are stored. Blocks: not for the main thread. */
    fun planNow(context: Context, a: Activity) = plan(context, Later.of(a)).forEach { it.result.get() }

    private fun plan(context: Context, later: Later): List<Operation> {
        val works = WorkManager.getInstance(context)
        val done = mutableListOf<Operation>()
        fun set(name: String, wanted: Boolean, delayMs: Long, constraints: Constraints) {
            if (!wanted) {
                done += works.cancelUniqueWork(name)
                return
            }
            val work = OneTimeWorkRequestBuilder<WakeWorker>()
                .setConstraints(constraints)
                .setInitialDelay(delayMs, TimeUnit.MILLISECONDS)
                // "Retry" means that something else was at work: no hurry to look again.
                .setBackoffCriteria(BackoffPolicy.LINEAR, 15, TimeUnit.MINUTES)
                .build()
            // Only a start time changes; the other works are the same each time.
            done += works.enqueueUniqueWork(name, if (name == AT) ExistingWorkPolicy.REPLACE else ExistingWorkPolicy.KEEP, work)
        }
        val connected = Constraints(requiredNetworkType = NetworkType.CONNECTED)
        set("ndm-unmetered", later.wake.unmetered, 0, Constraints(requiredNetworkType = NetworkType.UNMETERED))
        set(
            "ndm-charging",
            later.wake.charging,
            0,
            Constraints(requiredNetworkType = NetworkType.CONNECTED, requiresCharging = true),
        )
        val at = later.wake.atMs
        set(AT, at != null, ((at ?: 0) - System.currentTimeMillis()).coerceAtLeast(0) + 1000, connected)
        done += if (later.unfinished) wakeLater(context) else works.cancelUniqueWork(LATER)
        return done
    }

    private fun wakeLater(context: Context): Operation {
        val work = OneTimeWorkRequestBuilder<WakeWorker>()
            .setConstraints(Constraints(requiredNetworkType = NetworkType.CONNECTED))
            .setInitialDelay(WAKE_MS, TimeUnit.MILLISECONDS)
            .build()
        return WorkManager.getInstance(context).enqueueUniqueWork(LATER, ExistingWorkPolicy.REPLACE, work)
    }

    /**
     * Shared by all runners: carry on, keep [show] up to date, return when nothing is left to
     * do. A short pause at the end, because one download often follows another.
     */
    @OptIn(kotlinx.coroutines.FlowPreview::class)
    suspend fun runUntilDone(ndm: Ndm, show: (Activity) -> Unit) {
        val core = ndm.ready()
        if (Heat.allows(ndm)) core.resume()
        core.refreshConditions()
        val activity = ndm.activity.filterNotNull()
        kotlinx.coroutines.coroutineScope {
            val shown = launch { activity.sample(1000).collect { if (it.active > 0u) show(it) } }
            try {
                combine(activity, ndm.offline) { a, offline ->
                    // Between two networks a service keeps its place: from the background it
                    // could not start again.
                    a.active > 0u || (offline && a.stoppedWithWork)
                }.distinctUntilChanged().collectLatest { busy ->
                    if (!busy) {
                        delay(2000)
                        throw Done()
                    }
                }
            } catch (_: Done) {
            } finally {
                shown.cancel()
            }
        }
    }

    private class Done : Exception()

    /** The system takes the permission to run away. */
    fun stopped(context: Context, byUser: Boolean, offline: Boolean = false, hot: Boolean = false) {
        val ndm = NdmApp.ndm(context)
        ndm.scope.launch {
            val core = ndm.ready()
            if (byUser) {
                core.pauseEverything()
                ndm.say(t("stopped-by-user"))
            }
            if (hot) {
                Heat.hold(ndm)
            } else {
                core.stop(t(if (offline) "wait-offline" else "wait-stopped"))
            }
        }
    }
}
