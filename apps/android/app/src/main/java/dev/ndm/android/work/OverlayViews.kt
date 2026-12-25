package dev.ndm.android.work

import android.animation.ValueAnimator
import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.LayerDrawable
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toArgb
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Palette
import dev.ndm.core.OverlayBar
import dev.ndm.core.OverlayItem
import kotlin.math.roundToInt

/** How see-through the tab is. Together, so that they are easy to change. */
private object OverlayLook {
    /** The tab's surface while nobody touches it. */
    const val SEE_THROUGH = 0.30f

    /** With a finger on it, the card, and with high-contrast text. */
    const val SOLID = 0.95f

    /** The lines are what there is to read: much stronger than the surface. */
    const val FILL = 0.85f
    const val TRACK = 0.35f

    /** A dark and a light edge, so that the tab shows on black, white and busy screens. */
    const val EDGE_DARK = 0.45f
    const val EDGE_LIGHT = 0.55f

    /** Around each line, against the theme's surface. */
    const val HALO = 0.60f

    /** From solid back to see-through. No time at all while animations are off. */
    const val SETTLE_MS = 200L
}

private fun Context.px(dp: Float) = dp * resources.displayMetrics.density

private fun Context.dp(dp: Int) = px(dp.toFloat()).roundToInt()

private fun Color.at(alpha: Float) = copy(alpha = alpha).toArgb()

/** What a screen reader says a tap does. */
private fun View.tapDoes(label: String) {
    accessibilityDelegate = object : View.AccessibilityDelegate() {
        override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
            super.onInitializeAccessibilityNodeInfo(host, info)
            info.addAction(AccessibilityNodeInfo.AccessibilityAction(AccessibilityNodeInfo.ACTION_CLICK, label))
        }
    }
}

/** The slim tab at the edge: one upright line per download, filling from the bottom. */
internal class TabView(
    context: Context,
    private val palette: Palette,
    private val dark: Boolean,
    private val onLeft: Boolean,
    highContrast: Boolean,
) : View(context) {
    private val rest = if (highContrast) OverlayLook.SOLID else OverlayLook.SEE_THROUGH
    private var surface = rest
    private var items = emptyList<OverlayItem>()
    private var more = false
    private var animator: ValueAnimator? = null

    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val shape = Path()
    private val rect = RectF()

    init {
        isClickable = true
        isFocusable = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
        tapDoes(t("overlay-show"))
    }

    fun show(bar: OverlayBar) {
        contentDescription = bar.summary
        val hasMore = bar.more > 0u
        if (bar.items == items && hasMore == more) return
        if (bar.items.size != items.size || hasMore != more) requestLayout()
        items = bar.items
        more = hasMore
        invalidate()
    }

    /** A finger is on it. */
    fun press() {
        animator?.cancel()
        surface = OverlayLook.SOLID
        invalidate()
    }

    /** The finger left, or the card folded back: see-through again. */
    fun settle() {
        animator?.cancel()
        animator = ValueAnimator.ofFloat(surface, rest).apply {
            duration = OverlayLook.SETTLE_MS
            addUpdateListener {
                surface = it.animatedValue as Float
                invalidate()
            }
            start()
        }
    }

    override fun onDetachedFromWindow() {
        animator?.cancel()
        super.onDetachedFromWindow()
    }

    /** 16 to 20 dp, by the number of lines. */
    private fun drawnWidth(): Int {
        val lines = items.size.coerceAtLeast(1)
        return context.dp((lines * 3 + (lines - 1) * 2 + 5).coerceIn(16, 20))
    }

    // A little more takes the finger than is drawn: 24 dp at most.
    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        setMeasuredDimension(drawnWidth() + context.dp(4), context.dp(if (more) 60 else 52))
    }

    override fun onDraw(canvas: Canvas) {
        val wide = drawnWidth().toFloat()
        val start = if (onLeft) 0f else width - wide
        drawSurface(canvas, start, wide)

        // Four are drawn thinner, to stay clear of the tab's edge.
        val full = items.size > 3
        val line = context.px(if (full) 2.5f else 3f)
        val gap = context.px(if (full) 1.5f else 2f)
        val top = context.px(9f)
        val bottom = height - context.px(if (more) 17f else 9f)
        var x = start + (wide - (items.size * line + (items.size - 1) * gap)) / 2
        for (item in items) {
            rect.set(x, top, x + line, bottom)
            halo(canvas, line / 2)
            paint.style = Paint.Style.FILL
            paint.color = palette.inkMuted.at(OverlayLook.TRACK)
            canvas.drawRoundRect(rect, line / 2, line / 2, paint)
            val length = bottom - top
            val done = item.permille
            if (done == null) {
                // Size unknown: a part in the middle, standing still.
                rect.set(x, top + length / 3, x + line, bottom - length / 3)
            } else {
                rect.set(x, bottom - length * done.toInt() / 1000, x + line, bottom)
            }
            paint.color = palette.accent.at(OverlayLook.FILL)
            canvas.drawRoundRect(rect, line / 2, line / 2, paint)
            x += line + gap
        }
        if (more) {
            val r = context.px(2f)
            val cx = start + wide / 2
            val cy = height - context.px(10f)
            rect.set(cx - r, cy - r, cx + r, cy + r)
            halo(canvas, r)
            paint.style = Paint.Style.FILL
            paint.color = palette.accent.at(OverlayLook.FILL)
            canvas.drawOval(rect, paint)
        }
    }

    /** Rounded on the inner side; the flush side runs off the view, its edge with it. */
    private fun drawSurface(canvas: Canvas, start: Float, wide: Float) {
        val radius = context.px(8f)
        val one = context.px(1f)
        val radii = if (onLeft) {
            floatArrayOf(0f, 0f, radius, radius, radius, radius, 0f, 0f)
        } else {
            floatArrayOf(radius, radius, 0f, 0f, 0f, 0f, radius, radius)
        }
        fun outline(inset: Float) {
            val from = if (onLeft) -2 * radius else start + inset
            val to = if (onLeft) start + wide - inset else width + 2 * radius
            rect.set(from, inset, to, height - inset)
            shape.reset()
            shape.addRoundRect(rect, radii, Path.Direction.CW)
        }
        outline(0f)
        paint.style = Paint.Style.FILL
        paint.color = palette.surface1.at(surface)
        canvas.drawPath(shape, paint)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = one
        outline(one / 2)
        paint.color = Color.Black.at(OverlayLook.EDGE_DARK)
        canvas.drawPath(shape, paint)
        outline(one * 1.5f)
        paint.color = Color.White.at(OverlayLook.EDGE_LIGHT)
        canvas.drawPath(shape, paint)
    }

    /** A thin contrasting rim around [rect], drawn before what goes inside it. */
    private fun halo(canvas: Canvas, radius: Float) {
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = context.px(1.5f)
        paint.color = (if (dark) Color.Black else Color.White).at(OverlayLook.HALO)
        canvas.drawRoundRect(rect, radius, radius, paint)
    }
}

/** A thin lying bar of the card. */
private class TrackView(context: Context, private val palette: Palette) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)

    var permille: UInt? = null
        set(value) {
            field = value
            invalidate()
        }

    override fun onDraw(canvas: Canvas) {
        val r = height / 2f
        paint.color = palette.surface2.toArgb()
        canvas.drawRoundRect(0f, 0f, width.toFloat(), height.toFloat(), r, r, paint)
        paint.color = palette.accent.toArgb()
        val done = permille
        val from = if (done == null) width / 3f else 0f
        val to = if (done == null) width * 2 / 3f else width * done.toInt() / 1000f
        canvas.drawRoundRect(from, 0f, to, height.toFloat(), r, r, paint)
    }
}

/**
 * The card a tap opens. [onUse] hears of every touch, one outside the card included:
 * [MotionEvent.ACTION_OUTSIDE] says where nothing but that there was one, and the app
 * below gets it all the same.
 */
internal class CardView(
    context: Context,
    private val palette: Palette,
    onLeft: Boolean,
    private val onUse: (Int) -> Unit,
    onOpen: () -> Unit,
    onMove: () -> Unit,
    onClose: () -> Unit,
) : LinearLayout(context) {
    private class Line(val box: View, val name: TextView, val bar: TrackView, val text: TextView)

    private val lines: List<Line>
    private val more = words(R.font.geist_regular, palette.inkMuted)
    private var shown: OverlayBar? = null

    init {
        orientation = LinearLayout.VERTICAL
        val edge = { color: Int ->
            GradientDrawable().apply {
                cornerRadius = context.px(16f)
                setStroke(context.dp(1), color)
            }
        }
        val outer = edge(Color.Black.at(OverlayLook.EDGE_DARK)).apply {
            setColor(palette.surface1.at(OverlayLook.SOLID))
        }
        background = LayerDrawable(arrayOf(outer, edge(Color.White.at(OverlayLook.EDGE_LIGHT)))).apply {
            val one = context.dp(1)
            setLayerInset(1, one, one, one, one)
        }

        val wide = context.dp(220)
        val header = LinearLayout(context).apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(context.dp(14), 0, context.dp(4), 0)
            val name = words(R.font.geist_medium, palette.inkMuted)
            name.text = context.getString(R.string.app_name)
            addView(name, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(
                button(
                    if (onLeft) R.drawable.ic_chevron_right else R.drawable.ic_chevron_left,
                    t(if (onLeft) "overlay-right" else "overlay-left"),
                    onMove,
                ),
                LinearLayout.LayoutParams(context.dp(48), context.dp(48)),
            )
            addView(button(R.drawable.ic_x, t("overlay-close"), onClose), LinearLayout.LayoutParams(context.dp(48), context.dp(48)))
        }
        addView(header, LinearLayout.LayoutParams(wide, LinearLayout.LayoutParams.WRAP_CONTENT))

        val body = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(context.dp(14), 0, context.dp(14), context.dp(12))
            isFocusable = true
            setOnClickListener { onOpen() }
            tapDoes(t("overlay-open"))
        }
        lines = List(4) {
            val name = words(R.font.geist_medium, palette.ink).apply { ellipsize = TextUtils.TruncateAt.MIDDLE }
            val bar = TrackView(context, palette).apply { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }
            val text = words(R.font.geist_regular, palette.inkMuted).apply { ellipsize = TextUtils.TruncateAt.END }
            val box = LinearLayout(context).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(0, context.dp(4), 0, context.dp(4))
                addView(name, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
                val space = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, context.dp(3))
                space.setMargins(0, context.dp(3), 0, context.dp(3))
                addView(bar, space)
                addView(text, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
            }
            body.addView(box, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
            Line(box, name, bar, text)
        }
        body.addView(more, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        addView(body, LinearLayout.LayoutParams(wide, LinearLayout.LayoutParams.WRAP_CONTENT))
    }

    fun show(bar: OverlayBar) {
        if (bar == shown) return
        shown = bar
        lines.forEachIndexed { i, line ->
            val item = bar.items.getOrNull(i)
            line.box.visibility = if (item == null) View.GONE else View.VISIBLE
            if (item != null) {
                line.name.text = item.name
                line.bar.permille = item.permille
                line.text.text = item.line
            }
        }
        more.text = bar.moreLine
        more.visibility = if (bar.moreLine.isEmpty()) View.GONE else View.VISIBLE
    }

    private fun words(font: Int, color: Color) = TextView(context).apply {
        typeface = context.resources.getFont(font)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
        setTextColor(color.toArgb())
        maxLines = 1
        fontFeatureSettings = "tnum"
    }

    private fun button(icon: Int, label: String, onClick: () -> Unit) = ImageView(context).apply {
        setImageResource(icon)
        imageTintList = ColorStateList.valueOf(palette.inkMuted.toArgb())
        val pad = context.dp(14)
        setPadding(pad, pad, pad, pad)
        contentDescription = label
        isFocusable = true
        setOnClickListener { onClick() }
    }

    override fun dispatchTouchEvent(event: MotionEvent): Boolean {
        onUse(event.actionMasked)
        return super.dispatchTouchEvent(event)
    }

    // A screen reader's finger moves over the card without touching it in this sense.
    override fun dispatchHoverEvent(event: MotionEvent): Boolean {
        onUse(event.actionMasked)
        return super.dispatchHoverEvent(event)
    }
}
