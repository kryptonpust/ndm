package dev.ndm.android.ui

import android.annotation.SuppressLint
import android.app.Application
import android.content.Context
import android.content.MutableContextWrapper
import android.graphics.Bitmap
import android.net.http.SslError
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.webkit.ConsoleMessage
import android.webkit.JsPromptResult
import android.webkit.JsResult
import android.webkit.RenderProcessGoneDetail
import android.webkit.SslErrorHandler
import android.webkit.URLUtil
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.InterceptPlatformTextInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.compose.ui.window.SecureFlagPolicy
import androidx.core.view.WindowCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import dev.ndm.core.textWith
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.net.URLDecoder
import java.nio.file.FileVisitResult
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.SimpleFileVisitor
import java.nio.file.attribute.BasicFileAttributes
import kotlin.concurrent.thread
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** A download the page started: the link and what its site needs to give it out. */
data class PageDownload(
    val url: String,
    val fileName: String?,
    val type: String?,
    val cookies: String?,
    val userAgent: String,
    val referer: String?,
)

/** What a page shows right now. */
data class PageContent(val url: String, val html: String, val userAgent: String, val cookies: String?)

/** The most of a page that is read, in characters. */
private const val MAX_HTML = 8 shl 20

private const val READ_PAGE = "((document.documentElement || {}).outerHTML || '').substring(0, $MAX_HTML)"

private const val PAUSE_MEDIA = "document.querySelectorAll('video,audio').forEach(function (e) { e.pause() })"

/** The most of a script's question that is shown. */
private const val MAX_MESSAGE = 2000

private const val ERASE_WAIT_MS = 5_000L
private const val MAX_SITES = 100

/** A redirect back to what was just taken to `https` within this is a site without it. */
private const val LOOP_MS = 10_000L

internal fun sendsBack(last: String?, lastAt: Long, safe: String, now: Long, byPerson: Boolean): Boolean =
    !byPerson && safe == last && now - lastAt < LOOP_MS

private const val MAX_VIDEOS = 30
private const val MAX_ADDRESS = 4096

/**
 * One line per player on the page: its element, the type it names, its length in seconds (0:
 * not known), whether it runs muted in a loop as ads and previews do, and its address.
 */
private const val READ_PLAYERS = """(function () {
  var out = [];
  document.querySelectorAll('video, audio, source').forEach(function (e) {
    var p = e.tagName === 'SOURCE' && e.parentNode ? e.parentNode : e;
    var facts = [p.tagName, e.getAttribute('type') || '', isFinite(p.duration) ? Math.floor(p.duration) : 0, p.muted && p.loop ? 1 : 0];
    [e.currentSrc, e.src].forEach(function (u) {
      if (u && out.length < 100) out.push(facts.concat(u).join('\t'));
    });
  });
  return out.join('\n');
})()"""

/** What web pages leave on the phone. The page view keeps none of it. */
object PageTraces {
    private var done = false

    /**
     * Deletes what an earlier run left behind, a crashed or killed one too. Once per run of
     * the app, off the main thread, before the first web view; later calls only wait for it.
     */
    @Synchronized
    fun wipe(context: Context) {
        if (done) return
        wipeFolders(context.dataDir, context.cacheDir)
        forgetVisits(context)
        done = true
    }

    // Not the lock of [wipe]: that one is held for as long as deleting takes.
    private val journals = Any()
    private var sharedUses = 0

    /** The web view's default storage, which pages and the ad library may share, is about to be used. */
    fun sharedInUse() {
        synchronized(journals) { sharedUses++ }
    }

    /**
     * After a page is closed, for the folders that held its storage. Nothing in the web view
     * clears their journals, and they name the sites. They are written a little later too, so
     * this looks more than once. [shared]: the folders are the default ones, which are left
     * alone from the moment they are used again.
     */
    fun blankLater(folders: List<File>, shared: Boolean) {
        val then = synchronized(journals) { sharedUses }
        thread(name = "page-journals", isDaemon = true) {
            for (wait in longArrayOf(500, 5_000, 30_000)) {
                Thread.sleep(wait)
                synchronized(journals) {
                    if (shared && sharedUses != then) return@thread
                    blankJournals(folders)
                }
            }
        }
    }
}

/**
 * Overwrites the journals with zeros. They stay in place, as the web view still has them open;
 * it reads them only when it starts, and by then [wipeFolders] has deleted them.
 */
internal fun blankJournals(folders: List<File>) {
    for (file in folders.flatMap { root -> root.walk().filter { it.extension == "log" && it.isFile } }) {
        try {
            RandomAccessFile(file, "rw").use { journal ->
                val zeros = ByteArray(64 shl 10)
                var left = journal.length()
                while (left > 0) {
                    val n = minOf(left, zeros.size.toLong()).toInt()
                    journal.write(zeros, 0, n)
                    left -= n
                }
            }
        } catch (_: IOException) {
            // Gone meanwhile.
        }
    }
}

/** The default storage, or each page's own, among the web view's folders in [data]. */
internal fun profileFolders(data: File, own: Boolean): List<File> =
    data.listFiles { file -> isWebData(file.name) }.orEmpty()
        .flatMap { root -> root.listFiles { file -> file.isDirectory }.orEmpty().asList() }
        .filter { if (own) it.name.startsWith("Profile ") else it.name == "Default" }

/** The web view's own folders, in the app's data folder and in its cache. */
internal fun isWebData(name: String): Boolean = name == "app_webview" || name.startsWith("app_webview_")

// Chromium's code says `webview`; phones also show `WebView`, and old versions used the long name.
internal fun isWebCache(name: String): Boolean =
    name.equals("webview", ignoreCase = true) || name.startsWith("webview_") || name == "org.chromium.android_webview"

internal fun wipeFolders(data: File, cache: File) {
    data.listFiles { file -> isWebData(file.name) }?.forEach(::delete)
    cache.listFiles { file -> isWebCache(file.name) }?.forEach(::delete)
}

/** A folder and what is in it. A link is removed itself; what it points to is left alone. */
private fun delete(root: File) {
    val visitor = object : SimpleFileVisitor<Path>() {
        override fun visitFile(file: Path, attrs: BasicFileAttributes): FileVisitResult {
            file.toFile().delete()
            return FileVisitResult.CONTINUE
        }

        override fun visitFileFailed(file: Path, exc: IOException): FileVisitResult = FileVisitResult.CONTINUE

        override fun postVisitDirectory(dir: Path, exc: IOException?): FileVisitResult {
            dir.toFile().delete()
            return FileVisitResult.CONTINUE
        }
    }
    // Does not follow links.
    Files.walkFileTree(root.toPath(), visitor)
}

/** A web view whose typing the keyboard does not learn from. */
@SuppressLint("ViewConstructor")
private class PrivateWebView(context: Context) : WebView(context) {
    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? =
        super.onCreateInputConnection(outAttrs).also {
            outAttrs.imeOptions = outAttrs.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        }
}

/** Why there is a message where the page should be. [url] is what to try again. */
internal sealed interface Problem {
    val url: String

    data class Insecure(override val url: String) : Problem

    data class Failed(override val url: String) : Problem

    /** The process that draws pages stopped. */
    data class Gone(override val url: String) : Problem
}

/**
 * The browser over the whole screen. The page is [Browser]'s and stays when this goes; [onHide]
 * puts it away without closing it.
 */
@Composable
fun PageView(onHide: () -> Unit) {
    val page = Browser.page ?: return
    // From Android 13 the recent apps are dealt with by [NoRecents], and screenshots keep working.
    val secure = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) SecureFlagPolicy.Inherit else SecureFlagPolicy.SecureOn
    val properties = DialogProperties(securePolicy = secure, usePlatformDefaultWidth = false, decorFitsSystemWindows = false)
    val name = t("browser-label")
    Dialog(onHide, properties) {
        val c = colors
        val view = LocalView.current
        val light = c.surface1.luminance() > 0.5f
        // The dialog has a window of its own: its bar icons must be readable too.
        SideEffect {
            val window = (view.parent as? DialogWindowProvider)?.window ?: return@SideEffect
            WindowCompat.getInsetsController(window, view).apply {
                isAppearanceLightStatusBars = light
                isAppearanceLightNavigationBars = light
            }
        }
        // Not saved: nothing about pages goes into the instance state.
        var editing by remember(page) { mutableStateOf(page.blank) }
        BackHandler {
            // A page cannot hold on to Back with its questions.
            if (page.asking != null) {
                page.hush()
                return@BackHandler
            }
            when {
                editing && !page.blank -> editing = false
                !page.back() -> onHide()
            }
        }
        Column(
            Modifier.fillMaxSize().background(c.surface1).windowInsetsPadding(WindowInsets.safeDrawing)
                .semantics { paneTitle = name },
        ) {
            TopBar(page, editing, { editing = it }, onHide)
            Box(Modifier.fillMaxWidth().height(2.dp)) {
                if (page.loading) {
                    LinearProgressIndicator(
                        progress = { page.progress / 100f },
                        Modifier.fillMaxSize(),
                        color = c.accent,
                        trackColor = c.surface2,
                        drawStopIndicator = {},
                    )
                }
            }
            Box(Modifier.weight(1f).fillMaxWidth()) {
                page.web?.let { web ->
                    key(web) {
                        AndroidView(
                            {
                                (web.parent as? ViewGroup)?.removeView(web)
                                web
                            },
                            Modifier.fillMaxSize(),
                            // Hidden under a message, so that it takes no touches and is not read out.
                            update = { it.visibility = if (page.problem == null && !page.blank) View.VISIBLE else View.INVISIBLE },
                        )
                        // Or the view would keep the window it was in, and with it the activity.
                        DisposableEffect(Unit) { onDispose { (web.parent as? ViewGroup)?.removeView(web) } }
                    }
                }
                if (page.blank) StartPage()
                page.problem?.let { ProblemMessage(it, page) }
                // Over the page only: the bar above stays in reach.
                page.asking?.let { key(it) { Ask(it, page) } }
            }
            if (!page.blank) {
                VideoButton(page)
                ListButton(page)
            }
        }
        if (page.picking && page.problem == null) VideoList(page)
    }
}

/** While [on], no picture of the window is kept for the list of recent apps. */
@Composable
fun NoRecents(on: Boolean) {
    val activity = LocalActivity.current
    DisposableEffect(activity, on) {
        val window = activity?.window
        var secured = false
        if (on && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            activity?.setRecentsScreenshotEnabled(false)
        } else if (on && window != null && window.attributes.flags and WindowManager.LayoutParams.FLAG_SECURE == 0) {
            window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
            secured = true
        }
        onDispose {
            if (on && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) activity?.setRecentsScreenshotEnabled(true)
            if (secured) window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
    }
}

@Composable
private fun StartPage() {
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(Space.x8),
        Arrangement.spacedBy(Space.x4, Alignment.CenterVertically),
        Alignment.CenterHorizontally,
    ) {
        Glyph(R.drawable.ic_globe, colors.inkMuted, 32.dp)
        Text(t("browser-start"), color = colors.inkMuted, style = Type.body, textAlign = TextAlign.Center)
    }
}

/** There when the page plays something that can be taken. */
@Composable
private fun VideoButton(page: Page) {
    val n = page.videos.size
    if (n == 0 || page.problem != null) return
    NdmButton(
        if (mainVideo(page.videos) != null) t("page-video-found") else textWith("page-video-many", mapOf("n" to n.toString())),
        Modifier.fillMaxWidth().padding(start = Space.x4, end = Space.x4, top = Space.x2),
        icon = R.drawable.ic_film,
        look = Look.Primary,
        onClick = page::openVideos,
    )
    // On a line of its own, so that it takes no width from the button.
    VideoRights(Modifier.fillMaxWidth().padding(start = Space.x4, end = Space.x4, top = Space.x1), TextAlign.Center)
}

@Composable
private fun VideoRights(modifier: Modifier, align: TextAlign = TextAlign.Start) {
    Text(t("page-video-rights"), modifier, color = colors.inkMuted, style = Type.secondary, textAlign = align)
}

@Composable
private fun VideoRow(video: Video, page: Page, main: Boolean) {
    val c = colors
    val shape = RoundedCornerShape(Radius.sm)
    Column(
        Modifier
            .fillMaxWidth()
            .then(if (main) Modifier.clip(shape).background(c.surface2) else Modifier)
            .clickable(role = Role.Button) { page.pick(video) }
            .heightIn(min = 56.dp)
            .padding(horizontal = if (main) Space.x4 else 0.dp, vertical = if (main) Space.x4 else Space.x2),
        Arrangement.Center,
    ) {
        FileName(videoName(video.url, page.title, main), maxLines = 2)
        val what = when {
            main -> t("page-video-main")
            video.kind == VideoKind.FILE -> hostName(video.url)
            else -> t("page-video-stream")
        }
        Text(
            if (video.seconds > 0) "$what \u00b7 ${lengthText(video.seconds)}" else what,
            color = if (main) c.accent else c.inkMuted,
            style = Type.secondary,
        )
    }
}

@Composable
private fun VideoList(page: Page) {
    val c = colors
    AlertDialog(
        onDismissRequest = { page.picking = false },
        shape = RoundedCornerShape(Radius.lg),
        containerColor = c.surface1,
        title = { Text(t("page-video-pick"), color = c.ink, style = Type.title) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                VideoRights(Modifier.padding(bottom = Space.x2))
                val best = mainVideo(page.videos)
                if (best != null) {
                    VideoRow(best, page, main = true)
                    if (page.videos.size > 1) {
                        Text(
                            t("page-video-others"),
                            Modifier.padding(top = Space.x4, bottom = Space.x1),
                            color = c.inkMuted,
                            style = Type.secondary,
                        )
                    }
                }
                for (video in likelyFirst(page.videos)) if (video !== best) VideoRow(video, page, main = false)
            }
        },
        confirmButton = { NdmButton(t("nav-close"), onClick = { page.picking = false }) },
    )
}

@Composable
private fun TopBar(page: Page, editing: Boolean, onEditing: (Boolean) -> Unit, onHide: () -> Unit) {
    val c = colors
    Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp).heightIn(min = 64.dp), verticalAlignment = Alignment.CenterVertically) {
        // Keeps the page; the cross at the other end closes it.
        IconAction(R.drawable.ic_chevron_down, t("browser-back"), c.ink, onClick = onHide)
        if (editing) {
            AddressField(
                if (page.blank) "" else page.problem?.url ?: page.address,
                Modifier.weight(1f).padding(horizontal = Space.x1),
                onLeave = { if (!page.blank) onEditing(false) },
            ) { if (Browser.enter(it)) onEditing(false) }
        } else {
            Address(page, Modifier.weight(1f)) { onEditing(true) }
            IconAction(R.drawable.ic_rotate_cw, t("page-reload"), c.ink, enabled = !page.loading, onClick = page::reload)
        }
        IconAction(R.drawable.ic_x, t("browser-close"), c.ink, onClick = Browser::close)
    }
}

/** Where the page is. A tap turns it into the field. */
@Composable
private fun Address(page: Page, modifier: Modifier, onEdit: () -> Unit) {
    val c = colors
    // A message is about its own address, not about the page under it.
    val address = page.problem?.url ?: page.address
    val secure = address.startsWith("https://", ignoreCase = true)
    val scheme = if (secure) "https://" else "http://"
    // The shield only for a page that did arrive that way.
    val shield = secure && page.shows && page.problem == null
    val host = hostShown(address)
    Column(
        modifier
            .clip(RoundedCornerShape(Radius.sm))
            .clickable(onClickLabel = t("browser-address"), role = Role.Button, onClick = onEdit)
            .heightIn(min = 48.dp)
            .padding(horizontal = Space.x2),
        Arrangement.Center,
    ) {
        // The scheme is shown and read out: it says whether the connection is safe.
        Row(
            Modifier.clearAndSetSemantics { contentDescription = scheme + host },
            Arrangement.spacedBy(Space.x1),
            Alignment.CenterVertically,
        ) {
            if (shield) Glyph(R.drawable.ic_shield, c.inkMuted, 14.dp)
            // An address reads left to right in every language.
            CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Ltr) {
                Row {
                    Text(scheme, color = if (secure) c.inkMuted else c.warn, style = Type.heading, maxLines = 1)
                    // The end of a host says whose it is, so that stays.
                    Text(host, color = c.ink, style = Type.heading, maxLines = 1, softWrap = false, overflow = TextOverflow.StartEllipsis)
                }
            }
        }
        Text(t("page-private"), color = c.inkMuted, style = Type.secondary)
    }
}

/**
 * The address and search field, with the whole of [start] selected. What is typed lives only
 * here, and the keyboard is asked not to learn it.
 */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun AddressField(start: String, modifier: Modifier, onLeave: () -> Unit, onGo: (String) -> Unit) {
    val c = colors
    var value by remember { mutableStateOf(TextFieldValue(start, TextRange(0, start.length))) }
    val focus = remember { FocusRequester() }
    var focused by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { focus.requestFocus() }
    val hint = t("browser-address")
    Unlearned {
        BasicTextField(
            value,
            { value = it },
            modifier.focusRequester(focus).onFocusChanged {
                if (focused && !it.isFocused) onLeave()
                focused = it.isFocused
            },
            textStyle = Type.body.copy(color = c.ink, textDirection = TextDirection.ContentOrLtr),
            singleLine = true,
            keyboardOptions = KeyboardOptions(
                KeyboardCapitalization.None,
                autoCorrectEnabled = false,
                keyboardType = KeyboardType.Uri,
                imeAction = ImeAction.Go,
            ),
            keyboardActions = KeyboardActions(onGo = { onGo(value.text) }),
            cursorBrush = SolidColor(c.accent),
            decorationBox = { field ->
                Box(
                    Modifier.clip(RoundedCornerShape(Radius.md)).background(c.surface2).heightIn(min = 48.dp)
                        .padding(horizontal = 12.dp, vertical = Space.x2),
                    Alignment.CenterStart,
                ) {
                    if (value.text.isEmpty()) {
                        Text(hint, color = c.inkMuted, style = Type.body, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                    field()
                }
            },
        )
    }
}

/** Asks the keyboard not to learn what is typed in [content]. */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun Unlearned(content: @Composable () -> Unit) {
    InterceptPlatformTextInput(
        { request, next ->
            next.startInputMethod { info ->
                request.createInputConnection(info).also {
                    info.imeOptions = info.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
                }
            }
        },
        content,
    )
}

/** What a page's script asks, with the site that asks it named. */
@Composable
private fun Ask(ask: JsAsk, page: Page) {
    val c = colors
    var answer by remember { mutableStateOf(ask.answer.orEmpty()) }
    val leaving = ask.kind == JsAsk.Kind.LEAVE
    Box(
        Modifier.fillMaxSize().background(c.ink.copy(alpha = 0.4f))
            // Nothing under it can be touched.
            .pointerInput(Unit) { detectTapGestures { } }
            .padding(Space.x6),
        Alignment.Center,
    ) {
        Card {
            Text(
                if (leaving) t("browser-leave-title") else textWith("browser-says", mapOf("site" to ask.host)),
                Modifier.semantics { heading() },
                c.ink,
                style = Type.heading,
            )
            val text = if (leaving) textWith("browser-leave-text", mapOf("site" to ask.host)) else ask.message
            Column(Modifier.padding(vertical = Space.x4).heightIn(max = 200.dp).verticalScroll(rememberScrollState())) {
                Text(text, color = c.ink, style = Type.body)
            }
            if (ask.kind == JsAsk.Kind.PROMPT) {
                Unlearned {
                    OutlinedTextField(
                        answer,
                        { answer = it },
                        Modifier.fillMaxWidth().padding(bottom = Space.x4),
                        textStyle = Type.body,
                        singleLine = true,
                        keyboardOptions = KeyboardOptions(autoCorrectEnabled = false),
                        colors = fieldColors(),
                    )
                }
            }
            Row(Modifier.fillMaxWidth(), Arrangement.spacedBy(Space.x2, Alignment.End)) {
                if (ask.kind != JsAsk.Kind.ALERT) {
                    NdmButton(t(if (leaving) "browser-stay" else "browser-cancel"), onClick = { page.answer(false) })
                }
                NdmButton(t(if (leaving) "browser-leave" else "browser-ok"), look = Look.Primary) { page.answer(true, answer) }
            }
        }
    }
}

@Composable
private fun ProblemMessage(problem: Problem, page: Page) {
    val c = colors
    Column(
        Modifier.fillMaxSize().background(c.surface1).verticalScroll(rememberScrollState()).padding(Space.x8),
        Arrangement.spacedBy(Space.x4, Alignment.CenterVertically),
        Alignment.CenterHorizontally,
    ) {
        val insecure = problem is Problem.Insecure
        Glyph(R.drawable.ic_circle_alert, c.danger, 32.dp)
        Text(
            t(if (insecure) "page-insecure" else "page-load-failed"),
            Modifier.semantics { liveRegion = LiveRegionMode.Polite },
            c.ink,
            style = Type.body,
            textAlign = TextAlign.Center,
        )
        if (insecure) {
            // Back to the page before this one, if there is one.
            if (page.shows) NdmButton(t("nav-back"), look = Look.Primary, onClick = { page.back() })
            NdmButton(t("browser-close"), onClick = Browser::close)
        } else {
            NdmButton(t("action-try-again"), icon = R.drawable.ic_rotate_cw, look = Look.Primary, onClick = page::reload)
            // What was typed looked like an address, and may have been meant as words.
            page.wordsFor(problem.url)?.takeIf { problem is Problem.Failed }?.let { words ->
                NdmButton(t("browser-search-for"), icon = R.drawable.ic_search) { page.go(Browser.search.address(words)) }
            }
        }
    }
}

@Composable
private fun ListButton(page: Page) {
    NdmButton(
        t("page-list"),
        Modifier.fillMaxWidth().padding(horizontal = Space.x4, vertical = Space.x2),
        // One main button at a time.
        look = if (page.videos.isEmpty()) Look.Primary else Look.Plain,
        enabled = page.shows && page.problem == null && !page.reading,
        onClick = page::read,
    )
}

/** A question a page's script waits on. */
internal class JsAsk(
    val kind: Kind,
    val host: String,
    val message: String,
    /** What a prompt starts with. */
    val answer: String?,
    val result: JsResult,
) {
    enum class Kind { ALERT, CONFIRM, PROMPT, LEAVE }
}

/**
 * The web view and what is known about it. It lives on while nothing shows it; all of this on the
 * main thread.
 */
internal class Page(
    private val app: Context,
    private val download: (PageDownload) -> Unit,
    private val stream: (PageDownload) -> Unit,
    private val list: (PageContent) -> Unit,
    private val say: (String) -> Unit,
) {
    /** What the view is made in: the activity while it is shown, else the app. */
    val host = MutableContextWrapper(app)
    private val scope = MainScope()

    var web by mutableStateOf<WebView?>(null)
        private set

    /** Nothing was asked for yet: the start page. */
    var blank by mutableStateOf(true)
        private set

    /** The address of the last page that arrived, never of one still on its way. */
    var address by mutableStateOf("")
        private set

    /** A page has arrived in this view. */
    var shows by mutableStateOf(false)
        private set
    var problem by mutableStateOf<Problem?>(null)
        private set
    var progress by mutableIntStateOf(0)
        private set
    var loading by mutableStateOf(false)
        private set
    var reading by mutableStateOf(false)
        private set

    /** What the page that is shown plays, newest last. */
    var videos by mutableStateOf(emptyList<Video>())
        private set
    var picking by mutableStateOf(false)
    var title by mutableStateOf<String?>(null)
        private set
    var asking by mutableStateOf<JsAsk?>(null)
        private set

    private val store by lazy { PageStore(app.applicationContext as Application) }

    /** The sites this page was on, for the erasing where the web view cannot do all of it. */
    private val sites = mutableSetOf<String>()

    /** The last address that was taken to the protected connection, and when. */
    private var upgraded: String? = null
    private var upgradedAt = 0L

    /** The person pressed Back over a question: this page asks no more. */
    private var hushed = false

    /** What was typed without a scheme, and the address it was taken for. */
    private var typed: Pair<String, String>? = null

    /** Not looked at: a view that is still being made starts paused. */
    private var paused = false
    private var starting: Job? = null

    /** Goes up with every new page: what was found for an earlier one is dropped. */
    @Volatile
    private var visit = 0
    private val main = Handler(Looper.getMainLooper())

    private fun forgetVideos() {
        visit++
        videos = emptyList()
        picking = false
    }

    private fun found(video: Video) {
        // Nothing from YouTube is ever offered.
        if (isYouTube(address) || isYouTube(target) || isYouTube(video.url)) return
        videos = addVideo(videos, video)
    }

    /** Players name videos that their addresses do not give away. */
    fun findVideos() {
        val view = web ?: return
        val at = visit
        view.evaluateJavascript(READ_PLAYERS) { result ->
            if (at != visit || view !== web) return@evaluateJavascript
            var streamed = 0
            for (line in decodeJsString(result).orEmpty().lineSequence().take(100)) {
                val parts = line.split('\t', limit = 5)
                if (parts.size < 5 || parts[4].length > MAX_ADDRESS) continue
                val (tag, type, length, loops, url) = parts
                val seconds = length.toIntOrNull() ?: 0
                // A player that puts pieces together does not say where they come from.
                if (url.startsWith("blob:") && loops != "1") streamed = maxOf(streamed, seconds)
                val kind = sourceKind(url, tag, type) ?: continue
                if (isPageItself(url, address, seconds)) continue
                found(Video(url, kind, referer(address), seconds, loops == "1"))
            }
            videos = withLength(videos, streamed)
        }
    }

    /** The page as it is now, for the list of its files. */
    fun read() {
        val view = web ?: return
        findVideos()
        reading = true
        view.evaluateJavascript(READ_PAGE) { result ->
            val at = address
            val agent = web?.settings?.userAgentString
            scope.launch {
                // Cut again: the page can change what its own script does.
                val html = withContext(Dispatchers.Default) { decodeJsString(result)?.take(MAX_HTML) }
                reading = false
                if (!html.isNullOrEmpty() && agent != null) {
                    list(PageContent(at, html, agent, store.cookies.getCookie(at)))
                } else {
                    say(t("page-load-failed"))
                }
            }
        }
    }

    fun openVideos() {
        val only = videos.singleOrNull()
        findVideos()
        if (only != null) pick(only) else picking = true
    }

    fun pick(video: Video) {
        picking = false
        val agent = web?.settings?.userAgentString ?: return
        if (!first(video.url)) return
        val name = videoName(video.url, title, video == mainVideo(videos))
        val found = PageDownload(
            video.url,
            // A name without an ending says less than what the server will say.
            name.takeIf { video.kind != VideoKind.FILE || videoKind(video.url) != null },
            null,
            store.cookies.getCookie(video.url),
            agent,
            video.referer,
        )
        when (video.kind) {
            VideoKind.FILE -> download(found)
            VideoKind.HLS, VideoKind.DASH -> stream(found)
        }
    }

    /** Where the view is going. */
    private var target = ""
    private var taken: String? = null
    private var takenAt = 0L

    /** A view was made, so there may be something to wipe. */
    private var used = false

    /** Goes to [url], an address of the web. The view is made with the first one. */
    fun go(url: String, words: String? = null) {
        typed = words?.let { it to url }
        dropAsk()
        blank = false
        problem = null
        if (!shows) address = url
        target = url
        upgraded = null
        // While it is being made, [start] loads where it was told last, once nothing old is left.
        if (web == null || starting?.isActive == true) start() else load(url)
    }

    fun wordsFor(url: String): String? = typed?.takeIf { sameDocument(url, it.second) }?.first

    private fun ask(kind: JsAsk.Kind, url: String, message: String, answer: String?, result: JsResult): Boolean {
        // One at a time, and none while the page is not looked at.
        if (paused || hushed || asking != null) {
            // Leaving is let happen, or a page could keep the person on it.
            if (kind == JsAsk.Kind.LEAVE && !paused) result.confirm() else result.cancel()
        } else {
            asking = JsAsk(kind, hostShown(url), message.take(MAX_MESSAGE), answer, result)
        }
        return true
    }

    fun answer(yes: Boolean, text: String = "") {
        val ask = asking ?: return
        asking = null
        val result = ask.result
        when {
            !yes -> result.cancel()
            result is JsPromptResult -> result.confirm(text)
            else -> result.confirm()
        }
    }

    fun hush() {
        hushed = true
        dropAsk()
    }

    private fun dropAsk() = answer(false)

    /** Nothing ever arrived and the link was a download: back to the start page. */
    private fun startOverIfEmpty() {
        if (shows) return
        blank = true
        address = ""
        problem = null
        typed = null
    }

    /** Makes the view. Nothing old is left by the time the first page is asked for. */
    private fun start() {
        if (starting?.isActive == true) return
        loading = true
        progress = 0
        starting = scope.launch {
            withContext(Dispatchers.IO) { PageTraces.wipe(app) }
            // The last page's erasing first; if it takes too long, this one has a profile of its own.
            if (!used) {
                withTimeoutOrNull(ERASE_WAIT_MS) { PageStore.erasing?.join() }
                store.prepare()
            }
            val view = create()
            // A view that replaces a stopped one keeps the logins.
            if (!used) {
                used = true
                if (!pagesApart) {
                    view.clearCache(true)
                    withTimeoutOrNull(ERASE_WAIT_MS) { store.wipe() }
                }
            }
            // Crashed while waiting.
            if (web !== view) return@launch
            loading = false
            load(target)
        }
    }

    private fun create(): WebView {
        val view = PrivateWebView(host)
        // Before anything else touches the view.
        store.bind(view)
        view.layoutParams = ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
        secure(view, store)
        view.webViewClient = client
        view.webChromeClient = object : WebChromeClient() {
            // Or the page's address and what it says would end up in the phone's log.
            override fun onConsoleMessage(message: ConsoleMessage): Boolean = true

            override fun onProgressChanged(view: WebView, newProgress: Int) {
                progress = newProgress
                loading = newProgress < 100
            }

            override fun onReceivedTitle(view: WebView, received: String?) {
                title = received
            }

            override fun onJsAlert(view: WebView, url: String, message: String, result: JsResult): Boolean =
                ask(JsAsk.Kind.ALERT, url, message, null, result)

            override fun onJsConfirm(view: WebView, url: String, message: String, result: JsResult): Boolean =
                ask(JsAsk.Kind.CONFIRM, url, message, null, result)

            override fun onJsPrompt(view: WebView, url: String, message: String, defaultValue: String?, result: JsPromptResult): Boolean =
                ask(JsAsk.Kind.PROMPT, url, message, defaultValue, result)

            override fun onJsBeforeUnload(view: WebView, url: String, message: String, result: JsResult): Boolean =
                ask(JsAsk.Kind.LEAVE, url, message, null, result)
        }
        view.setDownloadListener { url, userAgent, disposition, type, _ -> take(url, userAgent, disposition, type) }
        web = view
        if (paused) pause()
        return view
    }

    /** Not looked at: what plays stops. Never `pauseTimers`, which holds up the ad's view too. */
    fun pause() {
        paused = true
        // The script waits for it, and the one below would wait behind it.
        dropAsk()
        val view = web ?: return
        view.evaluateJavascript(PAUSE_MEDIA, null)
        // Also what plays in a frame of another site, which the script does not reach.
        if (WebViewFeature.isFeatureSupported(WebViewFeature.MUTE_AUDIO)) WebViewCompat.setAudioMuted(view, true)
        view.onPause()
    }

    fun resume() {
        paused = false
        val view = web ?: return
        view.onResume()
        if (WebViewFeature.isFeatureSupported(WebViewFeature.MUTE_AUDIO)) WebViewCompat.setAudioMuted(view, false)
    }

    /** The page is closed for good: nothing of it stays. */
    fun close() {
        scope.cancel()
        val view = web
        view?.apply {
            stopLoading()
            // Only a view can do this, so before it goes.
            clearCache(true)
            clearHistory()
            clearFormData()
            clearSslPreferences()
        }
        destroy()
        if (used) store.erase(sites.toList(), cacheCleared = view != null)
    }

    private fun destroy() {
        val view = web ?: return
        dropAsk()
        web = null
        shows = false
        loading = false
        reading = false
        forgetVideos()
        view.stopLoading()
        (view.parent as? ViewGroup)?.removeView(view)
        view.destroy()
        store.cookies.flush()
    }

    private fun load(url: String) {
        if (!isWeb(url)) {
            problem = Problem.Failed(url)
            return
        }
        target = secured(url)
        web?.loadUrl(target)
    }

    fun reload() {
        val was = problem
        problem = null
        when {
            was is Problem.Gone -> go(was.url)
            was != null -> load(was.url)
            // Stopped before anything arrived: there is nothing to reload yet.
            !shows -> load(address)
            else -> web?.reload()
        }
    }

    /** One step back; false when there is nowhere to go and the browser should be put away. */
    fun back(): Boolean {
        val view = web ?: return false
        // A refused certificate left the page before it in place.
        if (problem is Problem.Insecure && shows) {
            problem = null
            return true
        }
        if (problem is Problem.Insecure || !view.canGoBack()) return false
        problem = null
        view.goBack()
        return true
    }

    /** True once for one tap: some sites start the same download twice. */
    private fun first(url: String): Boolean {
        val now = SystemClock.elapsedRealtime()
        if (isRepeat(taken, takenAt, url, now)) return false
        taken = url
        takenAt = now
        return true
    }

    private fun take(url: String, userAgent: String, disposition: String?, type: String?) {
        loading = false
        // A link that is a download is not a page that failed.
        if ((problem as? Problem.Failed)?.url == url) problem = null
        if (!first(url)) return
        if (!isWeb(url)) {
            if (isInPage(url)) say(t("page-blob"))
            return
        }
        startOverIfEmpty()
        // No type given: with one, a name's own ending gets replaced.
        val name = URLUtil.guessFileName(url, disposition, null).takeUnless { isUselessName(it, url, disposition) }
        download(
            PageDownload(
                url,
                name,
                type?.ifBlank { null },
                store.cookies.getCookie(url),
                userAgent,
                // Nothing to name when the download is the first thing asked for.
                if (shows) referer(address) else null,
            ),
        )
    }

    /** Pages load over a protected connection only, wherever a link or the site sends them. */
    private fun upgrade(view: WebView, url: String, byPerson: Boolean) {
        val safe = secured(url)
        val now = SystemClock.elapsedRealtime()
        val loop = sendsBack(upgraded, upgradedAt, safe, now, byPerson)
        upgraded = safe
        upgradedAt = now
        if (loop) {
            // The site sends it back every time: it has no protected form.
            problem = Problem.Insecure(url)
            loading = false
            view.stopLoading()
        } else {
            load(safe)
        }
    }

    private val client = object : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
            val url = request.url.toString()
            return when (linkKind(url, request.isForMainFrame)) {
                LinkKind.LOAD -> when {
                    !request.isForMainFrame -> false
                    request.method.equals("GET", ignoreCase = true) && url.startsWith("http://", ignoreCase = true) -> {
                        upgrade(view, url, byPerson = request.hasGesture() && !request.isRedirect)
                        true
                    }
                    else -> {
                        target = url
                        false
                    }
                }
                LinkKind.MAGNET -> {
                    val agent = view.settings.userAgentString
                    if (first(url)) {
                        val from = if (shows) referer(address) else null
                        startOverIfEmpty()
                        download(PageDownload(url, null, null, null, agent, from))
                    }
                    true
                }
                // Other apps are never started from a page.
                LinkKind.IGNORE -> true
            }
        }

        override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
            target = url
            loading = true
            progress = 0
            title = null
            hushed = false
            forgetVideos()
        }

        // Runs off the main thread. Only looks: the request goes on untouched.
        override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
            if (request.isForMainFrame || !request.method.equals("GET", ignoreCase = true)) return null
            val url = request.url.toString()
            val kind = if (url.length <= MAX_ADDRESS) videoKind(url) else null
            val from = request.requestHeaders.entries.firstOrNull { it.key.equals("Referer", ignoreCase = true) }?.value
            if (kind == null || isYouTube(url) || (from != null && isYouTube(from))) return null
            val at = visit
            main.post {
                if (at == visit) found(Video(url, kind, referer(address), elsewhere = from != null && !sameSite(from, address)))
            }
            return null
        }

        override fun onPageFinished(view: WebView, url: String) {
            loading = false
            // It was an address after all.
            if (problem == null) typed = null
            findVideos()
        }

        override fun doUpdateVisitedHistory(view: WebView, url: String, isReload: Boolean) {
            if (!isWeb(url)) return
            // A page that changes itself into another one, without loading.
            if (!samePath(url, address)) forgetVideos()
            address = url
            shows = true
            if (sites.size < MAX_SITES) originOf(url)?.let(sites::add)
        }

        override fun onReceivedSslError(view: WebView, handler: SslErrorHandler, error: SslError) {
            handler.cancel()
            // Pictures and the like are dropped in silence; the page itself gets the message.
            // Before any page has arrived it can only be the page.
            val url = error.url
            if (!shows || sameDocument(url, target) || sameDocument(url, view.url)) {
                problem = Problem.Insecure(url)
                loading = false
            }
        }

        override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
            if (!request.isForMainFrame || problem is Problem.Insecure) return
            val url = request.url.toString()
            if (!isWeb(url) || url == taken) return
            problem = Problem.Failed(url)
            loading = false
        }

        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            if (view === web) {
                problem = Problem.Gone(address)
                destroy()
            }
            return true
        }
    }
}

/** What a page may do: run its scripts, and nothing outside itself. */
@SuppressLint("SetJavaScriptEnabled")
internal fun secure(view: WebView, store: PageStore) {
    view.settings.apply {
        javaScriptEnabled = true
        domStorageEnabled = true
        allowFileAccess = false
        allowContentAccess = false
        @Suppress("DEPRECATION")
        allowFileAccessFromFileURLs = false
        @Suppress("DEPRECATION")
        allowUniversalAccessFromFileURLs = false
        mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
        cacheMode = WebSettings.LOAD_NO_CACHE
        setGeolocationEnabled(false)
        setSupportMultipleWindows(false)
        mediaPlaybackRequiresUserGesture = true
        // Pages made for a desktop fit the screen and can be pinched.
        useWideViewPort = true
        loadWithOverviewMode = true
        builtInZoomControls = true
        displayZoomControls = false
    }
    store.cookies.setAcceptThirdPartyCookies(view, false)
    // Pages' background workers have settings of their own.
    store.workers.serviceWorkerWebSettings.apply {
        allowFileAccess = false
        allowContentAccess = false
        cacheMode = WebSettings.LOAD_NO_CACHE
    }
}

internal enum class LinkKind { LOAD, MAGNET, IGNORE }

internal fun isWeb(url: String): Boolean =
    url.startsWith("https://", ignoreCase = true) || url.startsWith("http://", ignoreCase = true)

/** A file the page made itself, which only the page can read. */
internal fun isInPage(url: String): Boolean =
    url.startsWith("blob:", ignoreCase = true) || url.startsWith("data:", ignoreCase = true)

/** What to do when a page wants to go to [url]. */
internal fun linkKind(url: String, mainFrame: Boolean): LinkKind = when {
    isWeb(url) -> LinkKind.LOAD
    url.startsWith("magnet:", ignoreCase = true) -> LinkKind.MAGNET
    url.startsWith("about:", ignoreCase = true) -> LinkKind.LOAD
    // Frames inside a page fill themselves this way.
    !mainFrame && isInPage(url) -> LinkKind.LOAD
    else -> LinkKind.IGNORE
}

/** Where the host (and port) of a web address begins and ends, without a name or password before it. */
private fun hostRange(url: String): IntRange? {
    if (!isWeb(url)) return null
    val start = url.indexOf("//") + 2
    var end = start
    while (end < url.length && url[end] !in "/?#\\") end++
    val at = url.lastIndexOf('@', end - 1)
    return (if (at >= start) at + 1 else start) until end
}

/** The host to show: the one that is really asked, never a name put before an `@`. */
internal fun hostShown(url: String): String = hostRange(url)?.let { url.substring(it).lowercase() }.orEmpty()

/** The page as a site is told of it: no fragment, no name or password. */
/** `https://host:port` of an address of the web. */
internal fun originOf(url: String): String? {
    if (!isWeb(url)) return null
    val start = url.indexOf("//") + 2
    val host = url.drop(start).takeWhile { it !in "/?#\\" }.substringAfterLast('@')
    return if (host.isEmpty()) null else url.take(start) + host
}

internal fun referer(url: String): String? {
    val host = hostRange(url) ?: return null
    if (host.isEmpty()) return null
    return url.substring(0, url.indexOf("//") + 2) + url.substring(host.first).substringBefore('#')
}

/** Two addresses of one document: fragments and a last slash do not count. */
internal fun sameDocument(a: String, b: String?): Boolean =
    b != null && a.substringBefore('#').trimEnd('/') == b.substringBefore('#').trimEnd('/')

internal fun isRepeat(last: String?, lastAt: Long, url: String, now: Long): Boolean =
    url == last && now - lastAt < 1000

private val SCRIPTS = listOf(".php", ".asp", ".aspx", ".jsp", ".cgi")

/**
 * A guessed file name that says nothing: the stand-in name, an ending nobody gave, or a
 * script's name. Without it the name is taken from what the server says later.
 */
internal fun isUselessName(name: String, url: String, disposition: String?): Boolean {
    val madeUp = name.endsWith(".bin", ignoreCase = true) &&
        !url.contains(".bin", ignoreCase = true) && disposition?.contains(".bin", ignoreCase = true) != true
    return name.isBlank() || madeUp || name.substringBeforeLast('.') == "downloadfile" ||
        SCRIPTS.any { name.endsWith(it, ignoreCase = true) }
}

/** The text of a JSON string as `evaluateJavascript` hands it over; null if it is not one. */
internal fun decodeJsString(json: String?): String? {
    if (json == null || json.length < 2 || json.first() != '"' || json.last() != '"') return null
    val end = json.length - 1
    val out = StringBuilder(end)
    var i = 1
    while (i < end) {
        val ch = json[i++]
        if (ch != '\\') {
            out.append(ch)
            continue
        }
        if (i >= end) return null
        when (val e = json[i++]) {
            '"', '\\', '/' -> out.append(e)
            'b' -> out.append('\b')
            'f' -> out.append('\u000C')
            'n' -> out.append('\n')
            'r' -> out.append('\r')
            't' -> out.append('\t')
            'u' -> {
                if (i + 4 > end) return null
                // Halves of a pair arrive one after the other and join by themselves.
                out.append((json.substring(i, i + 4).toIntOrNull(16) ?: return null).toChar())
                i += 4
            }
            else -> return null
        }
    }
    return out.toString()
}

internal enum class VideoKind { FILE, HLS, DASH }

internal data class Video(
    val url: String,
    val kind: VideoKind,
    val referer: String?,
    /** Its length; 0: not known. */
    val seconds: Int = 0,
    /** Runs muted in a loop, as ads and previews do. */
    val loops: Boolean = false,
    /** Asked for by a frame of another site: mostly an ad, sometimes the player. */
    val elsewhere: Boolean = false,
)

/** Shorter ones are mostly ads and previews. */
private const val SHORT_SECONDS = 60

/** How likely [video] is what the page is about. */
private fun weight(video: Video): Int {
    var w = 0
    if (video.kind != VideoKind.FILE) w += 4
    if (video.seconds >= SHORT_SECONDS) w += 4 else if (video.seconds > 0) w -= 2
    if (video.loops) w -= 3
    if (video.elsewhere) w -= 2
    return w
}

/** The video the page is about; null when that cannot be told. */
internal fun mainVideo(list: List<Video>): Video? {
    val sorted = list.sortedByDescending(::weight)
    val best = sorted.firstOrNull() ?: return null
    val next = sorted.getOrNull(1) ?: return best
    return best.takeIf { weight(it) > 0 && weight(it) - weight(next) >= 2 }
}

/** The likely ones first; those alike stay in the order they came in. */
internal fun likelyFirst(list: List<Video>): List<Video> = list.sortedByDescending(::weight)

/** The [seconds] a player of pieces shows belong to the page's only playlist, if there is one. */
internal fun withLength(list: List<Video>, seconds: Int): List<Video> {
    val own = list.filter { it.kind != VideoKind.FILE && !it.elsewhere }.singleOrNull()
    if (seconds <= 0 || own == null) return list
    return list.map { if (it === own) it.copy(seconds = seconds) else it }
}

/** An empty player names the page as its video. */
internal fun isPageItself(url: String, page: String, seconds: Int): Boolean =
    videoKind(url) == null &&
        (url.substringBefore('#') == page.substringBefore('#') || (seconds == 0 && samePath(url, page)))

/** Whether two addresses are of one site: `cdn.example.org` and `www.example.org`. */
internal fun sameSite(a: String, b: String): Boolean = siteOf(a) == siteOf(b)

private fun siteOf(url: String): String {
    val host = hostName(url)
    val parts = host.split('.')
    if (host.startsWith("[") || parts.all { p -> p.all(Char::isDigit) }) return host
    // `example.co.uk`: a short name before a country is not the site yet.
    val n = if (parts.size > 2 && parts.last().length == 2 && parts[parts.size - 2].length <= 3) 3 else 2
    return parts.takeLast(n).joinToString(".")
}

/** 1018 is "16:58". */
internal fun lengthText(seconds: Int): String {
    val (h, m, s) = Triple(seconds / 3600, seconds / 60 % 60, (seconds % 60).toString().padStart(2, '0'))
    return if (h > 0) "$h:${m.toString().padStart(2, '0')}:$s" else "$m:$s"
}

private val VIDEO_ENDINGS = setOf("mp4", "m4v", "webm", "mov", "mkv", "ogv", "3gp")
private val PIECE = Regex("(^|[^a-z])(seg|segment|chunk|frag|fragment|init)([0-9]|[^a-z0-9]|$)")
private val GENERIC_NAMES = setOf("video", "videoplayback", "index", "master", "playlist", "manifest", "stream", "main")
private val YOUTUBE = listOf("youtube.com", "youtu.be", "youtube-nocookie.com", "googlevideo.com", "ytimg.com")

/** The path of a web address, as written. */
private fun pathOf(url: String): String {
    val host = hostRange(url) ?: return ""
    return url.substring(host.last + 1).substringBefore('#').substringBefore('?')
}

private fun endingOf(url: String): String = pathOf(url).substringAfterLast('/').substringAfterLast('.', "").lowercase()

/** The host without its port. */
internal fun hostName(url: String): String {
    val host = hostShown(url)
    val name = if (host.startsWith("[")) host.substringBefore(']') + "]" else host.substringBefore(':')
    return name.trimEnd('.')
}

internal fun isYouTube(url: String): Boolean {
    val host = hostName(url)
    return YOUTUBE.any { host == it || host.endsWith(".$it") }
}

/** One of the many short files a player puts together, by its name. */
internal fun isPiece(url: String): Boolean {
    val name = pathOf(url).substringAfterLast('/').lowercase()
    return name.endsWith(".ts") || name.endsWith(".m4s") ||
        ((name.endsWith(".mp4") || name.endsWith(".m4v")) && PIECE.containsMatchIn(name))
}

/** What the address alone says; null if it is not a whole video. */
internal fun videoKind(url: String): VideoKind? = when (val ending = endingOf(url)) {
    "m3u8" -> VideoKind.HLS
    "mpd" -> VideoKind.DASH
    else -> if (ending in VIDEO_ENDINGS && !isPiece(url)) VideoKind.FILE else null
}

/** The same for what a player names: a video element may leave the ending out. */
internal fun sourceKind(url: String, tag: String, type: String): VideoKind? {
    videoKind(url)?.let { return it }
    val ending = endingOf(url)
    val script = SCRIPTS.any { it == ".$ending" }
    return when {
        !isWeb(url) || (ending.isNotEmpty() && !script) || !tag.equals("video", ignoreCase = true) -> null
        type.contains("mpegurl", ignoreCase = true) -> VideoKind.HLS
        type.contains("dash+xml", ignoreCase = true) -> VideoKind.DASH
        else -> VideoKind.FILE
    }
}

/** Without what could hide or fake a part of a name. */
private fun clean(name: String): String = name
    .map { if (it in "/\\:*?\"<>|" || it.isISOControl() || it.category == CharCategory.FORMAT) ' ' else it }
    .joinToString("")
    .trim(' ', '.')
    .take(100)

/**
 * The name in the address, or the page's [title] where the address says nothing. The [main]
 * video is called what the page is called: its address is mostly a number.
 */
internal fun videoName(url: String, title: String?, main: Boolean = false): String {
    val last = pathOf(url).substringAfterLast('/')
    val decoded = try {
        URLDecoder.decode(last.replace("+", "%2B"), "UTF-8")
    } catch (_: IllegalArgumentException) {
        last
    }
    val kind = videoKind(url)
    val ending = if (kind == null) "" else decoded.substringAfterLast('.', "")
    val stem = if (ending.isEmpty()) decoded else decoded.substringBeforeLast('.')
    // A title that is only the address says nothing either.
    val spoken = title?.takeUnless { "://" in it || it.startsWith(hostShown(url)) }?.let(::clean)
    val named = clean(stem).takeUnless { it.isEmpty() || it.lowercase() in GENERIC_NAMES }
    val base = spoken?.takeIf { main && it.isNotEmpty() } ?: named ?: spoken?.ifEmpty { null } ?: clean(stem).ifEmpty { hostName(url) }
    return if (kind == VideoKind.FILE && ending.isNotEmpty()) "$base.$ending" else base
}

/** Two addresses of one page: the query and the fragment do not count. */
internal fun samePath(a: String, b: String): Boolean =
    a.substringBefore('#').substringBefore('?') == b.substringBefore('#').substringBefore('?')

/** [list] with [video] in it: one entry per file, newest last. */
internal fun addVideo(list: List<Video>, video: Video): List<Video> {
    if (video.kind == VideoKind.HLS && list.any { isVariant(video.url, it) }) return list
    // What was learned about it before stays: the request and the player each know a part.
    val old = list.lastOrNull { samePath(it.url, video.url) }
    val all = if (old == null) video else video.copy(
        seconds = maxOf(video.seconds, old.seconds),
        loops = video.loops || old.loops,
        // The page's own player has it too.
        elsewhere = video.elsewhere && old.elsewhere,
    )
    val now = list.filterNot { samePath(it.url, video.url) || (it.kind == VideoKind.HLS && isVariant(it.url, video)) } + all
    // Full of ads: the least likely one goes, the oldest of those alike.
    return if (now.size > MAX_VIDEOS) now - now.minBy(::weight) else now
}

/** A size named in an address: `720p`, `1280x720`. */
private val SIZE = Regex("(^|[^a-z0-9])([0-9]{3,4}p|[0-9]{3,4}x[0-9]{3,4})([^a-z0-9]|$)")

/**
 * Whether [url] is one of the sizes of the playlist [master], by their names. It lies next to
 * or under it, and the other is a `master.m3u8`, or its name goes on where that one ends
 * (`hls.m3u8`, `hls-720p-1a2b.m3u8`), or it alone names a size.
 */
private fun isVariant(url: String, master: Video): Boolean {
    if (master.kind != VideoKind.HLS || samePath(url, master.url)) return false
    val name = pathOf(master.url).substringAfterLast('/').lowercase()
    val folder = master.url.substringBefore('#').substringBefore('?').dropLast(name.length)
    val bare = url.substringBefore('#').substringBefore('?')
    if (!bare.startsWith(folder)) return false
    if (name == "master.m3u8") return true
    val rest = bare.drop(folder.length).lowercase()
    val stem = name.substringBeforeLast('.')
    if (stem.isEmpty() || SIZE.containsMatchIn(stem)) return false
    return SIZE.containsMatchIn(rest) || (rest.startsWith(stem) && rest.getOrNull(stem.length) in listOf('-', '_'))
}
