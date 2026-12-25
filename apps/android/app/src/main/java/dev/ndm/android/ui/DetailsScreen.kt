package dev.ndm.android.ui

import android.content.ClipData
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.ndm.android.Ndm
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import dev.ndm.android.ui.theme.of
import dev.ndm.core.Action
import dev.ndm.core.Details
import dev.ndm.core.FileLine
import dev.ndm.core.Limits
import dev.ndm.core.Piece
import dev.ndm.core.Segment
import kotlinx.coroutines.launch

/** One download: how far it is, piece by piece, and what can be done with it. */
@Composable
fun DetailsScreen(
    ndm: Ndm,
    key: String,
    onAct: (ULong, Action) -> Unit,
    onPlayFile: (ULong, UInt) -> Unit,
    onFiles: () -> Unit,
    onBack: () -> Unit,
) {
    val details by ndm.details.collectAsStateWithLifecycle()
    DisposableEffect(key) {
        // By key: row numbers are new after each start of the process.
        ndm.run { core -> core.rowId(key).let { ndm.showDetails(it) } }
        onDispose { ndm.showDetails(null) }
    }
    val d = details
    // The download left the list while it was on screen.
    var seen by remember(key) { mutableStateOf(false) }
    LaunchedEffect(d) {
        if (d != null) seen = true else if (seen) onBack()
    }
    Column(Modifier.fillMaxSize().background(colors.surface0).windowInsetsPadding(barInsets)) {
        var menu by remember { mutableStateOf(false) }
        ScreenBar("", onBack) {
            if (d != null && d.menu.isNotEmpty()) {
                Box {
                    IconAction(R.drawable.ic_more, t("action-more"), colors.ink) { menu = true }
                    ActionMenu(menu, d.menu, { menu = false }) { onAct(d.id, it) }
                }
            }
        }
        if (d == null) {
            Box(Modifier.fillMaxSize(), Alignment.Center) { CircularProgressIndicator(color = colors.accent) }
        } else {
            Content(ndm, d, onAct, onPlayFile, onFiles)
        }
    }
}

@Composable
private fun Content(
    ndm: Ndm,
    d: Details,
    onAct: (ULong, Action) -> Unit,
    onPlayFile: (ULong, UInt) -> Unit,
    onFiles: () -> Unit,
) {
    val c = colors
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(horizontal = Space.x4),
        Arrangement.spacedBy(Space.x4),
    ) {
        Row(Modifier.padding(horizontal = Space.x2), Arrangement.spacedBy(Space.x4), Alignment.CenterVertically) {
            KindTile(d.kind, 60.dp)
            Column(Modifier.weight(1f)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    FileName(d.title, Modifier.weight(1f, fill = false), Type.heading, maxLines = 3)
                    if (d.play) {
                        IconAction(R.drawable.ic_watch, t("action-play"), c.accent, Modifier.size(width = 44.dp, height = 36.dp)) {
                            onAct(d.id, Action.PLAY)
                        }
                    }
                }
                Text(d.subtitle, color = c.inkMuted, style = Type.secondary)
            }
        }

        if (d.segments.isNotEmpty()) {
            Card {
                Row(verticalAlignment = Alignment.Bottom, horizontalArrangement = Arrangement.spacedBy(Space.x2)) {
                    if (d.big.isNotEmpty()) {
                        Text(d.big, color = if (d.moving) c.accent else c.ink, style = Type.big.copy(fontSize = Type.big.fontSize * 1.6f, lineHeight = Type.big.lineHeight * 1.5f))
                    }
                    Text(d.state.styled(c), Modifier.weight(1f).padding(bottom = 6.dp), style = Type.secondary)
                    if (d.partsSummary.isNotEmpty()) {
                        Text(d.partsSummary, Modifier.padding(bottom = 6.dp), c.inkMuted, style = Type.secondary)
                    }
                }
                SegmentBar(d.segments, d.moving, Modifier.padding(top = 10.dp), height = 10.dp)
                if (d.pieces.isNotEmpty()) {
                    Text(
                        t("details-pieces-heading"),
                        Modifier.padding(top = Space.x4, bottom = Space.x2),
                        c.inkMuted,
                        style = Type.secondary,
                    )
                    PieceMap(d.pieces, d.piecesLabel)
                }
            }
        } else {
            Row(Modifier.padding(horizontal = Space.x2), Arrangement.spacedBy(Space.x2), Alignment.CenterVertically) {
                Text(d.state.styled(c), style = Type.body)
            }
        }

        if (d.publisher.isNotEmpty()) {
            Card { Text(d.publisher.styled(c), style = Type.body) }
        }

        if (d.actions.isNotEmpty()) {
            // Three do not fit beside each other: the first gets a line of its own.
            val lines = if (d.actions.size == 3) listOf(d.actions.take(1), d.actions.drop(1)) else d.actions.chunked(2)
            Column(verticalArrangement = Arrangement.spacedBy(Space.x2)) {
                lines.forEachIndexed { i, line ->
                    Row(Modifier.height(IntrinsicSize.Min), Arrangement.spacedBy(Space.x2)) {
                        line.forEachIndexed { j, a ->
                            NdmButton(
                                a.label,
                                Modifier.weight(1f).fillMaxHeight(),
                                a.action.icon(),
                                if (i == 0 && j == 0) Look.Soft else Look.Plain,
                            ) { onAct(d.id, a.action) }
                        }
                    }
                }
            }
        }

        if (d.serverNote.isNotEmpty()) Note(d.serverNote, R.drawable.ic_circle_alert, c.warn, c.warnSoft)

        d.playEarly?.let { on ->
            Card(padding = androidx.compose.foundation.layout.PaddingValues(horizontal = Space.x4, vertical = Space.x1)) {
                SwitchLine(t("play-early"), on, t("play-early-help"), R.drawable.ic_watch) { new ->
                    ndm.run { it.setPlayEarly(d.id, new) }
                }
            }
        }

        if (d.files.isNotEmpty()) {
            Card(title = t("details-files-heading")) {
                Text(d.filesSummary, color = c.inkMuted, style = Type.secondary)
                Spacer(Modifier.height(Space.x2))
                d.files.forEach { FileRow(it) { onPlayFile(d.id, it.index) } }
                if (d.filesMore.isNotEmpty()) Text(d.filesMore, Modifier.padding(top = Space.x1), c.inkMuted, style = Type.secondary)
                d.filesButton?.let {
                    NdmButton(it, Modifier.fillMaxWidth().padding(top = 12.dp), R.drawable.ic_layers, onClick = onFiles)
                }
            }
        }

        if (d.facts.isNotEmpty()) {
            Card {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    d.facts.forEach { f ->
                        // On one line for TalkBack: "Size, 126 MB".
                        Row(Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}, Arrangement.spacedBy(Space.x4)) {
                            Text(f.label, Modifier.weight(0.4f), c.inkMuted, style = Type.secondary)
                            Text(f.value, Modifier.weight(0.6f), c.of(f.tone), style = Type.figure)
                        }
                    }
                }
            }
        }

        // Among what is only read: nothing to press is beside it.
        AdCard()

        if (d.parts.isNotEmpty()) {
            Card(title = t("details-parts-heading")) {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    d.parts.forEach { p ->
                        Column(Modifier.semantics(mergeDescendants = true) {}) {
                            Row(Modifier.fillMaxWidth().padding(bottom = 5.dp)) {
                                Text(p.label, Modifier.weight(1f), c.inkMuted, style = Type.secondary)
                                Text(p.percent, color = c.ink, style = Type.figure)
                            }
                            SegmentBar(listOf(Segment(1f, p.fill, p.who)), moving = false, height = 5.dp)
                        }
                    }
                }
            }
        }

        d.limits?.takeIf { it.editable }?.let { LimitsCard(ndm, d.id, it) }

        if (d.hashes.isNotEmpty()) {
            Card {
                val clipboard = LocalClipboard.current
                val scope = rememberCoroutineScope()
                d.hashes.forEach { h ->
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f)) {
                            Text(h.label, color = c.inkMuted, style = Type.secondary)
                            SelectionContainer { Text(h.short, color = c.ink, style = Type.hash) }
                        }
                        IconAction(R.drawable.ic_copy, "${t("details-hash-copy")} ${h.label}") {
                            scope.launch { clipboard.setClipEntry(ClipEntry(ClipData.newPlainText(h.label, h.full))) }
                        }
                    }
                }
            }
        }
        BottomRoom()
    }
}

/** The whole file as cells: written, on its way, not there yet. */
@Composable
private fun PieceMap(pieces: List<Piece>, label: String) {
    val c = colors
    val flight = pulse(pieces.any { it == Piece.IN_FLIGHT })
    val columns = 24
    val rows = (pieces.size + columns - 1) / columns
    Canvas(
        Modifier.fillMaxWidth().aspectRatio(columns / rows.toFloat()).clearAndSetSemantics { contentDescription = label },
    ) {
        val gap = 3.dp.toPx()
        val cell = (size.width - gap * (columns - 1)) / columns
        val r = CornerRadius(3.dp.toPx())
        pieces.forEachIndexed { i, p ->
            val at = Offset((i % columns) * (cell + gap), (i / columns) * (cell + gap))
            val color = when (p) {
                Piece.FINISHED -> c.accent
                Piece.PEER -> c.peer
                Piece.IN_FLIGHT -> c.accent.copy(alpha = 0.55f * flight)
                Piece.EMPTY -> c.surface2
            }
            drawRoundRect(color, at, Size(cell, cell), r)
        }
    }
}

@Composable
private fun FileRow(f: FileLine, onPlay: () -> Unit) {
    val c = colors
    Row(
        Modifier.fillMaxWidth().padding(vertical = Space.x2),
        Arrangement.spacedBy(Space.x2),
        Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                FileName(f.name, Modifier.weight(1f, fill = false), Type.body)
                if (f.playable) {
                    IconAction(R.drawable.ic_watch, "${t("action-play")}: ${f.name}", c.accent, Modifier.size(40.dp, 32.dp), onClick = onPlay)
                }
            }
            if (f.fill < 1f) {
                SegmentBar(listOf(Segment(1f, f.fill, dev.ndm.core.Who.THIS)), moving = false, Modifier.padding(vertical = 5.dp), 4.dp)
            }
            Row(horizontalArrangement = Arrangement.spacedBy(Space.x2)) {
                Text(f.size, color = c.inkMuted, style = Type.figure)
                if (f.first) Text(t("pick-first"), color = c.accent, style = Type.secondary)
            }
        }
        if (f.fill < 1f) {
            Text(f.percent, color = c.ink, style = Type.figure)
        } else {
            Glyph(R.drawable.ic_check, c.ok, 18.dp)
        }
    }
}

@Composable
private fun LimitsCard(ndm: Ndm, id: ULong, l: Limits) {
    var down by remember(id, l.down) { mutableStateOf(l.down) }
    var up by remember(id, l.up) { mutableStateOf(l.up) }
    fun save() = ndm.run { core -> core.setLimits(id, down, up)?.let(ndm::say) }
    Card {
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            LimitField(l.downLabel, down, l.placeholder, { down = it }, ::save, Modifier.weight(1f))
            LimitField(l.upLabel, up, l.placeholder, { up = it }, ::save, Modifier.weight(1f))
        }
    }
}

@Composable
private fun LimitField(label: String, text: String, hint: String, onChange: (String) -> Unit, onDone: () -> Unit, modifier: Modifier) =
    OutlinedTextField(
        text,
        onChange,
        modifier,
        textStyle = Type.body,
        label = { Text(label, style = Type.secondary) },
        placeholder = { Text(hint, style = Type.body) },
        singleLine = true,
        shape = RoundedCornerShape(Radius.sm),
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
        keyboardActions = KeyboardActions { onDone() },
        colors = fieldColors(),
    )
