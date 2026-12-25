package dev.ndm.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TriStateCheckbox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.toggleableState
import androidx.compose.ui.state.ToggleableState
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.ndm.android.Ndm
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import dev.ndm.core.Check
import dev.ndm.core.JobPicker
import dev.ndm.core.Pick
import dev.ndm.core.PickLine
import dev.ndm.core.PickOp
import kotlinx.coroutines.launch

/** Choosing files of a torrent that is in the list. */
@Composable
fun PickerScreen(ndm: Ndm, key: String, onBack: () -> Unit) {
    val c = colors
    var picker by remember { mutableStateOf<JobPicker?>(null) }
    var pick by remember { mutableStateOf<Pick?>(null) }
    LaunchedEffect(key) {
        val core = ndm.ready()
        val p = core.rowId(key)?.let { core.pickFiles(it) }
        if (p == null) onBack()
        picker = p
        pick = p?.now()
    }
    Column(Modifier.fillMaxSize().background(c.surface0).windowInsetsPadding(WindowInsets.safeDrawing)) {
        ScreenBar(t("pick-title"), onBack)
        val now = pick
        if (now == null) {
            Box(Modifier.fillMaxSize(), Alignment.Center) { CircularProgressIndicator(color = c.accent) }
            return
        }
        Card(Modifier.weight(1f).padding(horizontal = Space.x4)) {
            PickerList(now, Modifier.weight(1f)) { op -> pick = picker?.pick(op) }
        }
        NdmButton(
            now.saveLabel,
            Modifier.fillMaxWidth().padding(Space.x4),
            look = Look.Primary,
            enabled = now.canSave,
        ) {
            val p = picker ?: return@NdmButton
            ndm.scope.launch { p.save()?.let(ndm::say) }
            onBack()
        }
    }
}

/** The list itself, with search and "Select all": in the add sheet and on its own screen. */
@Composable
fun PickerList(pick: Pick, modifier: Modifier = Modifier, onPick: (PickOp) -> Unit) {
    val c = colors
    var query by rememberSaveable { mutableStateOf("") }
    Column(modifier, Arrangement.spacedBy(Space.x2)) {
        // A short list needs no search.
        if (pick.rows.size > 8 || pick.searching) {
            OutlinedTextField(
                query,
                {
                    query = it
                    onPick(PickOp.Query(it))
                },
                Modifier.fillMaxWidth(),
                textStyle = Type.body,
                placeholder = { Text(t("pick-search"), style = Type.body, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                leadingIcon = { Glyph(R.drawable.ic_search, c.inkMuted) },
                singleLine = true,
                shape = RoundedCornerShape(Radius.md),
                colors = fieldColors(),
            )
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(pick.summary, Modifier.weight(1f), c.inkMuted, style = Type.figure)
            if (pick.rows.size > 1) {
                // One button for both: with everything ticked only the way back makes sense.
                val all = pick.rows.all { it !is PickLine.File || it.selected }
                val label = if (all) "pick-none" else "pick-all"
                TextAction(t(if (pick.searching) "$label-shown" else label), if (all) R.drawable.ic_x else R.drawable.ic_check) {
                    onPick(PickOp.Shown(!all))
                }
            }
        }
        if (pick.rows.isEmpty()) Text(t("pick-nothing"), color = c.inkMuted, style = Type.body)
        LazyColumn(Modifier.weight(1f, fill = false)) {
            items(pick.rows, { if (it is PickLine.File) it.index.toLong() else (it as PickLine.Folder).path }) { line ->
                when (line) {
                    is PickLine.Folder -> Line(
                        name = line.path,
                        detail = line.summary,
                        state = when (line.check) {
                            Check.NONE -> ToggleableState.Off
                            Check.SOME -> ToggleableState.Indeterminate
                            Check.ALL -> ToggleableState.On
                        },
                        first = line.first,
                        canFirst = !pick.web,
                        folder = true,
                        onFirst = { onPick(PickOp.FolderFirst(line.path)) },
                        onClick = { onPick(PickOp.Folder(line.path)) },
                    )
                    is PickLine.File -> Line(
                        name = line.name,
                        detail = if (line.there) "${line.size} · ${t("pick-there")}" else line.size,
                        state = ToggleableState(line.selected),
                        first = line.first,
                        canFirst = !pick.web,
                        enabled = !line.there,
                        indent = line.indent,
                        onFirst = { onPick(PickOp.First(line.index)) },
                        onRange = { onPick(PickOp.File(line.index, true)) },
                        onClick = { onPick(PickOp.File(line.index, false)) },
                        tile = { KindTile(line.kind, 32.dp) },
                    )
                }
            }
            if (pick.rows.size > 8) {
                item { Text(t(if (pick.web) "page-pick-hint" else "pick-hint"), Modifier.padding(vertical = Space.x2), c.inkMuted, style = Type.secondary) }
            }
        }
    }
}

@Composable
private fun Line(
    name: String,
    detail: String,
    state: ToggleableState,
    first: Boolean,
    onFirst: () -> Unit,
    onClick: () -> Unit,
    canFirst: Boolean = true,
    folder: Boolean = false,
    indent: Boolean = false,
    enabled: Boolean = true,
    onRange: (() -> Unit)? = null,
    tile: @Composable () -> Unit = {},
) {
    val c = colors
    Row(
        Modifier
            .fillMaxWidth()
            .combinedClickable(enabled = enabled, onLongClick = onRange, onClick = onClick)
            .semantics(mergeDescendants = true) { toggleableState = state }
            .heightIn(min = 56.dp)
            .padding(start = if (indent) Space.x4 else 0.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        TriStateCheckbox(state, null, enabled = enabled)
        Spacer(Modifier.width(10.dp))
        tile()
        if (!folder) Spacer(Modifier.width(10.dp))
        Column(Modifier.weight(1f)) {
            // Files of one page are often told apart by the middle of their names.
            FileName(name, style = if (folder) Type.heading else Type.body, maxLines = 2)
            if (detail.isNotEmpty()) Text(detail, color = c.inkMuted, style = Type.figure)
        }
        if (enabled && canFirst) {
            // The mark, not only its colour, says that it is on: a filled ground.
            IconAction(
                R.drawable.ic_arrow_up,
                "${t("pick-first")}: $name",
                if (first) c.accent else c.lineStrong,
                Modifier
                    .semantics { selected = first }
                    .background(if (first) c.accentSoft else c.surface1, RoundedCornerShape(Radius.sm)),
                onClick = onFirst,
            )
        }
    }
}
