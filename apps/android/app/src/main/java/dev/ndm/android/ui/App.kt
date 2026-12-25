package dev.ndm.android.ui

import android.app.DownloadManager
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.webkit.MimeTypeMap
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Snackbar
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.compose.ui.zIndex
import dev.ndm.android.Ndm
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.NdmTheme
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.colors
import dev.ndm.core.ActResult
import dev.ndm.core.Action
import dev.ndm.core.Confirm
import dev.ndm.core.OpenTarget
import kotlinx.coroutines.launch

/** Where the person is. Downloads are named by key: row numbers change with each start. */
sealed interface Screen {
    data object List : Screen

    data object History : Screen

    data object Settings : Screen

    data object Devices : Screen

    data object Licences : Screen

    data class Details(val key: String) : Screen

    data class Files(val key: String) : Screen
}

private val screensSaver = listSaver<List<Screen>, String>(
    save = { stack ->
        stack.map {
            when (it) {
                Screen.List -> "list"
                Screen.History -> "history"
                Screen.Settings -> "settings"
                Screen.Devices -> "devices"
                Screen.Licences -> "licences"
                is Screen.Details -> "details:${it.key}"
                is Screen.Files -> "files:${it.key}"
            }
        }
    },
    restore = { saved ->
        saved.map {
            when (it.substringBefore(':')) {
                "history" -> Screen.History
                "settings" -> Screen.Settings
                "devices" -> Screen.Devices
                "licences" -> Screen.Licences
                "details" -> Screen.Details(it.substringAfter(':'))
                "files" -> Screen.Files(it.substringAfter(':'))
                else -> Screen.List
            }
        }
    },
)

private class Question(val confirm: Confirm, val yes: () -> Unit)

@Composable
fun App(
    ndm: Ndm,
    sheets: Sheets,
    /** A sheet was closed, or added something. */
    onSheetClosed: () -> Unit,
    askNotifications: () -> Unit,
) = NdmTheme {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val snack = remember { SnackbarHostState() }
    var stack by rememberSaveable(stateSaver = screensSaver) { mutableStateOf(listOf<Screen>(Screen.List)) }
    var question by remember { mutableStateOf<Question?>(null) }

    fun go(s: Screen) {
        stack = stack + s
    }

    fun back() {
        if (stack.size > 1) stack = stack.dropLast(1)
    }

    LaunchedEffect(Unit) {
        ndm.messages.collect {
            snack.currentSnackbarData?.dismiss()
            launch { snack.showSnackbar(it, duration = SnackbarDuration.Long) }
        }
    }

    fun handle(result: ActResult, again: () -> Unit) {
        when (result) {
            ActResult.Ok -> {}
            is ActResult.Ask -> question = Question(result.confirm, again)
            is ActResult.Say -> ndm.say(result.text)
            is ActResult.Open -> if (!open(context, result.target)) ndm.say(t(if (result.target.mime != null) "no-player" else "no-app"))
            is ActResult.Share -> share(context, result.targets)
            is ActResult.Folder -> if (!showFolder(context, result.treeUri)) ndm.say(t("no-app"))
            is ActResult.Trashed -> scope.launch {
                snack.currentSnackbarData?.dismiss()
                val r = snack.showSnackbar(result.text, t("bar-undo"), duration = SnackbarDuration.Long)
                ndm.run { if (r == SnackbarResult.ActionPerformed) it.undoTrash(result.key) else it.finishTrash(result.key) }
            }
        }
    }

    fun act(id: ULong, action: Action, confirmed: Boolean = false) {
        scope.launch { handle(ndm.ready().act(id, action, confirmed)) { act(id, action, true) } }
    }

    BackHandler(stack.size > 1) { back() }

    // A sheet goes over the browser, for what was chosen there or for a link shared meanwhile.
    // Closed without adding, it gives way to the page again.
    val session = sheets.session
    val picked = Browser.picked
    LaunchedEffect(session?.id, picked) {
        if (picked != null) {
            Browser.takePicked()?.let {
                sheets.open(it, fromPage = true)
                sheets.toPage = true
            }
        } else if (session != null && Browser.shown) {
            sheets.toPage = true
            Browser.cover()
        }
    }
    // The page was left for the downloads, or closed: what was set for it goes with it.
    LaunchedEffect(Browser.shown, session == null, picked == null) {
        if (!Browser.shown && sheets.session == null && Browser.picked == null) sheets.dropParked()
    }
    LaunchedEffect(sheets.added) {
        if (sheets.added) {
            sheets.added = false
            stack = listOf(Screen.List)
            Browser.dropBlank()
            onSheetClosed()
        }
    }

    // The page's bar names its host, and a sheet from the page its link.
    NoRecents(Browser.kept || Browser.shown || sheets.toPage || sheets.session?.fromPage == true)

    val bar = rememberAdBar(stack.last())
    val ads = bar.open && !Browser.holdsAds
    val pageBar = Browser.kept && !Browser.shown
    // Each bar takes the system's room at its end of the window off what is between them. The
    // page's is at the top, well away from the ad: its button to close the page must not be
    // where a finger that slips opens an ad.
    val top = if (pageBar) WindowInsets.safeDrawing.asPaddingValues().calculateTopPadding() else 0.dp
    val bottom = if (ads) adBarHeight() + 1.dp + WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding() else 0.dp
    Column(Modifier.fillMaxSize()) {
        if (pageBar) PageBar()
        Box(Modifier.weight(1f).consumeWindowInsets(PaddingValues(top = top, bottom = bottom))) {
            AnimatedContent(
                stack,
                transitionSpec = {
                    // Deeper comes from the right, back returns to the right.
                    val forward = targetState.size >= initialState.size
                    val way = if (forward) 1 else -1
                    (slideInHorizontally { way * it / 6 } + fadeIn()) togetherWith (slideOutHorizontally { -way * it / 6 } + fadeOut())
                },
                contentKey = { it.last() },
                label = "screen",
            ) { shown ->
                when (val screen = shown.last()) {
                    Screen.List -> ListScreen(ndm, { go(Screen.Details(it.key)) }, { id, a -> act(id, a) }, { sheets.open(AddStart.Empty) }, ::go)
                    Screen.History -> HistoryScreen(ndm, { go(Screen.Details(it)) }, { id, a -> act(id, a) }, ::back)
                    Screen.Settings -> SettingsScreen(ndm, askNotifications, { go(Screen.Licences) }, ::back)
                    Screen.Licences -> LicencesScreen(::back)
                    Screen.Devices -> DevicesScreen(ndm, ::back) { go(Screen.Settings) }
                    is Screen.Details -> DetailsScreen(
                        ndm,
                        screen.key,
                        { id, a -> act(id, a) },
                        { id, file -> scope.launch { handle(ndm.ready().playFile(id, file)) {} } },
                        { go(Screen.Files(screen.key)) },
                        ::back,
                    )
                    is Screen.Files -> PickerScreen(ndm, screen.key, ::back)
                }
            }
            // Above the add button, where there is one.
            val lift = if (stack.last() == Screen.List) 76.dp else 0.dp
            SnackbarHost(
                snack,
                Modifier.align(Alignment.BottomCenter).zIndex(1f).navigationBarsPadding().padding(Space.x2).padding(bottom = lift),
            ) {
                Snackbar(
                    it,
                    shape = RoundedCornerShape(Radius.md),
                    containerColor = colors.ink,
                    contentColor = colors.onInk,
                    actionColor = colors.accentSoft,
                )
            }
        }
        if (ads) AdBar(bar)
    }

    if (Browser.shown) {
        PageView(
            onHide = {
                stack = listOf(Screen.List)
                Browser.hide()
            },
        )
    }

    question?.let { q ->
        ConfirmDialog(q.confirm, { question = null }) {
            question = null
            q.yes()
        }
    }
    BackgroundPrompt()
    if (session != null) {
        AddSheet(
            ndm,
            session,
            onOpenPage = {
                sheets.leaveForPage()
                Browser.open(it)
            },
            onSubmit = { sheets.submit(session) },
            onClose = {
                if (sheets.close()) Browser.show()
                onSheetClosed()
            },
        )
    }
}

private fun mimeOf(target: OpenTarget): String = target.mime
    ?: MimeTypeMap.getSingleton().getMimeTypeFromExtension(target.name.substringAfterLast('.', "").lowercase())
    ?: "application/octet-stream"

internal fun Context.tryStart(intent: Intent): Boolean = try {
    startActivity(intent)
    true
} catch (_: ActivityNotFoundException) {
    false
} catch (_: SecurityException) {
    false
}

private fun open(context: Context, target: OpenTarget): Boolean = context.tryStart(
    Intent(Intent.ACTION_VIEW)
        .setDataAndType(Uri.parse(target.uri), mimeOf(target))
        .putExtra(Intent.EXTRA_TITLE, target.name)
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION),
)

private fun share(context: Context, targets: List<OpenTarget>) {
    if (targets.isEmpty()) return
    val uris = targets.map { Uri.parse(it.uri) }
    val types = targets.map(::mimeOf).distinct()
    val send = if (uris.size == 1) {
        Intent(Intent.ACTION_SEND).putExtra(Intent.EXTRA_STREAM, uris[0])
    } else {
        Intent(Intent.ACTION_SEND_MULTIPLE).putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(uris))
    }
    send.putExtra(Intent.EXTRA_TITLE, targets.joinToString { it.name })
    send.type = types.singleOrNull() ?: "*/*"
    send.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    // The clip carries the permission to read all of them.
    send.clipData = ClipData.newRawUri(null, uris[0]).apply { uris.drop(1).forEach { addItem(ClipData.Item(it)) } }
    context.tryStart(Intent.createChooser(send, null))
}

private fun showFolder(context: Context, tree: String): Boolean {
    if (tree.isEmpty()) return context.tryStart(Intent(DownloadManager.ACTION_VIEW_DOWNLOADS))
    val uri = Uri.parse(tree)
    val folder = DocumentsContract.buildDocumentUriUsingTree(uri, DocumentsContract.getTreeDocumentId(uri))
    return context.tryStart(
        Intent(Intent.ACTION_VIEW)
            .setDataAndType(folder, DocumentsContract.Document.MIME_TYPE_DIR)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION),
    )
}
