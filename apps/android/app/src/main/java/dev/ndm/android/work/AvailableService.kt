package dev.ndm.android.work

import android.annotation.SuppressLint
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.ServiceCompat
import dev.ndm.android.NdmApp
import dev.ndm.android.ui.Browser
import dev.ndm.core.WhenIdle
import kotlinx.coroutines.Job
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch

/**
 * Keeps the process, and with it the mesh, running while the app is closed. It holds no lock
 * while it only listens: packets from the network wake the phone. (The multicast lock, to be
 * found, is `Reach.kt`'s.)
 *
 * A download that another device starts while NDM is closed cannot get a job or the transfer
 * service of its own: Android grants neither from the background. It runs under this service
 * instead ([carry]), with a CPU and Wi-Fi lock for as long as something is active.
 */
class AvailableService : Service() {
    private var work: Job? = null

    @Volatile
    private var carrying = false
    private var awake: PowerManager.WakeLock? = null
    private var wifi: WifiManager.WifiLock? = null
    private var network: ConnectivityManager.NetworkCallback? = null

    override fun onBind(intent: Intent?): IBinder? = null

    // NDM was swiped away; the browser's page goes with it, also if its window was gone before.
    override fun onTaskRemoved(rootIntent: Intent?) {
        Browser.close()
        super.onTaskRemoved(rootIntent)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == TURN_OFF) {
            Availability.stopStaying(this)
            // Already another choice: the service goes all the same.
            close()
            return START_NOT_STICKY
        }
        try {
            ServiceCompat.startForeground(
                this,
                Notifications.AVAILABLE_ID,
                Notifications.available(this, Availability.holding.value),
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
                } else {
                    0
                },
            )
        } catch (e: Exception) {
            Log.w(NdmApp.TAG, "the system refused to keep NDM available", e)
            stopSelf()
            return START_NOT_STICKY
        }
        // Null after the system killed it; chosen otherwise or unpaired meanwhile.
        if (Availability.choice.value != WhenIdle.STAY || !Availability.hasKeys(this)) {
            close()
            return START_NOT_STICKY
        }
        if (Availability.service == null) {
            Availability.service = this
            watchNetwork()
            Log.i(NdmApp.TAG, "available to the other devices")
        }
        return START_STICKY
    }

    private fun watchNetwork() {
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onCapabilitiesChanged(network: Network, c: NetworkCapabilities) = reachable(
                c.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                    c.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET),
            )

            override fun onLost(network: Network) = reachable(false)
        }
        getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(callback)
        network = callback
    }

    private fun reachable(on: Boolean) {
        if (Availability.service !== this || Availability.holding.value == on) return
        Availability.holding.value = on
        Notifications.showAvailable(this, on)
    }

    @SuppressLint("WakelockTimeout") // Released when nothing is active any more.
    private fun lock(on: Boolean) {
        val cpu = awake ?: getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "ndm:available")
            .apply { setReferenceCounted(false) }
            .also { awake = it }
        @Suppress("DEPRECATION")
        val net = wifi ?: applicationContext.getSystemService(WifiManager::class.java)
            .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "ndm:available")
            .apply { setReferenceCounted(false) }
            .also { wifi = it }
        if (on) {
            cpu.acquire()
            net.acquire()
        } else {
            if (cpu.isHeld) cpu.release()
            if (net.isHeld) net.release()
        }
    }

    @Synchronized
    fun carry(): Boolean {
        if (carrying) return true
        carrying = true
        Transfers.entered(Runner.AVAILABLE)
        val ndm = NdmApp.ndm(this)
        work = ndm.scope.launch {
            try {
                coroutineScope {
                    val locks = launch { ndm.activity.collect { lock((it?.active ?: 0u) > 0u) } }
                    Transfers.runUntilDone(ndm) { Notifications.show(this@AvailableService, it) }
                    locks.cancel()
                }
            } finally {
                lock(false)
                Notifications.hideRunning(this@AvailableService)
                carrying = false
                Transfers.left(Runner.AVAILABLE)
            }
        }
        return true
    }

    /** Off: what was carried goes on by the other ways ([Transfers.watch]). */
    fun close() {
        release()
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun release() {
        if (Availability.service === this) {
            Availability.service = null
            Availability.holding.value = false
        }
        network?.let { getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(it) }
        network = null
        work?.cancel()
    }

    override fun onDestroy() {
        release()
        super.onDestroy()
    }

    companion object {
        const val TURN_OFF = "dev.ndm.android.AVAILABLE_OFF"
    }
}
