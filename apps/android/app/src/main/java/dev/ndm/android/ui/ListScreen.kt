package dev.ndm.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.ndm.android.Ndm
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import dev.ndm.core.Action
import dev.ndm.core.Filter
import dev.ndm.core.othersInList
import dev.ndm.core.Row as DownloadRow

/** The downloads: what moves, what waits, what is there. */
@Composable
fun ListScreen(ndm: Ndm, onOpen: (DownloadRow) -> Unit, onAct: (ULong, Action) -> Unit, onAdd: () -> Unit, go: (Screen) -> Unit) {
    val c = colors
    val list by ndm.list.collectAsStateWithLifecycle()
    val speed by ndm.speed.collectAsStateWithLifecycle()
    val openError by ndm.openError.collectAsStateWithLifecycle()
    val devices by ndm.devices.collectAsStateWithLifecycle()
    var searching by rememberSaveable { mutableStateOf(false) }
    var query by rememberSaveable { mutableStateOf("") }
    val scroll = rememberLazyListState()
    val state = list
    // The others' downloads; which of them belong here is decided in Rust.
    val remote = devices?.downloads.orEmpty()
    val chosen = state?.header?.filters?.firstOrNull { it.selected }?.filter ?: Filter.ALL
    val others = remember(remote, chosen, query) { othersInList(remote, chosen, query) }
    val othersDownloading = remember(remote) { othersInList(remote, Filter.DOWNLOADING, "").isNotEmpty() }
    DisposableEffect(Unit) {
        ndm.watchOthers(true)
        onDispose { ndm.watchOthers(false) }
    }

    fun search(text: String) {
        query = text
        ndm.run { it.setQuery(text) }
    }
    // The engine starts without a search; after a restart of the process tell it again.
    LaunchedEffect(Unit) { if (query.isNotEmpty()) search(query) }
    BackHandler(searching) {
        searching = false
        search("")
    }

    Box(Modifier.fillMaxSize().background(c.surface0)) {
        LazyColumn(
            Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal)),
            scroll,
            contentPadding = PaddingValues(
                // The last row can be scrolled clear of the add button.
                bottom = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding() + 96.dp,
            ),
        ) {
            item(key = "head", contentType = "head") {
                // Not as the list's own padding, which would not know what the page's bar took.
                Column(Modifier.windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Top))) {
                    if (searching) {
                        SearchField(query, t("search-placeholder"), ::search) {
                            searching = false
                            search("")
                        }
                    } else {
                        Head({ searching = true }, go)
                    }
                    AnimatedVisibility(
                        speed != null && !searching,
                        enter = fadeIn() + expandVertically(),
                        exit = fadeOut() + shrinkVertically(),
                    ) {
                        // Keeps its last numbers while it folds away.
                        var last by remember { mutableStateOf(speed) }
                        if (speed != null) last = speed
                        last?.let { SpeedCard(it, Modifier.padding(start = Space.x4, end = Space.x4, bottom = Space.x4)) }
                    }
                }
            }
            // With only the others' downloads left there must still be a way out of a filter.
            if (state != null && (state.rows.isNotEmpty() || (othersDownloading && chosen != Filter.ALL))) {
                item(key = "filters", contentType = "filters") {
                    LazyRow(
                        contentPadding = PaddingValues(horizontal = Space.x4),
                        horizontalArrangement = Arrangement.spacedBy(Space.x2),
                    ) {
                        // A filter without downloads only takes room, unless it is the one chosen.
                        // Counts are of this phone; "Downloading" also leads to the others'.
                        val shown = state.header.filters.filter {
                            it.count > 0uL || it.selected || it.filter == Filter.ALL ||
                                (it.filter == Filter.DOWNLOADING && othersDownloading)
                        }
                        items(shown, { it.filter }) { f ->
                            // Not "0" over a list that has rows.
                            val count = f.countText.takeUnless { f.filter == Filter.DOWNLOADING && f.count == 0uL && othersDownloading }
                            Chip(f.label, f.selected, count, alert = f.filter == Filter.FAILED && !f.selected) {
                                ndm.run { it.setFilter(f.filter) }
                            }
                        }
                    }
                }
                item(key = "bulk", contentType = "bulk") {
                    val bulk = state.header.bulk
                    Row(
                        Modifier.fillMaxWidth().padding(start = Space.x6, end = Space.x2, top = Space.x1).heightIn(min = 48.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        // Right above the others' downloads, "nothing" has to say where.
                        val summary = if (state.header.active == 0u && others.isNotEmpty()) t("list-idle-here") else state.header.summary
                        Text(summary, Modifier.weight(1f), c.inkMuted, style = Type.figure)
                        if (!bulk.disabled) {
                            TextAction(bulk.label, if (bulk.resume) R.drawable.ic_play else R.drawable.ic_pause) {
                                ndm.run { core -> core.bulk(bulk.resume)?.let(ndm::say) }
                            }
                        }
                    }
                }
            }
            val ids = state?.ids.orEmpty()
            // This phone's list has no sections: it is newest first. The others' downloads go
            // before the first finished one, so what is still to come stays together.
            val split = if (others.isEmpty()) {
                ids.size
            } else {
                ids.indexOfFirst { id -> state?.rows?.get(id)?.let { !it.showBar && it.fix == null } == true }
                    .let { if (it < 0) ids.size else it }
            }
            // Together the rows are one panel on the ground.
            fun own(part: List<ULong>) {
                itemsIndexed(part, { _, id -> id.toLong() }, { _, _ -> "row" }) { i, id ->
                    state?.rows?.get(id)?.let { row ->
                        val shape = panelShape(i == 0, i == part.lastIndex)
                        RowItem(row, shape, Modifier.animateItem(), { onOpen(row) }) { onAct(row.id, it) }
                    }
                }
            }
            own(ids.subList(0, split))
            if (others.isNotEmpty()) {
                item(key = "others", contentType = "others") {
                    Text(
                        t("devices-downloads"),
                        Modifier
                            .padding(start = Space.x6, end = Space.x6, top = if (split > 0) Space.x4 else Space.x2, bottom = Space.x2)
                            .semantics { heading() },
                        c.inkMuted,
                        style = Type.secondary.copy(fontWeight = Type.heading.fontWeight),
                    )
                }
                itemsIndexed(others, { _, r -> "${r.device}/${r.key}" }, { _, _ -> "remote" }) { i, r ->
                    RemoteItem(
                        r,
                        Modifier
                            .animateItem()
                            .fillMaxWidth()
                            .padding(horizontal = Space.x4)
                            .clip(panelShape(i == 0, i == others.lastIndex))
                            .background(c.surface1)
                            .clickable(onClickLabel = t("devices-title"), role = Role.Button) { go(Screen.Devices) }
                            .padding(start = 12.dp, top = 12.dp, bottom = 12.dp),
                        onToggle = {
                            ndm.run { core -> core.controlRemote(r.device, r.key, r.pause == true)?.let(ndm::say) }
                        },
                    )
                }
                if (split < ids.size) item(key = "others-end") { Spacer(Modifier.height(Space.x4)) }
            }
            own(ids.subList(split, ids.size))
            // Not "nothing yet" under a list of the others' downloads.
            val empty = state?.header?.empty?.takeIf { others.isEmpty() }
            if (empty != null) {
                item(key = "empty") {
                    EmptyState(
                        empty,
                        if (query.isNotEmpty()) R.drawable.ic_search else R.drawable.ic_inbox,
                        if (empty.first) Modifier.fillParentMaxHeight(0.75f) else Modifier,
                    ) {
                        if (empty.first) {
                            NdmButton(t("action-add"), icon = R.drawable.ic_plus, look = Look.Primary, onClick = onAdd)
                            if (devices?.paired != true) {
                                Spacer(Modifier.height(Space.x2))
                                NdmButton(t("empty-all-computer"), icon = R.drawable.ic_monitor) { go(Screen.Devices) }
                            }
                        }
                    }
                }
            }
            openError?.let { reason ->
                item(key = "error") {
                    Note(reason, R.drawable.ic_circle_alert, c.danger, c.dangerSoft, Modifier.padding(Space.x4))
                }
            }
        }
        // The empty screen has its own button.
        if (state != null && (state.header.empty?.first != true || others.isNotEmpty())) {
            val small by remember { derivedStateOf { scroll.firstVisibleItemIndex > 0 } }
            AddButton(small, Modifier.align(Alignment.BottomEnd), onAdd)
        }
    }
}

@Composable
private fun Head(onSearch: () -> Unit, go: (Screen) -> Unit) {
    val c = colors
    Row(
        Modifier.fillMaxWidth().padding(start = Space.x6, end = Space.x2, top = Space.x2, bottom = Space.x2),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // One line: on a narrow screen or with large text it shrinks, and never breaks in the word.
        BasicText(
            t("header-title"),
            Modifier.weight(1f).semantics { heading() },
            Type.title.copy(color = c.ink),
            maxLines = 1,
            softWrap = false,
            autoSize = TextAutoSize.StepBased(minFontSize = 14.sp, maxFontSize = Type.title.fontSize),
        )
        IconAction(R.drawable.ic_search, t("search-label"), c.ink, onClick = onSearch)
        IconAction(R.drawable.ic_monitor, t("devices-title"), c.ink) { go(Screen.Devices) }
        IconAction(R.drawable.ic_globe, t("browser-label"), c.ink) { Browser.open(null) }
        Box {
            var menu by remember { mutableStateOf(false) }
            IconAction(R.drawable.ic_more, t("action-more"), c.ink) { menu = true }
            DropdownMenu(menu, { menu = false }, shape = RoundedCornerShape(Radius.md), containerColor = c.surface1) {
                val items = listOf(
                    Triple("sidebar-history", R.drawable.ic_history, Screen.History),
                    Triple("sidebar-settings", R.drawable.ic_settings, Screen.Settings),
                )
                for ((label, icon, screen) in items) {
                    DropdownMenuItem(
                        { Text(t(label), color = c.ink, style = Type.body) },
                        leadingIcon = { Glyph(icon, c.inkMuted) },
                        onClick = {
                            menu = false
                            go(screen)
                        },
                    )
                }
            }
        }
    }
}

@Composable
fun SearchField(query: String, hint: String, onChange: (String) -> Unit, onClose: () -> Unit) {
    val c = colors
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    OutlinedTextField(
        query,
        onChange,
        Modifier.fillMaxWidth().padding(Space.x4).focusRequester(focus),
        textStyle = Type.body,
        placeholder = { Text(hint, style = Type.body) },
        leadingIcon = { Glyph(R.drawable.ic_search, c.inkMuted) },
        trailingIcon = { IconAction(R.drawable.ic_x, t("search-clear"), onClick = onClose) },
        singleLine = true,
        shape = RoundedCornerShape(Radius.md),
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
        colors = fieldColors(),
    )
}

@Composable
fun fieldColors() = OutlinedTextFieldDefaults.colors(
    focusedContainerColor = colors.surface1,
    unfocusedContainerColor = colors.surface1,
    disabledContainerColor = colors.surface2,
    errorContainerColor = colors.surface1,
    unfocusedPlaceholderColor = colors.inkMuted,
    focusedPlaceholderColor = colors.inkMuted,
)

@Composable
fun TextAction(label: String, icon: Int, modifier: Modifier = Modifier, onClick: () -> Unit) {
    Surface(onClick, modifier, shape = RoundedCornerShape(Radius.sm), color = androidx.compose.ui.graphics.Color.Transparent) {
        Row(
            Modifier.heightIn(min = 48.dp).padding(horizontal = 12.dp),
            Arrangement.spacedBy(6.dp),
            Alignment.CenterVertically,
        ) {
            Glyph(icon, colors.accent, 16.dp)
            Text(label, color = colors.accent, style = Type.secondary.copy(fontWeight = Type.heading.fontWeight))
        }
    }
}

@Composable
private fun AddButton(small: Boolean, modifier: Modifier, onAdd: () -> Unit) {
    val c = colors
    val label = t("action-add")
    Surface(
        onAdd,
        modifier
            .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Bottom + WindowInsetsSides.Horizontal))
            .padding(Space.x4)
            .shadow(10.dp, RoundedCornerShape(Radius.lg), spotColor = c.accent, ambientColor = c.accent)
            .semantics(mergeDescendants = true) {
                contentDescription = label
                role = Role.Button
            },
        shape = RoundedCornerShape(Radius.lg),
        color = c.accent,
        contentColor = c.onAccent,
    ) {
        Row(Modifier.heightIn(min = 56.dp).padding(horizontal = 18.dp), verticalAlignment = Alignment.CenterVertically) {
            Glyph(R.drawable.ic_plus, c.onAccent, 22.dp)
            AnimatedVisibility(!small) {
                Text(label, Modifier.padding(start = 10.dp).clearAndSetSemantics {}, style = Type.heading, maxLines = 1)
            }
        }
    }
}

fun panelShape(first: Boolean, last: Boolean): Shape {
    val top = if (first) Radius.lg else 0.dp
    val bottom = if (last) Radius.lg else 0.dp
    return RoundedCornerShape(top, top, bottom, bottom)
}

/** One download. A tap opens it; a long press or "More" shows what can be done. */
@Composable
private fun RowItem(row: DownloadRow, shape: Shape, modifier: Modifier, onOpen: () -> Unit, onAct: (Action) -> Unit) {
    val c = colors
    var menu by remember { mutableStateOf(false) }
    val haptic = LocalHapticFeedback.current
    Row(
        modifier
            .fillMaxWidth()
            .padding(horizontal = Space.x4)
            .clip(shape)
            .background(c.surface1)
            .combinedClickable(
                onLongClickLabel = t("action-more"),
                onLongClick = {
                    haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                    menu = true
                },
                role = Role.Button,
                onClick = onOpen,
            )
            .padding(start = 12.dp, top = 12.dp, bottom = 12.dp),
        verticalAlignment = Alignment.Top,
    ) {
        KindTile(row.kind, modifier = Modifier.padding(top = 2.dp))
        Spacer(Modifier.width(12.dp))
        Column(Modifier.weight(1f)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                FileName(
                    row.name,
                    // TalkBack reads the row's own sentence instead of its pieces.
                    Modifier.weight(1f, fill = false).semantics { contentDescription = row.label },
                )
                if (row.play) {
                    val play = row.menu.first { it.action == Action.PLAY }
                    IconAction(R.drawable.ic_watch, play.label, c.accent, Modifier.size(width = 40.dp, height = 28.dp)) {
                        onAct(Action.PLAY)
                    }
                }
            }
            if (row.moving) {
                // Always one line: the time left changes length, and the card must not jump with
                // it. What comes before it (the site, the parts) is cut short instead.
                val cut = (row.secondary.size - 2).coerceAtLeast(0)
                Row(Modifier.clearAndSetSemantics {}) {
                    Text(
                        row.secondary.take(cut).styled(c),
                        Modifier.weight(1f, fill = false),
                        style = Type.secondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        row.secondary.drop(cut).styled(c),
                        style = Type.secondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            } else {
                Row(Modifier.clearAndSetSemantics {}, Arrangement.spacedBy(Space.x2)) {
                    Text(
                        row.secondary.styled(c),
                        Modifier.weight(1f),
                        style = Type.secondary,
                        maxLines = if (row.fix != null) 3 else 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                    // With a bar the size stands below it.
                    if (!row.showBar && row.fix == null) Text(row.figure, color = c.inkMuted, style = Type.figure, maxLines = 1)
                }
            }
            if (row.showBar) {
                SegmentBar(row.segments, row.moving, Modifier.padding(top = 8.dp, bottom = 5.dp))
                // Nothing is known of a download that has not begun.
                if (row.figure.isNotEmpty()) Row(Modifier.fillMaxWidth().clearAndSetSemantics {}, Arrangement.spacedBy(Space.x2)) {
                    Text(row.figure, Modifier.weight(1f), c.inkMuted, style = Type.figure, maxLines = 1)
                    Text(row.speed, color = c.ink, style = Type.figure, maxLines = 1)
                    Text(row.percent, color = if (row.moving) c.accent else c.inkMuted, style = Type.figure, maxLines = 1)
                }
            }
            row.fix?.let { fix ->
                NdmButton(fix.label, Modifier.padding(top = 10.dp), fix.action.icon()) { onAct(fix.action) }
            }
        }
        row.toggle?.let { IconAction(it.action.icon(), "${it.label}: ${row.name}", c.ink) { onAct(it.action) } }
        Box {
            IconAction(R.drawable.ic_more, "${t("action-more")}: ${row.name}") { menu = true }
            ActionMenu(menu, row.menu, { menu = false }, onAct)
        }
    }
}
