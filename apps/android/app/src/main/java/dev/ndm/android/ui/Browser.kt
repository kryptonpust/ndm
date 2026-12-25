package dev.ndm.android.ui

import android.annotation.SuppressLint
import android.app.Activity
import android.app.Application
import android.content.Context
import android.os.SystemClock
import android.widget.Toast
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.windowInsetsTopHeight
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import java.net.URLEncoder
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Where words typed into the address field are looked up. */
enum class Search(val id: String, val label: String, private val start: String) {
    DUCKDUCKGO("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q="),
    GOOGLE("google", "Google", "https://www.google.com/search?q="),
    ;

    fun address(words: String): String = start + URLEncoder.encode(words, "UTF-8")
}

/** For how long a page may go unlooked at before it is closed, in minutes; 0: for ever. */
val CLOSE_AFTER = listOf(5, 15, 60, 0)

private const val DEFAULT_CLOSE_AFTER = 15

/** What the address field's text stands for. */
internal sealed interface Typed {
    /** A page to load, always over a protected connection. [words]: typed without a scheme. */
    data class Load(val url: String, val words: String? = null) : Typed

    data class Magnet(val link: String) : Typed
}

private val IPV4 = Regex("((25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])\\.){3}(25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])")
private val IPV6 = Regex("\\[[0-9a-fA-F:.]+]")
private val PORT = Regex("[0-9]{1,5}")

// A name of two parts or more, in any alphabet, the last of them no number.
private val DOMAIN = Regex("([\\p{L}\\p{M}\\p{N}_-]+\\.)+(\\p{L}[\\p{L}\\p{M}]+|xn--[a-zA-Z0-9-]+)\\.?")

/** Endings of files that are no top-level domain: a bare name with one is searched for. */
private val FILE_ENDINGS =
    setOf("js", "txt", "html", "htm", "php", "exe", "pdf", "json", "xml", "jpg", "png", "gif", "mp3", "mp4", "mkv", "apk", "iso")

/** The same address over a protected connection; the other one's port is not kept. */
internal fun secured(url: String): String {
    if (!url.startsWith("http://", ignoreCase = true)) return url
    val rest = url.drop("http://".length)
    val authority = rest.takeWhile { it !in "/?#\\" }
    return "https://" + authority.removeSuffix(":80") + rest.drop(authority.length)
}

/** Whether what stands where an address has its host, and perhaps a port, is one. */
private fun isHost(authority: String): Boolean {
    val bracket = authority.startsWith("[")
    if (bracket && ']' !in authority) return false
    val host = if (bracket) authority.substringBefore(']') + "]" else authority.substringBefore(':')
    val rest = authority.drop(host.length)
    if (rest.isNotEmpty() && !(rest.startsWith(":") && PORT.matches(rest.drop(1)))) return false
    return if (bracket) {
        IPV6.matches(host)
    } else {
        host.equals("localhost", ignoreCase = true) || IPV4.matches(host) || DOMAIN.matches(host)
    }
}

/**
 * An address, a magnet link or words to search for; null for nothing. Nothing but `https` comes
 * out to be loaded: every other scheme is words like any other.
 */
internal fun typed(text: String, search: Search): Typed? {
    val words = text.trim()
    if (words.isEmpty()) return null
    if (words.startsWith("magnet:", ignoreCase = true)) return Typed.Magnet(words)
    if (words.none { it.isISOControl() }) {
        val scheme = listOf("https://", "http://").firstOrNull { words.startsWith(it, ignoreCase = true) }
        val rest = words.drop(scheme?.length ?: 0)
        val authority = rest.takeWhile { it !in "/?#\\" }
        if (scheme != null) {
            // Meant as an address, whatever its host looks like; spaces may follow the host.
            if (authority.isNotEmpty() && authority.none { it.isWhitespace() } && rest.none { it.isWhitespace() && it != ' ' }) {
                return Typed.Load(secured(scheme.lowercase() + rest.replace(" ", "%20")))
            }
        } else if (words.none { it.isWhitespace() } && '@' !in authority && isHost(authority)) {
            // An `@` makes it a mail address, not a site; a bare `notes.txt` is a file's name.
            val file = authority == words && words.substringAfterLast('.', "").lowercase() in FILE_ENDINGS
            if (!file) return Typed.Load("https://$rest", words)
        }
    }
    return Typed.Load(search.address(words))
}

/** When a page left at [left] is closed, on the clock that runs on while the phone sleeps; null: never. */
internal fun closesAt(left: Long, minutes: Int): Long? = if (minutes <= 0) null else left + minutes * 60_000L

internal fun expired(left: Long?, minutes: Int, now: Long): Boolean {
    val end = closesAt(left ?: return false, minutes) ?: return false
    return now >= end
}

/**
 * The app's one page. It stays, with its place and its logins, until the person closes it, NDM
 * closes, or it was not looked at for the chosen time. All of this on the main thread.
 */
// The activities are let go in [destroyed].
@SuppressLint("StaticFieldLeak")
object Browser {
    private const val CLOSE_KEY = "browser-close-minutes"
    private const val SEARCH_KEY = "browser-search"

    private lateinit var app: Application
    private val scope = MainScope()

    internal var page by mutableStateOf<Page?>(null)
        private set
    var shown by mutableStateOf(false)
        private set

    /** What was chosen on the page, for the add sheet; taken with [takePicked]. */
    var picked by mutableStateOf<AddStart?>(null)
        private set
    var closeAfter by mutableIntStateOf(DEFAULT_CLOSE_AFTER)
        private set
    var search by mutableStateOf(Search.DUCKDUCKGO)
        private set

    private var started = false

    /** The activity that web views are made in, and the one that is on the screen. */
    private var activity: Activity? = null
    private var front: Activity? = null

    /** When the page was last looked at, while it is not. */
    private var leftAt: Long? = null
    private var timer: Job? = null

    /** Whether there is a page to come back to. */
    val kept: Boolean get() = page?.blank == false

    /** Whether a web view with a page is there right now. */
    val holdsView: Boolean get() = page?.web != null

    /** Where pages share their storage with the ad library, no ad runs while one is kept. */
    val holdsAds: Boolean get() = kept && !pagesApart

    fun attach(app: Application) {
        this.app = app
        val prefs = app.getSharedPreferences("app", Context.MODE_PRIVATE)
        closeAfter = prefs.getInt(CLOSE_KEY, DEFAULT_CLOSE_AFTER)
        search = Search.entries.firstOrNull { it.id == prefs.getString(SEARCH_KEY, null) } ?: Search.DUCKDUCKGO
    }

    fun chooseCloseAfter(minutes: Int) {
        closeAfter = minutes
        app.getSharedPreferences("app", Context.MODE_PRIVATE).edit().putInt(CLOSE_KEY, minutes).apply()
        if (stale()) close() else arm()
    }

    fun chooseSearch(chosen: Search) {
        search = chosen
        app.getSharedPreferences("app", Context.MODE_PRIVATE).edit().putString(SEARCH_KEY, chosen.id).apply()
    }

    /** Shows the browser, at [url] if one is given, else as it was left or at the start page. */
    fun open(url: String?) {
        if (stale()) close()
        val p = page ?: Page(
            app,
            download = { handOver(AddStart.Download(it)) },
            stream = { handOver(AddStart.Stream(it)) },
            list = { handOver(AddStart.Listing(it)) },
            say = { if (shown) Toast.makeText(app, it, Toast.LENGTH_LONG).show() },
        ).also {
            page = it
            activity?.let { a -> it.host.baseContext = a }
        }
        shown = true
        lookChanged()
        if (url.isNullOrEmpty()) return
        // Pages load over a protected connection only.
        val safe = secured(url)
        if (!p.shows || !sameDocument(safe, p.address)) p.go(safe)
    }

    /** Takes what was typed; false if it was nothing. */
    fun enter(text: String): Boolean {
        when (val what = typed(text, search)) {
            null -> return false
            is Typed.Magnet -> handOver(AddStart.Link(what.link))
            is Typed.Load -> page?.go(what.url, what.words)
        }
        return true
    }

    /** Back to the page that was put away. */
    fun show() {
        if (page == null) return
        if (stale()) return close()
        shown = true
        lookChanged()
    }

    /** Puts the page away. A start page with nothing on it is not worth keeping. */
    fun hide() {
        cover()
        dropBlank()
    }

    /** Puts it away for something that goes over it and may give way to it again. */
    fun cover() {
        if (!shown) return
        shown = false
        lookChanged()
    }

    fun dropBlank() {
        if (!shown && page?.blank == true) close()
    }

    /** The page and all it holds are gone. */
    fun close() {
        shown = false
        timer?.cancel()
        leftAt = null
        val p = page ?: return
        page = null
        p.close()
    }

    fun created(made: Activity, fresh: Boolean) {
        if (fresh) close()
        activity = made
        page?.host?.baseContext = made
    }

    /** The app came to the screen. */
    fun returned(by: Activity) {
        front = by
        started = true
        // A delay does not count the time the phone slept.
        if (stale()) close() else lookChanged()
    }

    /** The app left the screen. An old activity has no say once a new one is there. */
    fun left(by: Activity) {
        if (by !== front) return
        started = false
        lookChanged()
    }

    /** [forGood]: closed, not to be made anew. */
    fun destroyed(gone: Activity, forGood: Boolean) {
        if (forGood && gone === front) close()
        if (gone === front) front = null
        if (gone === activity) {
            activity = null
            page?.host?.baseContext = app
        }
    }

    fun takePicked(): AddStart? = picked.also { picked = null }

    // A page that is not looked at must not open anything: its scripts may still run.
    private fun handOver(start: AddStart) {
        if (!shown || !started) return
        cover()
        picked = start
    }

    private fun stale() = expired(leftAt, closeAfter, SystemClock.elapsedRealtime())

    private fun lookChanged() {
        val p = page ?: return
        if (shown && started) {
            timer?.cancel()
            leftAt = null
            p.resume()
        } else {
            p.pause()
            if (leftAt == null) leftAt = SystemClock.elapsedRealtime()
            arm()
        }
    }

    private fun arm() {
        timer?.cancel()
        val end = closesAt(leftAt ?: return, closeAfter) ?: return
        timer = scope.launch {
            delay((end - SystemClock.elapsedRealtime()).coerceAtLeast(0))
            if (stale()) close() else arm()
        }
    }
}

/** How high the bar is, without the room for the status bar above it. */
@Composable
private fun pageBarHeight(): Dp = 48.dp * LocalDensity.current.fontScale.coerceIn(1f, 1.6f)

/** At the top of the window: says that a page is kept, and leads back to it. */
@Composable
fun PageBar() {
    val c = colors
    val host = hostShown(Browser.page?.address.orEmpty())
    Column(Modifier.fillMaxWidth().background(c.surface1)) {
        Spacer(Modifier.windowInsetsTopHeight(WindowInsets.safeDrawing))
        Row(
            Modifier
                .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal))
                .fillMaxWidth()
                .height(pageBarHeight())
                .clickable(role = Role.Button, onClick = Browser::show)
                .padding(start = Space.x4),
            Arrangement.spacedBy(12.dp),
            Alignment.CenterVertically,
        ) {
            Glyph(R.drawable.ic_globe, c.accent)
            Row(Modifier.weight(1f), Arrangement.spacedBy(Space.x1)) {
                Text("${t("browser-page-open")} \u00b7", color = c.ink, style = Type.body, maxLines = 1)
                // The end of a host says whose it is, so that stays.
                Text(
                    host,
                    Modifier.weight(1f),
                    c.ink,
                    style = Type.body,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.StartEllipsis,
                )
            }
            IconAction(R.drawable.ic_x, t("browser-close"), c.inkMuted, onClick = Browser::close)
        }
        Box(Modifier.fillMaxWidth().height(1.dp).background(c.line))
    }
}
