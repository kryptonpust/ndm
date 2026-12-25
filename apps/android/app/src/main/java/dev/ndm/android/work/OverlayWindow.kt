package dev.ndm.android.work

import android.annotation.SuppressLint
import android.content.ComponentCallbacks
import android.content.Context
import android.content.res.Configuration
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.ContextThemeWrapper
import android.view.Display
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.view.WindowInsets
import android.view.WindowManager
import android.view.accessibility.AccessibilityManager
import dev.ndm.android.NdmApp
import dev.ndm.android.ui.theme.DarkPalette
import dev.ndm.android.ui.theme.LightPalette
import dev.ndm.core.OverlayBar
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * The window over other apps: the tab at one edge, or the card a tap on it opens. Plain
 * views, because a Compose view outside an activity needs a lifecycle and saved state of
 * its own. Only for the main thread.
 *
 * It never excludes the system's gestures: a swipe from the edge stays Android's "back".
 */
internal class OverlayWindow(
    private val app: Context,
    private val onOpen: () -> Unit,
    private val onClose: () -> Unit,
) : ComponentCallbacks {
    private class Window(
        val manager: WindowManager,
        val view: View,
        val params: WindowManager.LayoutParams,
        val fill: (OverlayBar) -> Unit,
    )

    private var window: Window? = null
    private var last: OverlayBar? = null
    private var expanded = false
    private var dragging = false
    private val main = Handler(Looper.getMainLooper())
    private val accessibility = app.getSystemService(AccessibilityManager::class.java)

    private val fold = Runnable {
        if (expanded && window != null) {
            expanded = false
            // It was solid a moment ago: fade from there.
            rebuild(settle = true)
        }
    }

    val shown get() = window != null

    fun show(bar: OverlayBar) {
        last = bar
        val old = window
        if (old == null) {
            attach(settle = false)
            return
        }
        old.fill(bar)
        // The height may have changed: keep it on the screen.
        val y = old.params.y
        if (!dragging) place(old)
        if (y != old.params.y) old.manager.updateViewLayout(old.view, old.params)
    }

    fun hide() {
        main.removeCallbacks(fold)
        expanded = false
        detach()
    }

    /** Turned, another theme or text size: built again, inside the screen as it is now. */
    override fun onConfigurationChanged(newConfig: Configuration) {
        main.post { if (window != null) rebuild(settle = false) }
    }

    @Deprecated("Deprecated in Java")
    override fun onLowMemory() = Unit

    private fun rebuild(settle: Boolean) {
        detach()
        attach(settle)
    }

    private fun attach(settle: Boolean) {
        val bar = last ?: return
        val new = build()
        new.fill(bar)
        place(new)
        try {
            new.manager.addView(new.view, new.params)
        } catch (e: RuntimeException) {
            // The permission went away this moment.
            Log.w(NdmApp.TAG, "could not show the tab", e)
            return
        }
        window = new
        app.registerComponentCallbacks(this)
        if (expanded) {
            foldLater()
        } else if (settle) {
            (new.view as TabView).apply {
                press()
                settle()
            }
        }
    }

    private fun detach() {
        val old = window ?: return
        window = null
        dragging = false
        app.unregisterComponentCallbacks(this)
        try {
            old.manager.removeViewImmediate(old.view)
        } catch (e: IllegalArgumentException) {
            Log.w(NdmApp.TAG, "the tab was gone already", e)
        }
    }

    /** Five seconds, or longer where the person asked Android for more time. */
    private fun foldLater() {
        main.removeCallbacks(fold)
        val ms = accessibility.getRecommendedTimeoutMillis(
            FOLD_MS,
            AccessibilityManager.FLAG_CONTENT_TEXT or AccessibilityManager.FLAG_CONTENT_CONTROLS,
        )
        main.postDelayed(fold, ms.toLong())
    }

    private fun used(action: Int) {
        when (action) {
            // Posted: the window must not go while it hands out this very event.
            MotionEvent.ACTION_OUTSIDE -> {
                main.removeCallbacks(fold)
                main.post(fold)
            }
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_HOVER_ENTER -> main.removeCallbacks(fold)
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_HOVER_EXIT -> foldLater()
        }
    }

    private fun windowContext(): Context {
        val base = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val display = app.getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY)
            app.createDisplayContext(display)
                .createWindowContext(WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY, null)
        } else {
            app
        }
        return ContextThemeWrapper(base, android.R.style.Theme_Material_NoActionBar)
    }

    private fun left() = prefs().getBoolean(LEFT, false)

    // Gravity.LEFT and RIGHT on purpose: a side of the screen, in every language.
    @SuppressLint("RtlHardcoded", "ClickableViewAccessibility")
    private fun build(): Window {
        val context = windowContext()
        val night = context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
        val dark = night == Configuration.UI_MODE_NIGHT_YES
        val colors = if (dark) DarkPalette else LightPalette
        val left = left()
        val params = WindowManager.LayoutParams(
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            // Not focusable: keys and every touch outside go to the app underneath.
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL,
            PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = Gravity.TOP or (if (left) Gravity.LEFT else Gravity.RIGHT)
            // The same origin whether the other app hides the system bars or not.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) isFitInsetsIgnoringVisibility = true
        }
        val manager = context.getSystemService(WindowManager::class.java)
        if (expanded) {
            params.flags = params.flags or WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH
            params.x = (8 * context.resources.displayMetrics.density).roundToInt()
            val card = CardView(
                context,
                colors,
                left,
                onUse = ::used,
                onOpen = onOpen,
                onMove = {
                    prefs().edit().putBoolean(LEFT, !left).apply()
                    main.post { if (window != null) rebuild(settle = false) }
                },
                onClose = { main.post { onClose() } },
            )
            return Window(manager, card, params, card::show)
        }
        val highContrast = Build.VERSION.SDK_INT >= 36 && accessibility.isHighContrastTextEnabled
        val tab = TabView(context, colors, dark, left, highContrast)
        val new = Window(manager, tab, params, tab::show)
        tab.setOnClickListener {
            main.post {
                if (window === new) {
                    expanded = true
                    rebuild(settle = false)
                }
            }
        }
        tab.setOnTouchListener(Drag(new, tab, ViewConfiguration.get(context).scaledTouchSlop))
        return new
    }

    /** How far down the window can move: the screen less bars, cutouts and itself. */
    private fun room(w: Window): Int {
        val unspecified = View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED)
        w.view.measure(unspecified, unspecified)
        val height = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val metrics = w.manager.currentWindowMetrics
            val insets = metrics.windowInsets.getInsetsIgnoringVisibility(
                WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout(),
            )
            metrics.bounds.height() - insets.top - insets.bottom
        } else {
            val metrics = w.view.resources.displayMetrics
            // Room for the status bar, which the height includes on Android 10.
            metrics.heightPixels - (48 * metrics.density).roundToInt()
        }
        return (height - w.view.measuredHeight).coerceAtLeast(0)
    }

    private fun prefs() = app.getSharedPreferences("app", Context.MODE_PRIVATE)

    /**
     * The tab's place is kept as a share of its room, so that it fits any screen. The card
     * starts where the tab is, or as near as its height allows.
     */
    private fun place(w: Window) {
        val room = room(w)
        val share = prefs().getFloat(HEIGHT, 0.35f).coerceIn(0f, 1f)
        w.params.y = if (w.view is TabView) {
            (share * room).roundToInt()
        } else {
            val tabRoom = room + w.view.measuredHeight - (52 * w.view.resources.displayMetrics.density).roundToInt()
            (share * tabRoom).roundToInt().coerceIn(0, room)
        }
    }

    private fun remember(w: Window) {
        val room = room(w)
        prefs().edit().putFloat(HEIGHT, if (room > 0) w.params.y.toFloat() / room else 0f).apply()
    }

    /**
     * A finger on the tab: a tap opens the card, a drag up or down moves it. A sideways
     * swipe is Android's and does nothing here.
     */
    private inner class Drag(private val w: Window, private val tab: TabView, private val slop: Int) :
        View.OnTouchListener {
        private var downX = 0f
        private var downY = 0f
        private var startY = 0
        private var sideways = false

        @SuppressLint("ClickableViewAccessibility")
        override fun onTouch(view: View, event: MotionEvent): Boolean {
            val dx = event.rawX - downX
            val dy = event.rawY - downY
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    downX = event.rawX
                    downY = event.rawY
                    startY = w.params.y
                    sideways = false
                    dragging = false
                    tab.press()
                }
                MotionEvent.ACTION_MOVE -> {
                    if (!dragging && !sideways) {
                        if (abs(dy) > slop && abs(dy) > abs(dx)) {
                            dragging = true
                        } else if (abs(dx) > slop) {
                            sideways = true
                        }
                    }
                    if (dragging && window === w) {
                        w.params.y = (startY + dy.roundToInt()).coerceIn(0, room(w))
                        w.manager.updateViewLayout(w.view, w.params)
                    }
                }
                MotionEvent.ACTION_UP -> {
                    tab.settle()
                    if (dragging) remember(w) else if (!sideways) view.performClick()
                    dragging = false
                }
                MotionEvent.ACTION_CANCEL -> {
                    tab.settle()
                    if (dragging) remember(w)
                    dragging = false
                }
            }
            return true
        }
    }

    private companion object {
        const val LEFT = "overlay-left"
        const val HEIGHT = "overlay-height"
        const val FOLD_MS = 5000
    }
}
