package dev.ndm.android.ui

import android.annotation.SuppressLint
import android.app.Activity
import android.content.Context
import android.graphics.drawable.GradientDrawable
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.TextUtils
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsBottomHeight
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.res.ResourcesCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import com.google.android.gms.ads.AdListener
import com.google.android.gms.ads.AdLoader
import com.google.android.gms.ads.AdRequest
import com.google.android.gms.ads.LoadAdError
import com.google.android.gms.ads.MobileAds
import com.google.android.gms.ads.RequestConfiguration
import com.google.android.gms.ads.nativead.MediaView
import com.google.android.gms.ads.nativead.NativeAd
import com.google.android.gms.ads.nativead.NativeAdView
import com.google.android.ump.ConsentInformation.PrivacyOptionsRequirementStatus
import com.google.android.ump.ConsentRequestParameters
import com.google.android.ump.UserMessagingPlatform
import dev.ndm.android.BuildConfig
import dev.ndm.android.NdmApp
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Palette
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.colors
import kotlin.concurrent.thread

/**
 * The app's ads: a bar at the bottom of the window, the same for all screens, and a card on the
 * page of a download. Sheets and the browser have none, and where the phone's web view cannot
 * keep the pages' storage apart from the ad library's, there is none while a page is kept (see
 * [Browser.holdsAds]).
 *
 * Google may personalise them, with the phone's advertising ID; where the law wants it, the
 * person is asked first. Google is told nothing about the downloads.
 */
object Ads {
    /** What the About card says of NDM. */
    const val ABOUT = "settings-source"

    private val main = Handler(Looper.getMainLooper())

    // All of this on the main thread.
    private var asked = false
    private var ready = false
    private var waiting: MutableList<() -> Unit>? = null

    /** Whether the ad library has, or is about to have, a web view of its own. */
    val running: Boolean get() = ready || waiting != null

    /** Gets one ad, or null if there is none. Whoever gets it destroys it. */
    fun load(activity: Activity, unit: String, onAd: (NativeAd?) -> Unit) = consented(activity) { allowed ->
        val context = activity.applicationContext
        if (allowed) start(context) { request(context, unit, onAd) } else onAd(null)
    }

    /** Whether the person must be able to change their answer about ads. */
    fun hasChoices(context: Context): Boolean =
        UserMessagingPlatform.getConsentInformation(context).privacyOptionsRequirementStatus ==
            PrivacyOptionsRequirementStatus.REQUIRED

    fun showChoices(activity: Activity) = update(activity) {
        UserMessagingPlatform.showPrivacyOptionsForm(activity) { e -> e?.let { note("choices: ${it.message}") } }
    }

    /** Asks for consent where the law wants it, then says whether ads are allowed. */
    private fun consented(activity: Activity, then: (Boolean) -> Unit) = update(activity) {
        // A page may have been opened since the ad was asked for.
        if (Browser.holdsAds) return@update then(false)
        UserMessagingPlatform.loadAndShowConsentFormIfRequired(activity) { e ->
            e?.let { note("consent form: ${it.message}") }
            then(UserMessagingPlatform.getConsentInformation(activity).canRequestAds())
        }
    }

    /** Whether consent is needed is looked up once in each run of the app. */
    private fun update(activity: Activity, then: () -> Unit) {
        fun next() {
            if (!activity.isFinishing && !activity.isDestroyed) then()
        }
        if (asked) return next()
        UserMessagingPlatform.getConsentInformation(activity).requestConsentInfoUpdate(
            activity,
            ConsentRequestParameters.Builder().build(),
            {
                asked = true
                next()
            },
            // An earlier answer may still allow ads.
            { e ->
                note("consent: ${e.message}")
                next()
            },
        )
    }

    private fun start(context: Context, then: () -> Unit) {
        if (ready) return then()
        waiting?.let {
            it += then
            return
        }
        waiting = mutableListOf(then)
        PageTraces.sharedInUse()
        thread(name = "ads") {
            // Ads use a web view too: not before the old one's traces are gone.
            PageTraces.wipe(context)
            MobileAds.setRequestConfiguration(
                RequestConfiguration.Builder()
                    .setMaxAdContentRating(RequestConfiguration.MAX_AD_CONTENT_RATING_G)
                    .build(),
            )
            MobileAds.initialize(context) {
                main.post {
                    note("ready")
                    ready = true
                    val all = waiting.orEmpty()
                    waiting = null
                    all.forEach { it() }
                }
            }
        }
    }

    // The permission it looks for is in the manifest.
    @SuppressLint("MissingPermission")
    private fun request(context: Context, unit: String, onAd: (NativeAd?) -> Unit) {
        if (Browser.holdsAds) return onAd(null)
        AdLoader.Builder(context, unit)
            .forNativeAd { onAd(it) }
            .withAdListener(object : AdListener() {
                override fun onAdFailedToLoad(e: LoadAdError) {
                    note("no ad: ${e.code} ${e.message}")
                    onAd(null)
                }
            })
            .build()
            .loadAd(AdRequest.Builder().build())
    }

    private fun note(text: String) {
        Log.i(NdmApp.TAG, "ads: $text")
    }
}

/** Another ad at the earliest after this long, and only when the person goes somewhere. */
private const val AD_LASTS_MS = 60_000L

class AdBarState {
    internal var ad by mutableStateOf<NativeAd?>(null)

    /**
     * Whether there is room for it. It is there from the start, so an ad that arrives moves
     * nothing under a finger; without an ad it goes, and is back at the earliest on the next
     * screen.
     */
    var open by mutableStateOf(true)
        internal set
    internal var since = 0L
    internal var loading = false
    internal var gone = false
}

/** One bar for as long as the window is there; [screen] is what is shown above it. */
@Composable
fun rememberAdBar(screen: Any): AdBarState {
    val bar = remember { AdBarState() }
    val activity = LocalActivity.current
    val held = Browser.holdsAds
    // Taken off the screen, the bar destroys what it showed.
    LaunchedEffect(held) { if (held) bar.ad = null }
    LifecycleResumeEffect(screen, held) {
        if (bar.ad != null) bar.open = true
        val now = SystemClock.elapsedRealtime()
        if (!held && activity != null && !bar.loading && (bar.ad == null || now - bar.since > AD_LASTS_MS)) {
            bar.loading = true
            Ads.load(activity, BuildConfig.AD_UNIT) { new ->
                bar.loading = false
                when {
                    // The old one stays until there is another.
                    new == null -> if (bar.ad == null) bar.open = false
                    bar.gone || Browser.holdsAds -> new.destroy()
                    else -> {
                        bar.ad = new
                        bar.since = SystemClock.elapsedRealtime()
                    }
                }
            }
        }
        onPauseOrDispose {}
    }
    DisposableEffect(Unit) {
        onDispose {
            bar.gone = true
            if (!bar.open) bar.ad?.destroy()
            bar.ad = null
        }
    }
    return bar
}

/** How high the bar is, without the system's own bar below it. */
@Composable
fun adBarHeight(): Dp = 64.dp * LocalDensity.current.fontScale.coerceIn(1f, 1.6f)

@Composable
fun AdBar(bar: AdBarState) {
    val c = colors
    Column(Modifier.fillMaxWidth().background(c.surface1)) {
        Box(Modifier.fillMaxWidth().height(1.dp).background(c.line))
        Box(
            Modifier
                .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal))
                .fillMaxWidth()
                .height(adBarHeight()),
        ) {
            bar.ad?.let { a ->
                key(a, c) {
                    AndroidView(
                        { adView(it, a, c) },
                        Modifier.fillMaxSize(),
                        // Under the browser nobody sees it, so it must not count as seen.
                        update = { it.visibility = if (Browser.shown) View.INVISIBLE else View.VISIBLE },
                    )
                }
                DisposableEffect(a) { onDispose { a.destroy() } }
            }
        }
        Spacer(Modifier.windowInsetsBottomHeight(WindowInsets.navigationBars))
    }
}

/**
 * The larger one, on the page of a download: a picture or a video too. Its room is there from
 * the start, as the bar's; without an ad it goes.
 */
@Composable
fun AdCard() {
    val activity = LocalActivity.current ?: return
    val held = Browser.holdsAds
    var ad by remember { mutableStateOf<NativeAd?>(null) }
    var open by remember { mutableStateOf(true) }
    DisposableEffect(held) {
        var gone = held
        if (held) {
            open = false
        } else {
            Ads.load(activity, BuildConfig.AD_UNIT_CARD) { new ->
                when {
                    new == null -> if (!gone) open = false
                    gone || Browser.holdsAds -> new.destroy()
                    else -> ad = new
                }
            }
        }
        onDispose {
            gone = true
            ad?.destroy()
            ad = null
        }
    }
    if (!open) return
    val c = colors
    val shape = RoundedCornerShape(Radius.lg)
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        val picture = maxWidth * 9 / 16
        // The words and the button below it grow with the person's text size.
        val height = picture + 132.dp * LocalDensity.current.fontScale.coerceIn(1f, 1.6f)
        Box(Modifier.fillMaxWidth().height(height).clip(shape).background(c.surface1).border(1.dp, c.line, shape)) {
            ad?.let { a ->
                key(a, c) {
                    AndroidView(
                        { cardView(it, a, c, picture) },
                        Modifier.fillMaxSize(),
                        update = { it.visibility = if (Browser.shown) View.INVISIBLE else View.VISIBLE },
                    )
                }
            }
        }
    }
}

private const val WRAP = LinearLayout.LayoutParams.WRAP_CONTENT
private const val MATCH = LinearLayout.LayoutParams.MATCH_PARENT

/** What both ads consist of. An ad must be made of views, which report what was seen and pressed. */
private class AdParts(val context: Context, val ad: NativeAd, val c: Palette) {
    fun dp(n: Int) = (n * context.resources.displayMetrics.density).toInt()

    fun shape(fill: Int, radius: Float, line: Int? = null) = GradientDrawable().apply {
        setColor(fill)
        cornerRadius = radius * context.resources.displayMetrics.density
        line?.let { setStroke(dp(1), it) }
    }

    fun text(value: String?, sp: Float, color: Int, font: Int) = TextView(context).apply {
        text = value
        setTextSize(TypedValue.COMPLEX_UNIT_SP, sp)
        setTextColor(color)
        typeface = ResourcesCompat.getFont(context, font)
        maxLines = 1
        ellipsize = TextUtils.TruncateAt.END
        includeFontPadding = false
        if (value.isNullOrBlank()) visibility = View.GONE
    }

    val icon = ImageView(context).apply {
        setImageDrawable(ad.icon?.drawable)
        clipToOutline = true
        background = shape(c.surface2.toArgb(), 10f)
        if (ad.icon?.drawable == null) visibility = View.GONE
    }
    val headline = text(ad.headline, 14f, c.ink.toArgb(), R.font.geist_semibold)
    val body = text(ad.body, 12f, c.inkMuted.toArgb(), R.font.geist_regular)
    val badge = text(t("ad-label"), 11f, c.inkMuted.toArgb(), R.font.geist_medium).apply {
        background = shape(c.surface2.toArgb(), 4f)
        setPadding(dp(5), dp(2), dp(5), dp(2))
    }
    val button = text(ad.callToAction, 13f, c.ink.toArgb(), R.font.geist_medium).apply {
        background = shape(c.surface1.toArgb(), Radius.sm.value, c.lineStrong.toArgb())
        gravity = Gravity.CENTER
        setPadding(dp(12), dp(8), dp(12), dp(8))
    }

    /** The headline, and below it the badge and the text. */
    fun words() = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        addView(headline)
        val second = LinearLayout(context).apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(badge, LinearLayout.LayoutParams(WRAP, WRAP).apply { marginEnd = dp(6) })
            addView(body, LinearLayout.LayoutParams(0, WRAP, 1f))
        }
        addView(second, LinearLayout.LayoutParams(MATCH, WRAP).apply { topMargin = dp(6) })
    }

    fun view(content: View, media: MediaView? = null) = NativeAdView(context).apply {
        addView(content)
        headlineView = headline
        bodyView = body
        iconView = icon
        callToActionView = button
        mediaView = media
        setNativeAd(ad)
    }
}

private fun adView(context: Context, ad: NativeAd, c: Palette): NativeAdView = AdParts(context, ad, c).run {
    button.maxWidth = dp(120)
    val line = LinearLayout(context).apply {
        gravity = Gravity.CENTER_VERTICAL
        // Google draws its "why this ad" mark in the upper right corner.
        setPadding(dp(16), dp(8), dp(24), dp(8))
        addView(icon, LinearLayout.LayoutParams(dp(40), dp(40)).apply { marginEnd = dp(12) })
        addView(words(), LinearLayout.LayoutParams(0, WRAP, 1f))
        addView(button, LinearLayout.LayoutParams(WRAP, WRAP).apply { marginStart = dp(12) })
    }
    view(line)
}

private fun cardView(context: Context, ad: NativeAd, c: Palette, picture: Dp): NativeAdView = AdParts(context, ad, c).run {
    val media = MediaView(context).apply { setImageScaleType(ImageView.ScaleType.FIT_CENTER) }
    val line = LinearLayout(context).apply {
        gravity = Gravity.CENTER_VERTICAL
        addView(icon, LinearLayout.LayoutParams(dp(40), dp(40)).apply { marginEnd = dp(12) })
        addView(words(), LinearLayout.LayoutParams(0, WRAP, 1f))
    }
    val all = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        addView(media, LinearLayout.LayoutParams(MATCH, dp(picture.value.toInt())))
        addView(line, LinearLayout.LayoutParams(MATCH, 0, 1f).apply { setMargins(dp(16), dp(12), dp(16), dp(8)) })
        addView(button, LinearLayout.LayoutParams(MATCH, WRAP).apply { setMargins(dp(16), 0, dp(16), dp(16)) })
    }
    view(all, media)
}
