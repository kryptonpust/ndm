package dev.ndm.android.work

import android.annotation.SuppressLint
import android.app.Service
import android.app.job.JobParameters
import android.app.job.JobService
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.annotation.RequiresApi
import androidx.core.app.ServiceCompat
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import dev.ndm.android.Background
import dev.ndm.android.NdmApp
import dev.ndm.android.t
import dev.ndm.android.ui.Browser
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Android 14+: the system lets a transfer a person asked for run as long as it needs. */
// The one id used here is out of WorkManager's way (see Transfers.JOB_ID).
@SuppressLint("SpecifyJobSchedulerIdRange")
@RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
class TransferJob : JobService() {
    private var work: Job? = null

    override fun onStartJob(params: JobParameters): Boolean {
        val ndm = NdmApp.ndm(this)
        // A job from before the service took over: nothing for it to do.
        val runner = Transfers.runner.value
        if (runner == Runner.SERVICE || runner == Runner.AVAILABLE) return false
        Transfers.entered(Runner.JOB)
        // Asked for within seconds of the start, before the database may be open.
        show(params, Notifications.running(this, ndm.activity.value))
        work = ndm.scope.launch {
            val running = launch {
                Transfers.runUntilDone(ndm) { show(params, Notifications.running(this@TransferJob, it)) }
            }
            // The downloads go on as they are; only what keeps the process changes.
            val handOver = launch {
                Transfers.runner.first { it == Runner.SERVICE || it == Runner.AVAILABLE }
                running.cancel()
            }
            running.join()
            handOver.cancel()
            Transfers.left(Runner.JOB)
            jobFinished(params, false)
        }
        return true
    }

    private fun show(params: JobParameters, n: android.app.Notification) =
        setNotification(params, Notifications.JOB_ID, n, JOB_END_NOTIFICATION_POLICY_REMOVE)

    /** The engine opens its connections again by itself, on whatever network there is. */
    override fun onNetworkChanged(params: JobParameters) = Unit

    override fun onStopJob(params: JobParameters): Boolean {
        Log.i(NdmApp.TAG, "transfer job stopped, reason ${params.stopReason}")
        work?.cancel()
        val reason = params.stopReason
        if (reason == JobParameters.STOP_REASON_CANCELLED_BY_APP) {
            Transfers.left(Runner.JOB)
            return false
        }
        // The heat status, most likely. Unless the downloads are to wait for the heat, they go
        // on in a service, if one may start.
        val device = reason == JobParameters.STOP_REASON_DEVICE_STATE
        val hot = device && Heat.keep() == Keep.WAIT
        if (device && !hot) {
            if (Transfers.startService(this)) {
                Transfers.entered(Runner.SERVICE)
                return false
            }
            if (Availability.carry()) return false
        }
        Background.jobStopped(this, reason)
        val byUser = reason == JobParameters.STOP_REASON_USER
        Transfers.stopped(this, byUser, reason == JobParameters.STOP_REASON_CONSTRAINT_CONNECTIVITY, hot)
        Transfers.left(Runner.JOB)
        // Again as soon as the network is back.
        return !byUser
    }
}

/**
 * Before Android 14, with the debug switch, and while the heat status holds the job back
 * though the downloads are to go on ([keepFor]): a foreground service.
 */
class TransferService : Service() {
    private var work: Job? = null
    private var awake: PowerManager.WakeLock? = null
    private var wifi: WifiManager.WifiLock? = null
    private var ended = false

    override fun onBind(intent: Intent?): IBinder? = null

    // NDM was swiped away; the browser's page goes with it, also if its window was gone before.
    override fun onTaskRemoved(rootIntent: Intent?) {
        Browser.close()
        super.onTaskRemoved(rootIntent)
    }

    // Released in `end`; a transfer has no time limit of its own.
    @SuppressLint("WakelockTimeout")
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val ndm = NdmApp.ndm(this)
        try {
            ServiceCompat.startForeground(
                this,
                Notifications.RUNNING_ID,
                Notifications.running(this, ndm.activity.value),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
            )
        } catch (e: Exception) {
            // Android 15: the day's time for `dataSync` is used up.
            Log.w(NdmApp.TAG, "the system refused the foreground service", e)
            ended = true
            Transfers.left(Runner.SERVICE)
            if (Transfers.runner.value == Runner.NONE) Transfers.runNow(this)
            stopSelf()
            return START_NOT_STICKY
        }
        if (work?.isActive == true) return START_STICKY
        Transfers.entered(Runner.SERVICE)
        awake = getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "ndm:transfer").apply { acquire() }
        @Suppress("DEPRECATION")
        wifi = applicationContext.getSystemService(WifiManager::class.java)
            .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "ndm:transfer").apply { acquire() }
        work = ndm.scope.launch {
            Transfers.runUntilDone(ndm) { Notifications.show(this@TransferService, it) }
            end()
        }
        return START_STICKY
    }

    private fun end() {
        ended = true
        awake?.takeIf { it.isHeld }?.release()
        wifi?.takeIf { it.isHeld }?.release()
        Transfers.left(Runner.SERVICE)
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    /** Android 15 ends `dataSync` services after about six hours a day: stop cleanly in time. */
    override fun onTimeout(startId: Int, fgsType: Int) {
        Log.i(NdmApp.TAG, "the foreground service has reached its time limit")
        work?.cancel()
        Transfers.stopped(this, byUser = false)
        end()
    }

    override fun onDestroy() {
        if (!ended) {
            Background.interrupted(this)
            work?.cancel()
            Transfers.stopped(this, byUser = false)
            end()
        }
        super.onDestroy()
    }
}

/**
 * Woken by WorkManager when Wi-Fi, the charger or the time has come, or when a transfer has
 * to go on without a job of its own. The system gives a worker about ten minutes; what is
 * left then waits for the next turn, from where it was.
 */
class WakeWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val ndm = NdmApp.ndm(applicationContext)
        // Someone else is at it already: only look again later.
        if (Transfers.runner.value != Runner.NONE) return Result.retry()
        // It has no time limit; this worker has.
        if (Availability.carry()) return Result.success()
        Transfers.entered(Runner.WORKER)
        try {
            Transfers.runUntilDone(ndm) { Notifications.show(applicationContext, it) }
            return Result.success()
        } catch (e: CancellationException) {
            // Checkpoint before the process may go. WorkManager runs a stopped worker again.
            withContext(NonCancellable) { ndm.ready().stop(t("wait-stopped")) }
            throw e
        } finally {
            Notifications.hideRunning(applicationContext)
            Transfers.left(Runner.WORKER)
        }
    }
}
