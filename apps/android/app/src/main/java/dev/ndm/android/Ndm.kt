package dev.ndm.android

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.util.Log
import dev.ndm.android.work.Heat
import dev.ndm.android.work.CloseWhenDone
import dev.ndm.android.work.Runner
import dev.ndm.android.work.Transfers
import dev.ndm.core.Activity
import dev.ndm.core.Core
import dev.ndm.core.CoreConfig
import dev.ndm.core.Details
import dev.ndm.core.Devices
import dev.ndm.core.Header
import dev.ndm.core.ListUpdate
import dev.ndm.core.Listener
import dev.ndm.core.Notice
import dev.ndm.core.Row
import dev.ndm.core.Speed
import dev.ndm.core.endedByClosing
import dev.ndm.core.text
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** The downloads screen: `ndm-view`'s rows, put together from the updates. */
data class ListState(
    val header: Header,
    val ids: List<ULong>,
    val rows: Map<ULong, Row>,
)

/**
 * Folds an update into the state. Rows that left are dropped only when the order is sent
 * again, so a filter change does not make the next one fetch rows it has already had.
 */
fun ListState?.with(u: ListUpdate): ListState {
    val changed = u.changed.associateBy { it.id }
    return ListState(
        header = u.header,
        ids = u.ids ?: this?.ids.orEmpty(),
        rows = this?.rows.orEmpty() + changed,
    )
}

/**
 * The engine in this process and what it says, as flows. All logic is in Rust
 * (`crates/ndm-ffi`); this class only holds the latest records.
 */
class Ndm(private val context: Context) : Listener {
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    private val coreState = MutableStateFlow<Core?>(null)
    private val failure = MutableStateFlow<String?>(null)
    private val listState = MutableStateFlow<ListState?>(null)
    private val detailsState = MutableStateFlow<Details?>(null)
    private val activityState = MutableStateFlow<Activity?>(null)
    private val devicesState = MutableStateFlow<Devices?>(null)
    private val speedState = MutableStateFlow<Speed?>(null)
    private val changes = MutableStateFlow(0)

    // A channel, not a shared flow: what is said before a screen is there waits for it.
    private val said = Channel<String>(8, BufferOverflow.DROP_OLDEST)
    private val noticeFlow =
        MutableSharedFlow<Notice>(extraBufferCapacity = 32, onBufferOverflow = BufferOverflow.DROP_OLDEST)

    /** Null until the database is open. */
    val core: StateFlow<Core?> = coreState

    /** Why the database could not be opened. */
    val openError: StateFlow<String?> = failure
    val list: StateFlow<ListState?> = listState
    val details: StateFlow<Details?> = detailsState
    val activity: StateFlow<Activity?> = activityState
    val speed: StateFlow<Speed?> = speedState
    val devices: StateFlow<Devices?> = devicesState

    /** Counts changes of settings and ended downloads. */
    val changed: StateFlow<Int> = changes
    val messages: Flow<String> = said.receiveAsFlow()
    val notices: SharedFlow<Notice> = noticeFlow

    /** The app is on screen. */
    val visible = MutableStateFlow(false)

    fun start() {
        scope.launch(Dispatchers.IO) {
            try {
                Native.prepare(context)
                // Internal storage: private, never backed up, no FUSE in the way.
                val files = context.noBackupFilesDir
                val stopped = stoppedByPerson()
                coreState.value = Core.open(
                    CoreConfig(
                        dataDir = File(files, "data").path,
                        downloadDir = File(files, "downloads").path,
                        version = BuildConfig.VERSION_NAME,
                        hasTrash = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R,
                        startPaused = stopped,
                        closedWorld = false,
                    ),
                    PhoneHost(context),
                    this@Ndm,
                )
                watchNetwork()
                Reach(context, this@Ndm).start()
                watchScreens()
                if (stopped && activity.filterNotNull().first().paused != null) say(t("stopped-by-user"))
            } catch (e: Exception) {
                Log.e(NdmApp.TAG, "could not open", e)
                failure.value = e.message ?: e.toString()
            }
        }
    }

    /** The last process was ended in the system's list of active apps, or by a forced stop. */
    private fun stoppedByPerson(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return false
        val last = context.getSystemService(ActivityManager::class.java)
            .getHistoricalProcessExitReasons(null, 0, 1).firstOrNull() ?: return false
        val prefs = context.getSharedPreferences("app", Context.MODE_PRIVATE)
        // Once: the next start of the same history must not pause again.
        if (last.timestamp == prefs.getLong(LAST_EXIT, 0)) return false
        prefs.edit().putLong(LAST_EXIT, last.timestamp).apply()
        Background.processEnded(context, last.reason)
        // NDM removing its own task when done may read like the person ending it.
        return last.reason == ApplicationExitInfo.REASON_USER_REQUESTED &&
            !endedByClosing(prefs.getLong(CloseWhenDone.CLOSED_AT, 0), last.timestamp)
    }

    suspend fun ready(): Core = coreState.filterNotNull().first()

    /** Run a command off the main thread. */
    fun run(command: suspend (Core) -> Unit) {
        scope.launch { command(ready()) }
    }

    fun say(message: String) {
        said.trySend(message)
    }

    /** The details screen shows [id] (null: it is gone). */
    fun showDetails(id: ULong?) {
        detailsState.value = null
        run { it.showDetails(id) }
    }

    /** No network at all. The engine rests then instead of using up its tries. */
    val offline = MutableStateFlow(false)

    fun isOnline(): Boolean = context.getSystemService(ConnectivityManager::class.java).activeNetwork != null

    // Counted: in a change of screens the next one is there before the last one is gone.
    private val devicesScreens = MutableStateFlow(0)
    private val listScreens = MutableStateFlow(0)

    /** The Devices screen is open. */
    val showsDevices: Flow<Boolean> = devicesScreens.map { it > 0 }.distinctUntilChanged()

    fun watchDevices(on: Boolean) = devicesScreens.update { if (on) it + 1 else it - 1 }

    /** The downloads screen, which lists the others' downloads too. */
    fun watchOthers(on: Boolean) = listScreens.update { if (on) it + 1 else it - 1 }

    /** Tells the core who looks, one change after the other. Out of sight, nobody does. */
    private fun watchScreens() {
        scope.launch {
            combine(showsDevices, visible) { screen, open -> screen && open }
                .distinctUntilChanged()
                .collectLatest { on ->
                    // Turning the phone is no reason to forget what is listed.
                    if (!on) delay(1000)
                    ready().watchDevices(on)
                }
        }
        scope.launch {
            // Nothing is asked of anyone while no device is linked.
            combine(listScreens, visible, devices) { n, open, d -> n > 0 && open && d?.linked == true }
                .distinctUntilChanged()
                .collectLatest { on ->
                    if (!on) delay(1000)
                    ready().watchOthers(on)
                }
        }
    }

    private fun watchNetwork() {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        cm.registerDefaultNetworkCallback(object : ConnectivityManager.NetworkCallback() {
            private var metered: Boolean? = null

            override fun onCapabilitiesChanged(network: Network, c: NetworkCapabilities) {
                val now = !c.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
                if (now == metered) return
                metered = now
                offline.value = false
                this@Ndm.run {
                    it.refreshConditions()
                    // With the app on screen, or a service that stayed, nothing has to wait
                    // for the job scheduler.
                    if ((visible.value || Transfers.runner.value != Runner.NONE) && Heat.allows(this@Ndm)) it.resume()
                }
            }

            override fun onLost(network: Network) {
                metered = null
                offline.value = true
                this@Ndm.run { if (offline.value) it.stop(t("wait-offline")) }
            }
        })
    }

    // ---- Listener: called from the engine's threads

    override fun onList(update: ListUpdate) = listState.update { it.with(update) }

    override fun onDetails(details: Details?) {
        detailsState.value = details
    }

    override fun onActivity(activity: Activity) {
        activityState.value = activity
    }

    override fun onSpeed(speed: Speed?) {
        speedState.value = speed
    }

    override fun onDevices(devices: Devices) {
        devicesState.value = devices
    }

    override fun onNotice(notice: Notice) {
        noticeFlow.tryEmit(notice)
    }

    override fun onMessage(text: String) = say(text)

    override fun onChanged() = changes.update { it + 1 }

    private companion object {
        const val LAST_EXIT = "last-exit"
    }
}

/** A message of `ndm-view` or `i18n/android.ftl`. */
fun t(id: String): String = Words.get(id)

/** Looked up once: composables ask for the same words again and again. */
private object Words {
    private val known = java.util.concurrent.ConcurrentHashMap<String, String>()

    fun get(id: String): String = known.getOrPut(id) { text(id) }
}
