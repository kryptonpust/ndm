package dev.ndm.android.ui

import android.app.Application
import android.app.TimePickerDialog
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.SystemClock
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.text.format.DateFormat
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.core.net.toUri
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dev.ndm.android.Ndm
import dev.ndm.android.NdmApp
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import dev.ndm.android.ui.theme.of
import dev.ndm.core.AddForm
import dev.ndm.core.FileKind
import dev.ndm.core.FileList
import dev.ndm.core.PageState
import dev.ndm.core.When
import dev.ndm.core.linkIn
import dev.ndm.core.textWith
import dev.ndm.core.AddSheet as SheetState
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URL
import java.util.Locale
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** What the add sheet starts with. */
sealed interface AddStart {
    data object Empty : AddStart

    /** [file]: a browser handed it over as a file, so it is no page. */
    data class Link(val link: String, val file: Boolean = false) : AddStart

    data class Torrent(val uri: Uri) : AddStart

    /** Tapped on a page in the browser. */
    data class Download(val download: PageDownload) : AddStart

    /** A video in pieces that the browser found. */
    data class Stream(val download: PageDownload) : AddStart

    /** The files of a page as the browser shows it. */
    data class Listing(val page: PageContent) : AddStart

    companion object {
        /** A link of the [type] a browser says it has: one to a `.torrent` stands for what is in it. */
        fun of(link: String, type: String? = null): AddStart {
            val path = link.substringBefore('#').substringBefore('?')
            val torrent = type == "application/x-bittorrent" || path.endsWith(".torrent", ignoreCase = true)
            return if (torrent && link.startsWith("https://", ignoreCase = true)) Torrent(link.toUri()) else Link(link, file = type != null && !type.endsWith("html"))
        }
    }
}

private const val MAX_TORRENT = 16 shl 20

/** How long a site may take to send a torrent, and when to say that it is slow. */
private const val WEB_MILLIS = 30_000L
private const val SLOW_MILLIS = 5_000L

/** After the last letter of a typed link. */
private const val TYPING_MILLIS = 800L

private fun Uri.onTheWeb() = scheme.equals("https", ignoreCase = true)

/** The page's address for its own site; for any other only the site, as browsers do. */
private fun refererFor(target: Uri, page: Uri): String? = when {
    page.scheme == null || page.encodedAuthority == null -> null
    page.scheme == target.scheme && page.encodedAuthority == target.encodedAuthority -> page.toString()
    else -> "${page.scheme}://${page.encodedAuthority?.substringAfterLast('@')}/"
}

private fun open(context: Context, uri: Uri, from: PageDownload?): InputStream? {
    if (!uri.onTheWeb()) return context.contentResolver.openInputStream(uri)
    val connection = URL(uri.toString()).openConnection() as HttpURLConnection
    // With a login, other sites must not be reached by a redirect: they would get it too.
    from?.cookies?.let {
        connection.instanceFollowRedirects = false
        connection.setRequestProperty("Cookie", it)
    }
    // Android's own word for itself names the phone's model.
    connection.setRequestProperty("User-Agent", from?.userAgent ?: "ndm")
    from?.referer?.let { refererFor(uri, Uri.parse(it)) }?.let { connection.setRequestProperty("Referer", it) }
    connection.connectTimeout = 10_000
    connection.readTimeout = 10_000
    return connection.getInputStream()
}

/** The bytes and the name of a chosen or shared `.torrent` file, or of one on the web. */
private suspend fun readTorrent(context: Context, uri: Uri, from: PageDownload? = null): Pair<String, ByteArray>? = withContext(Dispatchers.IO) {
    try {
        val shown = if (uri.onTheWeb()) null else {
            context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
        }
        val name = shown?.use { if (it.moveToFirst()) it.getString(0) else null }
            ?: uri.lastPathSegment?.substringAfterLast('/') ?: "download.torrent"
        val bytes = open(context, uri, from)?.use { input ->
            // One byte more than allowed tells a file that is too large.
            val buffer = java.io.ByteArrayOutputStream()
            val part = ByteArray(64 * 1024)
            val end = SystemClock.elapsedRealtime() + WEB_MILLIS
            while (buffer.size() <= MAX_TORRENT) {
                val n = input.read(part)
                if (n < 0) break
                if (uri.onTheWeb() && SystemClock.elapsedRealtime() > end) return@withContext null
                buffer.write(part, 0, n)
            }
            buffer.toByteArray()
        }
        when {
            bytes == null || bytes.size > MAX_TORRENT -> null
            // A site may answer with a page instead: a torrent is a dictionary, "d…".
            uri.onTheWeb() && bytes.firstOrNull() != 'd'.code.toByte() -> null
            else -> name to bytes
        }
    } catch (_: Exception) {
        null
    }
}

/** What a chosen folder is called: its path on the phone, or its name. */
fun folderLabel(context: Context, tree: Uri): String {
    val id = DocumentsContract.getTreeDocumentId(tree)
    val path = id.substringAfter(':', "")
    if (path.isNotEmpty() && tree.authority == "com.android.externalstorage.documents") return path
    val doc = DocumentsContract.buildDocumentUriUsingTree(tree, id)
    val name = try {
        context.contentResolver.query(doc, arrayOf(DocumentsContract.Document.COLUMN_DISPLAY_NAME), null, null, null)
            ?.use { if (it.moveToFirst()) it.getString(0) else null }
    } catch (_: Exception) {
        null
    }
    return name ?: id
}

/** Lets the person choose a folder that NDM may write to from now on. */
@Composable
fun rememberFolderPicker(onPicked: (Uri, String) -> Unit): () -> Unit {
    val context = LocalContext.current
    val launcher = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri ->
        if (uri != null) {
            context.contentResolver.takePersistableUriPermission(
                uri,
                Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION,
            )
            onPicked(uri, folderLabel(context, uri))
        }
    }
    return { launcher.launch(null) }
}

/**
 * One opening of the add sheet: what it was opened with, and what its form holds. It outlives an
 * activity that is made anew, so [start] is applied once. Memory only: there are cookies and
 * pages in it.
 */
class SheetSession(
    val id: Long,
    val start: AddStart,
    /** Chosen on the browser's page. */
    val fromPage: Boolean,
    private val ndm: Ndm,
    private val context: Context,
    reuse: SheetState?,
    /** Ends with the sheet: what is still on its way for it is dropped. */
    private val scope: CoroutineScope,
) {
    var sheet by mutableStateOf<SheetState?>(null)
        private set
    var form by mutableStateOf<AddForm?>(null)

    /** The link whose torrent is on its way: added now, it would save only the small file. */
    var fetching by mutableStateOf<String?>(null)
        private set
    var failed by mutableStateOf<String?>(null)
        private set
    var submitting by mutableStateOf(false)

    init {
        scope.launch {
            // The database may still be opening when a link is shared to a new process.
            val s = reuse ?: ndm.ready().newAddSheet()
            // What was set in it stays; what it was about goes.
            if (reuse != null) {
                s.clearTorrent()
                s.setLink("")
            }
            form = s.now()
            sheet = s
            apply(s)
        }
    }

    fun end() = scope.cancel()

    private fun apply(sheet: SheetState) {
        when (start) {
            is AddStart.Link -> {
                form = sheet.setLink(start.link)
                if (start.file) form = sheet.isFile()
            }
            is AddStart.Torrent -> useTorrent(start.uri)
            is AddStart.Download -> {
                val d = start.download
                if (AddStart.of(d.url, d.type) is AddStart.Torrent) useTorrent(d.url.toUri(), d) else form = sheet.take(d)
            }
            is AddStart.Stream -> {
                val d = start.download
                form = sheet.setStream(d.url, d.fileName.orEmpty(), d.cookies, d.userAgent, d.referer)
                scope.launch { form = sheet.look() }
            }
            is AddStart.Listing -> {
                val p = start.page
                form = sheet.beginLook()
                scope.launch { form = sheet.readPage(p.url, p.html, p.cookies, p.userAgent) }
            }
            AddStart.Empty -> {}
        }
    }

    fun loadFiles() {
        val sheet = sheet ?: return
        form = sheet.beginFiles()
        scope.launch { form = sheet.loadFiles() }
    }

    fun look() {
        val sheet = sheet ?: return
        form = sheet.beginLook()
        scope.launch { form = sheet.look() }
    }

    fun useTorrent(uri: Uri, from: PageDownload? = null) {
        val sheet = sheet ?: return
        // Until it is here, and if it does not come, it is a link like any other.
        val link = if (uri.onTheWeb()) uri.toString() else null
        if (link != null) {
            form = if (from == null) sheet.setLink(link) else sheet.take(from)
            form = sheet.isFile()
        }
        fetching = link
        failed = null
        scope.launch {
            val file = readTorrent(context, uri, from)
            if (link != null) {
                if (fetching == link) fetching = null
                // Another link was typed meanwhile, or this one is no torrent after all.
                if (file == null) failed = link
                if (file == null || form?.link != link) return@launch
            }
            if (file == null) {
                ndm.say(t("add-error-invalid"))
            } else {
                form = sheet.setTorrent(file.first, file.second)
                loadFiles()
            }
        }
    }
}

/** The add sheet that is open, if one is. */
class Sheets(app: Application) : AndroidViewModel(app) {
    private val ndm = NdmApp.ndm(app)
    var session by mutableStateOf<SheetSession?>(null)
        private set

    /** Closed without adding, the sheet gives way to the browser's page. */
    var toPage by mutableStateOf(false)

    /** A download was added; for the screens to take note of. */
    var added by mutableStateOf(false)

    /** What was set in a sheet that was left for the page, for the next one from there. */
    private var parked: SheetState? = null
    private var ids = 0L

    fun open(start: AddStart, fromPage: Boolean = false) {
        session?.end()
        val reuse = if (fromPage) parked.also { parked = null } else null
        val scope = CoroutineScope(viewModelScope.coroutineContext + SupervisorJob(viewModelScope.coroutineContext[Job]))
        session = SheetSession(++ids, start, fromPage, ndm, getApplication(), reuse, scope)
    }

    /** Closed without adding; true if the page is to come back. */
    fun close(): Boolean {
        val back = toPage
        val s = session
        if (back && s != null && s.fromPage && !s.submitting) parked = s.sheet
        end()
        return back
    }

    /** "Open the page": the sheet gives way to the browser. */
    fun leaveForPage() {
        parked = session?.takeUnless { it.submitting }?.sheet
        end()
    }

    fun dropParked() {
        parked = null
    }

    private fun end() {
        toPage = false
        session?.end()
        session = null
    }

    fun submit(of: SheetSession) {
        val sheet = of.sheet ?: return
        of.submitting = true
        // Not tied to the sheet: closing it must not lose the download.
        ndm.scope.launch {
            val r = sheet.submit()
            r.note?.let(ndm::say)
            withContext(Dispatchers.Main) {
                of.submitting = false
                val open = session?.id == of.id
                when {
                    !r.added && open -> of.form = r.form
                    // Its sheet is gone: there is nowhere else to say it.
                    !r.added -> r.form.hint?.let { ndm.say(it.text) }
                    open -> {
                        parked = null
                        end()
                        added = true
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AddSheet(ndm: Ndm, session: SheetSession, onOpenPage: (String) -> Unit, onSubmit: () -> Unit, onClose: () -> Unit) {
    val c = colors
    ModalBottomSheet(
        onClose,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        shape = RoundedCornerShape(topStart = Radius.lg, topEnd = Radius.lg),
        containerColor = c.surface1,
        contentColor = c.ink,
        dragHandle = {
            Box(Modifier.padding(top = 10.dp).size(36.dp, 4.dp).clip(CircleShape).background(c.line))
        },
    ) {
        val sheet = session.sheet
        val form = session.form
        if (sheet == null || form == null) {
            Box(Modifier.fillMaxWidth().heightIn(min = 240.dp), Alignment.Center) { CircularProgressIndicator(color = c.accent) }
        } else {
            key(session.id) { Form(ndm, session, sheet, form, onOpenPage, onSubmit) }
        }
    }
}

@Composable
private fun Form(
    ndm: Ndm,
    session: SheetSession,
    sheet: SheetState,
    form: AddForm,
    onOpenPage: (String) -> Unit,
    onSubmit: () -> Unit,
) {
    val c = colors
    val context = LocalContext.current
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    var more by rememberSaveable { mutableStateOf(false) }
    val failed = session.failed
    val waiting = session.fetching != null && form.link == session.fetching

    suspend fun clipLink(): String? =
        clipboard.getClipEntry()?.clipData?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.let { linkIn(it.toString()) }

    // A device answers, or goes, while the sheet is open.
    val devices by ndm.devices.collectAsStateWithLifecycle()
    LaunchedEffect(devices) { session.form = sheet.now() }

    // A link that may be a page: look which files it offers. Typing gets a moment to finish.
    LaunchedEffect(form.link, form.page is PageState.Ask) {
        if (form.page !is PageState.Ask) return@LaunchedEffect
        if ((session.start as? AddStart.Link)?.link != form.link) delay(TYPING_MILLIS)
        session.look()
    }

    val pickTorrent = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { it?.let(session::useTorrent) }
    val pickFolder = rememberFolderPicker { uri, label -> session.form = sheet.setFolder(uri.toString(), label) }

    Column(Modifier.fillMaxWidth()) {
        Column(
            Modifier
                .weight(1f, fill = false)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = Space.x6)
                .padding(top = Space.x4),
            Arrangement.spacedBy(Space.x4),
        ) {
            Text(t("add-title"), Modifier.semantics { heading() }, c.ink, style = Type.title)
            Source(form, onLink = { session.form = sheet.setLink(it) }, onPaste = {
                scope.launch {
                    val link = clipLink()
                    if (link != null) session.form = sheet.setLink(link) else ndm.say(t("add-error-empty"))
                }
            }, onClear = { session.form = sheet.clearTorrent() }, showHint = !waiting && form.link != failed)
            if (waiting) Waiting("add-torrent-fetch", "add-torrent-fetch-slow")
            PageLine(
                form,
                onRetry = session::look,
                onPictures = { session.form = sheet.showPictures() },
                onOpen = { onOpenPage(form.link) },
            )
            VideoLine(form) { session.form = sheet.chooseQuality(it) }
            if (failed != null && form.link == failed) {
                Column {
                    Text(
                        t("add-torrent-fetch-failed"),
                        Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                        c.warn,
                        style = Type.secondary,
                    )
                    TextAction(t("action-try-again"), R.drawable.ic_rotate_cw) { session.useTorrent(failed.toUri()) }
                }
            }

            if (form.torrentFile == null && form.link.isBlank()) {
                NdmButton(t("add-torrent-choose"), Modifier.fillMaxWidth(), R.drawable.ic_file) {
                    // Most file managers do not know the type of a .torrent file.
                    pickTorrent.launch(arrayOf("application/x-bittorrent", "application/octet-stream", "*/*"))
                }
            }
            if (form.canShowFiles) {
                NdmButton(t("add-torrent-show-files"), Modifier.fillMaxWidth(), R.drawable.ic_layers) { session.loadFiles() }
            }
            when (val files = form.files) {
                is FileList.Ready -> Card(title = files.name) {
                    PickerList(files.pick, Modifier.heightIn(max = 340.dp)) { session.form = sheet.pick(it) }
                    if (form.page is PageState.Listed) {
                        MorePictures(form) { session.form = sheet.showPictures() }
                        TextAction(t("page-not-here"), R.drawable.ic_external_link) { onOpenPage(form.link) }
                    }
                }
                FileList.Loading -> Row(horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
                    CircularProgressIndicator(Modifier.size(20.dp), c.accent, 2.dp)
                    Text(t("add-torrent-loading"), color = c.inkMuted, style = Type.secondary)
                }
                else -> {}
            }

            if (form.places.size > 1) DownloadOn(form) { session.form = sheet.setPlace(it) }
            if (form.here) LinkLine(t("add-folder"), form.folder, R.drawable.ic_folder, onClick = pickFolder)

            if (form.offersPlayEarly && !waiting) {
                SwitchLine(t("play-early"), form.playEarly, t("play-early-help"), R.drawable.ic_watch) {
                    session.form = sheet.togglePlayEarly()
                }
            }

            // A schedule and conditions are this phone's own business.
            if (form.here) Row(
                Modifier.fillMaxWidth().clickable(role = Role.Button) { more = !more }.heightIn(min = 48.dp),
                Arrangement.spacedBy(12.dp),
                Alignment.CenterVertically,
            ) {
                Glyph(R.drawable.ic_clock, c.inkMuted)
                Text(t("add-more"), Modifier.weight(1f), c.ink, style = Type.body)
                Text(whenText(form), color = c.inkMuted, style = Type.secondary)
            }
            AnimatedVisibility(more && form.here) {
                Column {
                    Row(horizontalArrangement = Arrangement.spacedBy(Space.x2)) {
                        Chip(t("add-when-now"), form.`when` == When.NOW) { session.form = sheet.setWhen(When.NOW, form.atText) }
                        Chip(if (form.`when` == When.AT) whenText(form) else t("add-when-at"), form.`when` == When.AT) {
                            TimePickerDialog(
                                context,
                                { _, h, m -> session.form = sheet.setWhen(When.AT, String.format(Locale.ROOT, "%02d:%02d", h, m)) },
                                1,
                                0,
                                DateFormat.is24HourFormat(context),
                            ).show()
                        }
                    }
                    SwitchLine(t("add-only-unmetered"), form.unmetered) { session.form = sheet.setConditions(it, form.onPower) }
                    SwitchLine(t("add-only-power"), form.onPower) { session.form = sheet.setConditions(form.unmetered, it) }
                }
            }
        }
        NdmButton(
            if (waiting || form.page is PageState.Looking) t("add-waiting") else if (form.submitting || session.submitting) t("add-adding") else t("add-submit"),
            Modifier.fillMaxWidth().padding(horizontal = Space.x6, vertical = Space.x4),
            R.drawable.ic_arrow_down_to_line,
            Look.Primary,
            enabled = form.canSubmit && !form.submitting && !session.submitting && !waiting,
            onClick = onSubmit,
        )
    }
}

private fun SheetState.take(d: PageDownload): AddForm = setCaught(d.url, d.cookies, d.userAgent, d.referer)

/** What came of looking for files on a page, except for the list itself. */
@Composable
private fun PageLine(form: AddForm, onRetry: () -> Unit, onPictures: () -> Unit, onOpen: () -> Unit) {
    val state = form.page
    if (state is PageState.Looking) {
        if (state.video) Waiting("video-looking", "video-looking-slow") else Waiting("page-looking", "page-looking-slow")
    }
    val empty = state is PageState.Empty || (state is PageState.Listed && form.files !is FileList.Ready)
    if (!empty && state !is PageState.Failed) return
    Column(verticalArrangement = Arrangement.spacedBy(Space.x2)) {
        Text(
            if (state is PageState.Failed) textWith("page-failed", mapOf("reason" to state.reason)) else t("page-none"),
            Modifier.semantics { liveRegion = LiveRegionMode.Polite },
            if (state is PageState.Failed) colors.warn else colors.ink,
            style = Type.secondary,
        )
        NdmButton(t("page-open"), Modifier.fillMaxWidth(), R.drawable.ic_external_link, onClick = onOpen)
        if (state is PageState.Failed) TextAction(t("action-try-again"), R.drawable.ic_rotate_cw, onClick = onRetry)
        MorePictures(form, onPictures)
    }
}

/** A video sent in pieces: which quality to save, or why it cannot be saved. */
@Composable
private fun VideoLine(form: AddForm, onChoose: (UInt) -> Unit) {
    val c = colors
    when (val state = form.page) {
        is PageState.NoVideo -> Text(
            state.reason,
            Modifier.semantics { liveRegion = LiveRegionMode.Polite },
            c.warn,
            style = Type.secondary,
        )
        is PageState.Video -> Column {
            FileName(state.name, maxLines = 2)
            Text(state.length, color = c.inkMuted, style = Type.secondary)
            Text(t("video-quality"), Modifier.padding(top = Space.x4, bottom = Space.x2), c.inkMuted, style = Type.secondary)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(Space.x2), verticalArrangement = Arrangement.spacedBy(Space.x2)) {
                state.qualities.forEachIndexed { i, q -> Chip(q.label, q.chosen) { onChoose(i.toUInt()) } }
            }
            state.qualities.firstOrNull { it.chosen }?.size?.let {
                Text(it, Modifier.padding(top = Space.x2), c.inkMuted, style = Type.secondary)
            }
        }
        else -> {}
    }
}

@Composable
private fun MorePictures(form: AddForm, onShow: () -> Unit) {
    val n = (form.page as? PageState.Listed)?.pictures ?: return
    if (n > 0u) TextAction(textWith("page-pictures", mapOf("n" to n.toString())), R.drawable.ic_image, onClick = onShow)
}

/** Says what is on its way, and when the site is slow. */
@Composable
private fun Waiting(text: String, slowText: String) {
    val c = colors
    var slow by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) {
        delay(SLOW_MILLIS)
        slow = true
    }
    Row(
        Modifier.semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite },
        Arrangement.spacedBy(12.dp),
        Alignment.CenterVertically,
    ) {
        CircularProgressIndicator(Modifier.size(20.dp), c.accent, 2.dp)
        Text(t(if (slow) slowText else text), color = c.ink, style = Type.secondary)
    }
}

/** "Download on": this phone or one of the person's other devices. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun DownloadOn(form: AddForm, onPick: (String?) -> Unit) {
    val c = colors
    Column {
        Text(t("add-device"), Modifier.padding(bottom = Space.x2), c.inkMuted, style = Type.secondary)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(Space.x2), verticalArrangement = Arrangement.spacedBy(Space.x2)) {
            for (p in form.places) {
                Chip(
                    // Why it cannot be chosen, for one that is off.
                    if (p.available) p.name else "${p.name} · ${p.status}",
                    p.id == form.place,
                    icon = if (p.all) R.drawable.ic_layers else if (p.phone) R.drawable.ic_smartphone else R.drawable.ic_monitor,
                    enabled = p.available,
                ) { onPick(p.id) }
            }
        }
        if (form.together) {
            Text(t("add-device-all-help"), Modifier.padding(top = Space.x2), c.inkMuted, style = Type.secondary)
        } else if (form.place != null) {
            Text(t("add-device-there"), Modifier.padding(top = Space.x2), c.inkMuted, style = Type.secondary)
        }
    }
}

private fun whenText(f: AddForm): String = listOfNotNull(
    if (f.`when` == When.AT) f.atText else t("add-when-now"),
    if (f.unmetered) t("add-short-unmetered") else null,
    if (f.onPower) t("add-short-power") else null,
).joinToString(" · ")

/** The link, or the chosen file, with what will come of it. */
@Composable
private fun Source(form: AddForm, onLink: (String) -> Unit, onPaste: () -> Unit, onClear: () -> Unit, showHint: Boolean) {
    val c = colors
    val file = form.torrentFile
    Column {
        if (file != null) {
            Row(
                Modifier.fillMaxWidth().clip(RoundedCornerShape(Radius.md)).background(c.surface2).padding(start = 12.dp),
                Arrangement.spacedBy(12.dp),
                Alignment.CenterVertically,
            ) {
                KindTile(form.kind ?: FileKind.FOLDER, 32.dp)
                FileName(file, Modifier.weight(1f), Type.body)
                IconAction(R.drawable.ic_x, t("add-torrent-clear"), onClick = onClear)
            }
        } else {
            OutlinedTextField(
                form.link,
                onLink,
                Modifier.fillMaxWidth(),
                textStyle = Type.body,
                label = { Text(t("add-link"), style = Type.secondary) },
                placeholder = { Text(t("add-link-placeholder"), style = Type.body) },
                leadingIcon = {
                    val kind = form.kind
                    if (kind != null) KindTile(kind, 32.dp) else Glyph(R.drawable.ic_link, c.inkMuted)
                },
                trailingIcon = {
                    if (form.link.isEmpty()) {
                        TextAction(t("add-paste"), R.drawable.ic_copy, onClick = onPaste)
                    } else {
                        IconAction(R.drawable.ic_x, t("add-torrent-clear")) { onLink("") }
                    }
                },
                isError = form.hint?.tone == dev.ndm.core.Tone.DANGER,
                maxLines = 4,
                shape = RoundedCornerShape(Radius.md),
                keyboardOptions = KeyboardOptions(
                    KeyboardCapitalization.None,
                    autoCorrectEnabled = false,
                    keyboardType = KeyboardType.Uri,
                    imeAction = ImeAction.Done,
                ),
                colors = fieldColors(),
            )
        }
        if (showHint) form.hint?.let {
            Text(
                it.text,
                Modifier.widthIn().padding(top = 6.dp, start = Space.x1).semantics { liveRegion = LiveRegionMode.Polite },
                c.of(it.tone),
                style = Type.secondary,
            )
        }
    }
}
