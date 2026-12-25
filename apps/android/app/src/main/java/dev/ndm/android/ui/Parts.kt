package dev.ndm.android.ui

import androidx.annotation.DrawableRes
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsBottomHeight
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Palette
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import dev.ndm.android.ui.theme.of
import dev.ndm.core.Action
import dev.ndm.core.ActionItem
import dev.ndm.core.Confirm
import dev.ndm.core.Empty
import dev.ndm.core.FileKind
import dev.ndm.core.RemoteRow
import dev.ndm.core.Run
import dev.ndm.core.Segment
import dev.ndm.core.Speed
import dev.ndm.core.Who

@DrawableRes
fun FileKind.icon(): Int = when (this) {
    FileKind.VIDEO -> R.drawable.ic_film
    FileKind.AUDIO -> R.drawable.ic_music
    FileKind.IMAGE -> R.drawable.ic_image
    FileKind.DOCUMENT -> R.drawable.ic_file_text
    FileKind.ARCHIVE -> R.drawable.ic_archive
    FileKind.DISC -> R.drawable.ic_disc_3
    FileKind.APP -> R.drawable.ic_app_window
    FileKind.MODEL -> R.drawable.ic_box
    FileKind.FOLDER -> R.drawable.ic_folder
    FileKind.OTHER -> R.drawable.ic_file
}

@DrawableRes
fun Action.icon(): Int = when (this) {
    Action.OPEN -> R.drawable.ic_external_link
    Action.SHARE -> R.drawable.ic_share_2
    Action.PLAY -> R.drawable.ic_watch
    Action.PAUSE -> R.drawable.ic_pause
    Action.RESUME, Action.START_NOW -> R.drawable.ic_play
    Action.TRY_AGAIN -> R.drawable.ic_rotate_cw
    Action.SHOW_IN_FOLDER -> R.drawable.ic_folder_open
    Action.CANCEL -> R.drawable.ic_x
    Action.REMOVE -> R.drawable.ic_list_x
    Action.MOVE_TO_TRASH, Action.DELETE_PERMANENTLY -> R.drawable.ic_trash
    Action.USE_ALL_DEVICES -> R.drawable.ic_monitor
    Action.ONLY_THIS_DEVICE -> R.drawable.ic_smartphone
}

/** `ndm-view`'s coloured runs as one text. */
fun List<Run>.styled(p: Palette): AnnotatedString = buildAnnotatedString {
    for (r in this@styled) withStyle(SpanStyle(color = p.of(r.tone))) { append(r.text) }
}

@Composable
fun Glyph(@DrawableRes icon: Int, tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) =
    Icon(painterResource(icon), contentDescription = null, modifier.size(size), tint)

/** The square that says what a file is. */
@Composable
fun KindTile(kind: FileKind, size: Dp = 44.dp, modifier: Modifier = Modifier) {
    val c = colors.of(kind)
    // The ground is the colour itself, thinned: enough on both themes.
    Box(
        modifier.size(size).clip(RoundedCornerShape(size * 0.26f)).background(c.copy(alpha = 0.15f)),
        Alignment.Center,
    ) { Glyph(kind.icon(), c, size * 0.5f) }
}

/** An icon that can be pressed; 48 dp to hit. */
@Composable
fun IconAction(
    @DrawableRes icon: Int,
    label: String,
    tint: Color = colors.inkMuted,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    IconButton(onClick, modifier.size(48.dp).semantics { contentDescription = label }, enabled) {
        Glyph(icon, if (enabled) tint else tint.copy(alpha = 0.4f), 22.dp)
    }
}

enum class Look { Primary, Soft, Plain, Danger }

@Composable
fun NdmButton(
    label: String,
    modifier: Modifier = Modifier,
    @DrawableRes icon: Int? = null,
    look: Look = Look.Plain,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    val c = colors
    val (ground, ink) = when (look) {
        Look.Primary -> c.accent to c.onAccent
        Look.Soft -> c.accentSoft to c.accent
        Look.Plain -> c.surface1 to c.ink
        Look.Danger -> c.dangerSoft to c.danger
    }
    Surface(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.semantics { this.role = Role.Button },
        shape = RoundedCornerShape(Radius.md),
        color = if (enabled) ground else c.surface2,
        contentColor = if (enabled) ink else c.inkMuted,
        border = if (look == Look.Plain) BorderStroke(1.dp, c.line) else null,
    ) {
        Row(
            Modifier.heightIn(min = 48.dp).padding(horizontal = Space.x4, vertical = 10.dp),
            Arrangement.spacedBy(Space.x2, Alignment.CenterHorizontally),
            Alignment.CenterVertically,
        ) {
            if (icon != null) Glyph(icon, if (enabled) ink else c.inkMuted, 18.dp)
            Text(label, style = Type.heading, textAlign = TextAlign.Center)
        }
    }
}

/** One choice out of a few. */
@Composable
fun Chip(
    label: String,
    selected: Boolean,
    count: String? = null,
    alert: Boolean = false,
    @DrawableRes icon: Int? = null,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    val c = colors
    Surface(
        selected = selected,
        onClick = onClick,
        enabled = enabled,
        shape = CircleShape,
        color = if (selected) c.accentSoft else c.surface1,
        border = BorderStroke(1.dp, if (selected) c.accent else c.line),
        contentColor = if (selected) c.accent else if (enabled) c.inkMuted else c.lineStrong,
        modifier = Modifier.semantics { role = Role.RadioButton },
    ) {
        Row(
            Modifier.heightIn(min = 36.dp).padding(horizontal = 14.dp, vertical = 6.dp),
            Arrangement.spacedBy(6.dp),
            Alignment.CenterVertically,
        ) {
            if (icon != null) Glyph(icon, LocalContentColor.current, 16.dp)
            Text(label, style = Type.secondary.copy(fontWeight = Type.heading.fontWeight), maxLines = 1)
            if (count != null) {
                Text(
                    count,
                    if (alert) {
                        Modifier.clip(CircleShape).background(c.dangerSoft).padding(horizontal = 6.dp)
                    } else {
                        Modifier
                    },
                    color = if (alert) c.danger else Color.Unspecified,
                    style = Type.figure,
                )
            }
        }
    }
}

/** A panel on the ground that holds what belongs together. */
@Composable
fun Card(
    modifier: Modifier = Modifier,
    title: String? = null,
    padding: PaddingValues = PaddingValues(Space.x4),
    content: @Composable ColumnScope.() -> Unit,
) {
    val c = colors
    Column(
        modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(Radius.lg))
            .background(c.surface1)
            .border(1.dp, c.line, RoundedCornerShape(Radius.lg))
            .padding(padding),
    ) {
        if (title != null) {
            Text(title, Modifier.semantics { heading() }, color = c.ink, style = Type.heading)
            Spacer(Modifier.height(12.dp))
        }
        content()
    }
}

/** A sentence that explains or warns, on a quiet ground. */
@Composable
fun Note(text: String, @DrawableRes icon: Int, ink: Color, ground: Color, modifier: Modifier = Modifier) {
    Row(
        modifier.fillMaxWidth().clip(RoundedCornerShape(Radius.md)).background(ground).padding(12.dp),
        Arrangement.spacedBy(10.dp),
    ) {
        Glyph(icon, ink, 18.dp)
        Text(text, color = ink, style = Type.secondary)
    }
}

/** Motion only while bytes move and the person has not turned animations off. */
@Composable
private fun sweep(on: Boolean): Float {
    if (!on) return -1f
    val x by rememberInfiniteTransition(label = "sweep").animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(tween(1800, easing = LinearEasing)),
        label = "sweep",
    )
    return x
}

/** The segmented bar: one segment per part, each filling from its left end. */
@Composable
fun SegmentBar(segments: List<Segment>, moving: Boolean, modifier: Modifier = Modifier, height: Dp = 6.dp) {
    val c = colors
    // Between two updates (4 per second) the fill glides instead of jumping.
    val fills = segments.mapIndexed { i, s ->
        androidx.compose.runtime.key(i) {
            animateFloatAsState(s.fill, tween(300, easing = LinearEasing), label = "fill").value
        }
    }
    val light = sweep(moving)
    Canvas(modifier.fillMaxWidth().height(height).clearAndSetSemantics {}) {
        val gap = if (segments.size > 1) 3.dp.toPx() else 0f
        val room = size.width - gap * (segments.size - 1)
        val r = CornerRadius(size.height / 2)
        var x = 0f
        segments.forEachIndexed { i, s ->
            val w = room * s.share
            drawRoundRect(c.surface2, Offset(x, 0f), Size(w, size.height), r)
            val color = when (s.who) {
                Who.THIS -> c.accent
                Who.PEER -> c.peer
                Who.WAITING -> c.lineStrong
            }
            val fill = w * fills[i]
            if (fill > 0f) {
                drawRoundRect(color, Offset(x, 0f), Size(fill.coerceAtLeast(size.height).coerceAtMost(w), size.height), r)
                if (light in 0f..1f && s.who != Who.WAITING && fill > size.height * 2) {
                    // A soft light runs along what is there.
                    val len = 56.dp.toPx()
                    val at = x - len + (fill + len) * light
                    val glow = Brush.horizontalGradient(
                        listOf(Color.Transparent, Color.White.copy(alpha = 0.4f), Color.Transparent),
                        startX = at,
                        endX = at + len,
                    )
                    drawRoundRect(glow, Offset(x, 0f), Size(fill, size.height), r)
                }
            }
            x += w + gap
        }
    }
}

/** 0..1 back and forth, for parts in flight. */
@Composable
fun pulse(on: Boolean): Float {
    if (!on) return 1f
    val v by rememberInfiniteTransition(label = "pulse").animateFloat(
        0.35f,
        0.9f,
        infiniteRepeatable(tween(700), RepeatMode.Reverse),
        label = "pulse",
    )
    return v
}

/** Speed now and over the last minute, one column per second. */
@Composable
fun SpeedCard(speed: Speed, modifier: Modifier = Modifier) {
    val c = colors
    Row(
        modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(Radius.lg))
            .background(c.surface1)
            .border(1.dp, c.line, RoundedCornerShape(Radius.lg))
            .padding(horizontal = Space.x4, vertical = 14.dp)
            .clearAndSetSemantics { contentDescription = "${speed.now}. ${speed.peak}" },
        Arrangement.spacedBy(Space.x4),
        Alignment.CenterVertically,
    ) {
        Column(Modifier.widthIn(min = 112.dp)) {
            Text(speed.now, color = c.ink, style = Type.big, maxLines = 1)
            Text(speed.peak, color = c.inkMuted, style = Type.figure, maxLines = 1)
        }
        Canvas(Modifier.weight(1f).height(48.dp)) {
            // Half a minute: a column has to be wide enough to see.
            val bars = speed.bars.takeLast(30)
            val gap = 2.dp.toPx()
            val w = (size.width - gap * (bars.size - 1)) / bars.size
            val r = CornerRadius(1.5.dp.toPx())
            bars.forEachIndexed { i, v ->
                val h = if (v <= 0f) 2.dp.toPx() else (size.height * v).coerceAtLeast(3.dp.toPx())
                val color = when {
                    v <= 0f -> c.line
                    i == bars.lastIndex -> c.accent
                    else -> c.accent.copy(alpha = 0.3f + 0.45f * i / bars.size)
                }
                drawRoundRect(color, Offset(i * (w + gap), size.height - h), Size(w, h), r)
            }
        }
    }
}

/** A screen without rows: why, and what to do. */
@Composable
fun EmptyState(
    empty: Empty,
    @DrawableRes icon: Int,
    modifier: Modifier = Modifier,
    action: @Composable () -> Unit = {},
) {
    val c = colors
    Column(
        modifier.fillMaxWidth().padding(horizontal = Space.x8, vertical = Space.x12),
        Arrangement.Center,
        Alignment.CenterHorizontally,
    ) {
        if (empty.first) {
            Glyph(R.drawable.ic_mark, c.accent, 104.dp)
            Spacer(Modifier.height(Space.x8))
        } else {
            Box(Modifier.size(64.dp).clip(CircleShape).background(c.surface2), Alignment.Center) {
                Glyph(icon, c.inkMuted, 28.dp)
            }
            Spacer(Modifier.height(Space.x4))
        }
        Text(
            empty.title,
            Modifier.semantics { heading() },
            color = c.ink,
            style = if (empty.first) Type.title else Type.heading,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(Space.x2))
        Text(empty.text, Modifier.widthIn(max = 340.dp), c.inkMuted, style = Type.body, textAlign = TextAlign.Center)
        if (empty.first) Spacer(Modifier.height(Space.x6))
        action()
    }
}

/** The "More" menu. */
@Composable
fun ActionMenu(open: Boolean, items: List<ActionItem>, onDismiss: () -> Unit, onPick: (Action) -> Unit) {
    val c = colors
    DropdownMenu(
        open,
        onDismiss,
        shape = RoundedCornerShape(Radius.md),
        containerColor = c.surface1,
        border = BorderStroke(1.dp, c.line),
    ) {
        for (item in items) {
            val ink = if (item.danger) c.danger else c.ink
            DropdownMenuItem(
                text = { Text(item.label, color = ink, style = Type.body) },
                leadingIcon = { Glyph(item.action.icon(), if (item.danger) c.danger else c.inkMuted) },
                onClick = {
                    onDismiss()
                    onPick(item.action)
                },
            )
        }
    }
}

@Composable
fun ConfirmDialog(confirm: Confirm, onDismiss: () -> Unit, onYes: () -> Unit) {
    val c = colors
    AlertDialog(
        onDismissRequest = onDismiss,
        shape = RoundedCornerShape(Radius.lg),
        containerColor = c.surface1,
        title = { Text(confirm.title, color = c.ink, style = Type.title) },
        text = { Text(confirm.body, color = c.inkMuted, style = Type.body) },
        confirmButton = {
            NdmButton(confirm.yes, look = if (confirm.danger) Look.Danger else Look.Primary, onClick = onYes)
        },
        dismissButton = { NdmButton(confirm.no, onClick = onDismiss) },
    )
}

/** A line that is a switch as a whole. */
@Composable
fun SwitchLine(
    label: String,
    on: Boolean,
    help: String? = null,
    @DrawableRes icon: Int? = null,
    modifier: Modifier = Modifier,
    onChange: (Boolean) -> Unit,
) {
    val c = colors
    Row(
        modifier
            .fillMaxWidth()
            .toggleable(on, role = Role.Switch, onValueChange = onChange)
            .heightIn(min = 56.dp)
            .padding(vertical = Space.x2),
        Arrangement.spacedBy(12.dp),
        Alignment.CenterVertically,
    ) {
        if (icon != null) Glyph(icon, if (on) c.accent else c.inkMuted)
        Column(Modifier.weight(1f)) {
            Text(label, color = c.ink, style = Type.body)
            if (help != null) Text(help, color = c.inkMuted, style = Type.secondary)
        }
        Switch(
            checked = on,
            onCheckedChange = null,
            colors = SwitchDefaults.colors(
                uncheckedTrackColor = c.surface2,
                uncheckedBorderColor = c.lineStrong,
                uncheckedThumbColor = c.lineStrong,
            ),
        )
    }
}

/** A line that opens something. */
@Composable
fun LinkLine(
    label: String,
    value: String,
    @DrawableRes icon: Int,
    modifier: Modifier = Modifier,
    trailing: @Composable RowScope.() -> Unit = {},
    onClick: () -> Unit,
) {
    val c = colors
    Row(
        modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).heightIn(min = 56.dp).padding(vertical = Space.x2),
        Arrangement.spacedBy(12.dp),
        Alignment.CenterVertically,
    ) {
        Glyph(icon, c.inkMuted)
        Column(Modifier.weight(1f)) {
            Text(label, color = c.inkMuted, style = Type.secondary)
            Text(value, color = c.ink, style = Type.body, maxLines = 2, overflow = TextOverflow.Ellipsis)
        }
        trailing()
        Glyph(R.drawable.ic_chevron_right, c.inkMuted, 18.dp)
    }
}

/** A screen that scrolls keeps clear of everything but the navigation bar, which it runs under. */
val barInsets: WindowInsets
    @Composable get() = WindowInsets.safeDrawing.only(WindowInsetsSides.Top + WindowInsetsSides.Horizontal)

/** The room below the last thing on such a screen. */
@Composable
fun BottomRoom() = Spacer(Modifier.windowInsetsBottomHeight(WindowInsets.safeDrawing).padding(bottom = Space.x4))

/** A screen's bar: back, a title, actions. */
@Composable
fun ScreenBar(title: String, onBack: () -> Unit, actions: @Composable RowScope.() -> Unit = {}) {
    Row(
        Modifier.fillMaxWidth().padding(start = 4.dp, end = 8.dp).heightIn(min = 64.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconAction(R.drawable.ic_chevron_left, dev.ndm.android.t("nav-back"), colors.ink, onClick = onBack)
        Text(
            title,
            Modifier.weight(1f).semantics { heading() },
            colors.ink,
            style = Type.title,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        actions()
    }
}

/** Text that keeps the end of a file name: the part that differs, and the extension. */
@Composable
fun FileName(name: String, modifier: Modifier = Modifier, style: TextStyle = Type.heading, maxLines: Int = 1) = Text(
    name,
    modifier,
    colors.ink,
    style = style,
    maxLines = maxLines,
    overflow = if (maxLines == 1) TextOverflow.MiddleEllipsis else TextOverflow.Ellipsis,
)

/**
 * A download on another device: what the Devices screen and the downloads screen show of it.
 * [modifier] is the row's place on either; [below] goes under the bar.
 */
@Composable
fun RemoteItem(r: RemoteRow, modifier: Modifier, onToggle: () -> Unit, below: @Composable () -> Unit = {}) {
    val c = colors
    Row(modifier, Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
        KindTile(r.kind)
        Column(Modifier.weight(1f)) {
            FileName(r.name, Modifier.semantics { contentDescription = "${r.name}, ${r.detail}, ${r.percent}" })
            Text(
                r.detail,
                Modifier.clearAndSetSemantics {},
                c.inkMuted,
                style = Type.secondary,
                // One line while it runs, so that the row does not jump with the time left.
                maxLines = if (r.moving) 1 else 2,
                overflow = if (r.moving) TextOverflow.MiddleEllipsis else TextOverflow.Ellipsis,
            )
            r.fill?.let { fill ->
                Row(Modifier.padding(top = 7.dp).clearAndSetSemantics {}, Arrangement.spacedBy(Space.x2), Alignment.CenterVertically) {
                    SegmentBar(listOf(Segment(1f, fill, if (r.moving) Who.PEER else Who.WAITING)), r.moving, Modifier.weight(1f))
                    Text(r.percent, color = if (r.moving) c.peer else c.inkMuted, style = Type.figure)
                }
            }
            below()
        }
        val pause = r.pause
        if (pause != null) {
            IconAction(
                if (pause) R.drawable.ic_pause else R.drawable.ic_play,
                "${t(if (pause) "action-pause" else "action-resume")}: ${r.name}",
                c.ink,
                onClick = onToggle,
            )
        } else {
            Spacer(Modifier.width(1.dp))
        }
    }
}
