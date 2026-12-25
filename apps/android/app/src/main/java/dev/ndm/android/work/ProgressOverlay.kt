package dev.ndm.android.work

import android.app.KeyguardManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.PowerManager
import android.provider.Settings
import android.util.Log
import androidx.core.content.ContextCompat
import dev.ndm.android.Background
import dev.ndm.android.MainActivity
import dev.ndm.android.Ndm
import dev.ndm.android.NdmApp
import dev.ndm.core.Core
import dev.ndm.core.OverlayBar
import dev.ndm.core.OverlaySetting
import dev.ndm.core.OverlaySight
import dev.ndm.core.overlayRunOver
import dev.ndm.core.overlaySetting
import dev.ndm.core.overlayShows
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * The tab over other apps: its setting, and when it is on the screen. Whether it is,
 * and what it shows, is decided in `ndm-ffi` (`overlay.rs`).
 *
 * It only looks on. It holds no lock and no service, so it never keeps the process alive.
 */
object ProgressOverlay {
    private const val WANTED = "overlay-wanted"
    private const val GRANTED = "overlay-granted"
    private const val SHOW_AFTER_MS = 1000L
    private const val UPDATE_MS = 1000L

    private val settingState = MutableStateFlow(OverlaySetting.OFF)
    val setting: StateFlow<OverlaySetting> = settingState

    /** The person closed the tab for the downloads that run now. */
    private val closed = MutableStateFlow(false)

    private fun prefs(context: Context) = context.getSharedPreferences("app", Context.MODE_PRIVATE)

    private fun read(context: Context) = overlaySetting(
        prefs(context).getBoolean(WANTED, false),
        prefs(context).getBoolean(GRANTED, false),
        Settings.canDrawOverlays(context),
    )

    /** The switch. Without the permission, Android's page for it is opened. */
    fun set(context: Context, on: Boolean) {
        val allowed = Settings.canDrawOverlays(context)
        prefs(context).edit().putBoolean(WANTED, on).putBoolean(GRANTED, on && allowed).apply()
        // Turned on anew: an x from before does not count.
        closed.value = false
        settingState.value = read(context)
        if (on && !allowed) Background.openOverlaySettings(context)
    }

    /** The app is on the screen again, perhaps from Android's page. */
    fun returned(context: Context) {
        val prefs = prefs(context)
        if (prefs.getBoolean(WANTED, false) && !prefs.getBoolean(GRANTED, false)) {
            // Allowed now, or the person came back without: then it is off, and that is all.
            if (Settings.canDrawOverlays(context)) {
                prefs.edit().putBoolean(GRANTED, true).apply()
            } else {
                prefs.edit().putBoolean(WANTED, false).apply()
            }
        }
        settingState.value = read(context)
    }

    fun watch(context: Context, ndm: Ndm) {
        settingState.value = read(context)
        ndm.scope.launch {
            ndm.activity.filterNotNull().collect {
                if (overlayRunOver(it.active, it.stoppedWithWork)) closed.value = false
            }
        }
        ndm.scope.launch {
            val active = ndm.activity.map { (it?.active ?: 0u) > 0u }
            combine(setting, ndm.visible, active, closed) { chosen, visible, busy, shut ->
                chosen != OverlaySetting.OFF && !visible && busy && !shut
            }.distinctUntilChanged().collectLatest { worthIt ->
                if (!worthIt) return@collectLatest
                val core = ndm.ready()
                withContext(Dispatchers.Main) { run(context, ndm, core) }
            }
        }
    }

    /** Runs while there may be something to show; cancelled, it takes the bar away. */
    private suspend fun run(context: Context, ndm: Ndm, core: Core) {
        val power = context.getSystemService(PowerManager::class.java)
        val keyguard = context.getSystemService(KeyguardManager::class.java)
        val window = OverlayWindow(context, onOpen = { open(context) }, onClose = { closed.value = true })
        fun shows() = overlayShows(
            OverlaySight(
                wanted = prefs(context).getBoolean(WANTED, false),
                allowed = Settings.canDrawOverlays(context),
                visible = ndm.visible.value,
                otherScreen = Background.somethingOnTop(context),
                active = ndm.activity.value?.active ?: 0u,
                screenOn = power.isInteractive,
                locked = keyguard.isKeyguardLocked,
                closed = closed.value,
            ),
        )
        try {
            screen(context).collectLatest {
                // Nothing to look at until the screen says something again.
                if (!power.isInteractive) {
                    window.hide()
                    return@collectLatest
                }
                while (true) {
                    var bar: OverlayBar? = null
                    if (shows()) {
                        // Not at once: NDM may only be opening something of its own.
                        if (!window.shown) {
                            delay(SHOW_AFTER_MS)
                            if (!shows()) continue
                        }
                        bar = withContext(Dispatchers.Default) { core.overlayBar() }
                    }
                    if (bar != null) window.show(bar) else window.hide()
                    delay(UPDATE_MS)
                }
            }
        } finally {
            window.hide()
        }
    }

    /** Once at the start, then each time the screen goes on or off or is unlocked. */
    private fun screen(context: Context) = callbackFlow<Unit> {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(c: Context, intent: Intent) {
                trySend(Unit)
            }
        }
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_SCREEN_ON)
            addAction(Intent.ACTION_SCREEN_OFF)
            addAction(Intent.ACTION_USER_PRESENT)
        }
        ContextCompat.registerReceiver(context, receiver, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        trySend(Unit)
        awaitClose { context.unregisterReceiver(receiver) }
    }.conflate()

    /** A visible overlay lets an app open its own activity; some makers' phones may not. */
    private fun open(context: Context) {
        val intent = Intent(context, MainActivity::class.java).setFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        try {
            context.startActivity(intent)
        } catch (e: Exception) {
            Log.w(NdmApp.TAG, "could not open from the bar", e)
            // The one behind the notification.
            runCatching { PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE).send() }
        }
    }
}
