package dev.ndm.android.ui

import android.content.ClipData
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.ndm.android.Ndm
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import dev.ndm.core.Action
import dev.ndm.core.Confirm
import dev.ndm.core.History
import dev.ndm.core.HistoryAction
import dev.ndm.core.HistoryFilter
import dev.ndm.core.HistoryRow
import dev.ndm.core.Outcome
import dev.ndm.core.textWith
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Everything that ended, by day. */
@Composable
fun HistoryScreen(ndm: Ndm, onOpen: (String) -> Unit, onAct: (ULong, Action) -> Unit, onBack: () -> Unit) {
    val c = colors
    var filter by rememberSaveable { mutableStateOf(HistoryFilter.ALL) }
    var searching by rememberSaveable { mutableStateOf(false) }
    var query by rememberSaveable { mutableStateOf("") }
    var clearing by remember { mutableStateOf(false) }
    val changed by ndm.changed.collectAsStateWithLifecycle()
    val history by produceState<History?>(null, filter, query, changed) {
        value = withContext(Dispatchers.Default) { ndm.ready().history(filter, query) }
    }
    val h = history
    Column(Modifier.fillMaxSize().background(c.surface0).windowInsetsPadding(barInsets)) {
        if (searching) {
            SearchField(query, t("history-search"), { query = it }) {
                searching = false
                query = ""
            }
        } else {
            ScreenBar(t("history-title"), onBack) {
                if (h != null && h.total > 0u) {
                    IconAction(R.drawable.ic_search, t("history-search"), c.ink) { searching = true }
                    IconAction(R.drawable.ic_list_x, t("history-clear"), c.ink) { clearing = true }
                }
            }
        }
        if (h == null) return
        LazyColumn {
            if (h.total > 0u) {
                item {
                    LazyRow(contentPadding = PaddingValues(horizontal = Space.x4), horizontalArrangement = Arrangement.spacedBy(Space.x2)) {
                        items(h.chips) { chip -> Chip(chip.label, chip.selected) { filter = chip.filter } }
                    }
                }
            }
            h.empty?.let { item { EmptyState(it, R.drawable.ic_history) } }
            for (day in h.days) {
                item {
                    Text(
                        day.title,
                        Modifier.padding(start = Space.x6, top = Space.x6, bottom = Space.x2).semantics { heading() },
                        c.inkMuted,
                        style = Type.secondary.copy(fontWeight = Type.heading.fontWeight),
                    )
                }
                itemsIndexed(day.rows, { _, row -> row.key }) { i, row ->
                    Entry(ndm, row, panelShape(i == 0, i == day.rows.lastIndex), { onOpen(row.key) }) { onAct(row.id, it) }
                }
            }
            item { BottomRoom() }
        }
    }
    if (clearing && h != null) {
        ConfirmDialog(
            Confirm(
                t("history-clear-title"),
                textWith("history-clear-body", mapOf("count" to h.total.toString())),
                t("history-clear-confirm"),
                t("history-clear-cancel"),
                danger = true,
            ),
            { clearing = false },
        ) {
            clearing = false
            ndm.run { it.clearHistory() }
        }
    }
}

@Composable
private fun Entry(ndm: Ndm, row: HistoryRow, shape: Shape, onOpen: () -> Unit, onAct: (Action) -> Unit) {
    val c = colors
    var menu by remember { mutableStateOf(false) }
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    Row(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = Space.x4)
            .clip(shape)
            .background(c.surface1)
            .clickable(role = Role.Button, onClick = onOpen)
            .padding(start = 12.dp, top = 10.dp, bottom = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        KindTile(row.kind)
        Spacer(Modifier.width(12.dp))
        Column(Modifier.weight(1f)) {
            FileName(row.name)
            Text(row.detail, color = c.inkMuted, style = Type.figure, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Spacer(Modifier.height(2.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                val (icon, ink) = when (row.outcome) {
                    Outcome.DONE -> R.drawable.ic_circle_check to c.ok
                    Outcome.FAILED -> R.drawable.ic_circle_alert to c.danger
                    Outcome.CANCELLED -> R.drawable.ic_x to c.inkMuted
                }
                Glyph(icon, ink, 15.dp, Modifier.padding(top = 2.dp))
                Text(row.outcomeText, color = ink, style = Type.secondary, maxLines = 3, overflow = TextOverflow.Ellipsis)
            }
        }
        Box {
            IconAction(R.drawable.ic_more, "${t("action-more")}: ${row.name}") { menu = true }
            DropdownMenu(menu, { menu = false }, shape = RoundedCornerShape(Radius.md), containerColor = c.surface1) {
                for (item in row.actions) {
                    DropdownMenuItem(
                        { Text(item.label, color = c.ink, style = Type.body) },
                        leadingIcon = { Glyph(item.action.icon(), c.inkMuted) },
                        onClick = {
                            menu = false
                            when (item.action) {
                                HistoryAction.OPEN -> onAct(Action.OPEN)
                                HistoryAction.SHOW_IN_FOLDER -> onAct(Action.SHOW_IN_FOLDER)
                                HistoryAction.REMOVE -> onAct(Action.REMOVE)
                                HistoryAction.COPY_LINK -> scope.launch {
                                    clipboard.setClipEntry(ClipEntry(ClipData.newPlainText("link", row.link)))
                                }
                                HistoryAction.DOWNLOAD_AGAIN -> ndm.run { it.downloadAgain(row.key)?.let(ndm::say) }
                            }
                        },
                    )
                }
            }
        }
    }
}

private fun HistoryAction.icon() = when (this) {
    HistoryAction.OPEN -> R.drawable.ic_external_link
    HistoryAction.SHOW_IN_FOLDER -> R.drawable.ic_folder_open
    HistoryAction.COPY_LINK -> R.drawable.ic_copy
    HistoryAction.DOWNLOAD_AGAIN -> R.drawable.ic_rotate_cw
    HistoryAction.REMOVE -> R.drawable.ic_list_x
}
