package dev.ndm.android.ui

import android.content.Intent
import android.net.Uri
import androidx.compose.foundation.Canvas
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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.ndm.android.Ndm
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import dev.ndm.android.work.Availability
import dev.ndm.core.Confirm
import dev.ndm.core.Device
import dev.ndm.core.Devices
import dev.ndm.core.RemoteRow
import dev.ndm.core.WhenIdle
import dev.ndm.core.textWith
import kotlinx.coroutines.launch
import dev.ndm.core.Role as DeviceRole

/** Where the computer app is offered, and the same place short enough to type. */
private const val GET_COMPUTER = "https://kryptonpust.github.io/ndm/#linux"
private const val AGENTS = "https://kryptonpust.github.io/ndm/#agents"
private const val GET_SHORT = "kryptonpust.github.io/ndm"

/** What is asked about one device. */
private sealed interface Ask {
    data class Rename(val d: Device) : Ask

    data class Role(val d: Device) : Ask

    data class Remove(val d: Device) : Ask

    data object Leave : Ask
}

/** The person's other devices: who they are, what they download, and letting one in. */
@Composable
fun DevicesScreen(ndm: Ndm, onBack: () -> Unit, onSettings: () -> Unit) {
    val c = colors
    val devices by ndm.devices.collectAsStateWithLifecycle()
    var joining by remember { mutableStateOf(false) }
    var ask by remember { mutableStateOf<Ask?>(null) }
    val context = LocalContext.current
    val whenIdle by Availability.choice.collectAsStateWithLifecycle()
    val always = whenIdle == WhenIdle.STAY
    DisposableEffect(Unit) {
        ndm.watchDevices(true)
        onDispose { ndm.watchDevices(false) }
    }

    fun tell(command: suspend (dev.ndm.core.Core) -> String?) = ndm.run { core -> command(core)?.let(ndm::say) }

    val d = devices
    Column(Modifier.fillMaxSize().background(c.surface0).windowInsetsPadding(barInsets)) {
        ScreenBar(t("devices-title"), onBack)
        if (d == null) {
            Box(Modifier.fillMaxSize(), Alignment.Center) { CircularProgressIndicator(color = c.accent) }
            return
        }
        Column(
            Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(horizontal = Space.x4),
            Arrangement.spacedBy(Space.x4),
        ) {
            val trouble = d.trouble ?: if (d.removed) t("devices-removed") else null
            when {
                trouble != null -> {
                    Note(trouble, R.drawable.ic_circle_alert, c.danger, c.dangerSoft)
                    NdmButton(t("devices-leave"), Modifier.fillMaxWidth(), R.drawable.ic_log_out, Look.Danger) { ask = Ask.Leave }
                }
                !d.paired -> Intro({ tell { it.startPairing() } }) { joining = true }
                else -> {
                    Card(padding = PaddingValues(start = 12.dp, top = Space.x1, bottom = Space.x1)) {
                        d.devices.forEach { DeviceLine(it, d.canManage) { a -> ask = a } }
                    }
                    if (d.canManage) {
                        NdmButton(t("devices-add"), Modifier.fillMaxWidth(), R.drawable.ic_plus, Look.Soft) { tell { it.startPairing() } }
                    }
                    Card(padding = PaddingValues(horizontal = Space.x4, vertical = Space.x1)) {
                        SwitchLine(t("devices-accept"), d.accept, t("devices-accept-help")) { on -> tell { it.acceptDownloads(on) } }
                        SwitchLine(t("devices-help"), d.help, d.helpLine) { on -> tell { it.helpDevices(on) } }
                        d.helpNotes.forEach { note ->
                            Note(note, R.drawable.ic_circle_alert, c.warn, c.warnSoft, Modifier.padding(bottom = Space.x2))
                        }
                        if (Availability.linked(context, d)) AvailableLine(always, onSettings)
                    }
                    if (d.devices.any { !it.`this` }) {
                        Others(d, { r -> tell { it.controlRemote(r.device, r.key, r.pause == true) } }) { r ->
                            ndm.run { it.copyHere(r.device, r.key) }
                        }
                    }
                }
            }
            if (trouble == null && d.devices.none { !it.phone && !it.`this` }) GetComputer()
            if (trouble == null) Agents()
            Row(Modifier.padding(horizontal = Space.x2), Arrangement.spacedBy(10.dp)) {
                Glyph(R.drawable.ic_shield, c.inkMuted, 16.dp, Modifier.padding(top = 1.dp))
                // With the line above, only what it does not say.
                val footer = when {
                    trouble != null || !d.paired || !Availability.linked(context, d) -> "devices-only-open"
                    always -> "devices-always"
                    else -> "devices-transfer"
                }
                Text(t(footer), color = c.inkMuted, style = Type.secondary)
            }
            BottomRoom()
        }
    }

    val pairing = d?.pairing
    if (pairing != null) {
        joining = false
        PairSheet(pairing, onAnswer = { same -> tell { it.answerPairing(same) } }) { ndm.run { it.stopPairing() } }
    } else if (joining) {
        JoinSheet(ndm) { joining = false }
    }
    when (val a = ask) {
        null -> {}
        is Ask.Rename -> RenameDialog(a.d, { ask = null }) { name ->
            ask = null
            tell { it.renameDevice(a.d.id, name) }
        }
        is Ask.Role -> RoleDialog(a.d, { ask = null }) { role ->
            ask = null
            tell { it.setDeviceRole(a.d.id, role) }
        }
        is Ask.Remove -> ConfirmDialog(
            Confirm(
                textWith("devices-remove-title", mapOf("name" to a.d.name)),
                t("devices-remove-body"),
                t("devices-remove"),
                t("devices-remove-no"),
                danger = true,
            ),
            { ask = null },
        ) {
            ask = null
            tell { it.removeDevice(a.d.id) }
        }
        Ask.Leave -> ConfirmDialog(
            Confirm(
                t("devices-leave-title"),
                t("devices-leave-body"),
                t("devices-leave"),
                t("devices-remove-no"),
                danger = true,
            ),
            { ask = null },
        ) {
            ask = null
            tell { core ->
                core.leaveDevices().also { if (it == null) Availability.stopStaying(context) }
            }
        }
    }
}

/** When the others can reach this phone; the choice is on the settings screen. */
@Composable
private fun AvailableLine(always: Boolean, onClick: () -> Unit) {
    val c = colors
    Row(
        Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).heightIn(min = 56.dp).padding(vertical = Space.x2),
        Arrangement.spacedBy(12.dp),
        Alignment.CenterVertically,
    ) {
        Text(
            t(if (always) "devices-available-always" else "devices-available-open"),
            Modifier.weight(1f),
            color = c.ink,
            style = Type.body,
        )
        Glyph(R.drawable.ic_chevron_right, c.inkMuted, 18.dp)
    }
}

/** The computer app, for who has no computer connected. */
@Composable
private fun GetComputer() {
    val c = colors
    val context = LocalContext.current
    Card {
        Row(Modifier.fillMaxWidth(), Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
            DeviceTile(phone = false, online = true)
            Text(t("devices-get-computer-title"), Modifier.weight(1f).semantics { heading() }, c.ink, style = Type.heading)
        }
        Spacer(Modifier.height(Space.x2))
        Text(textWith("devices-get-computer", mapOf("address" to GET_SHORT)), color = c.inkMuted, style = Type.body)
        Spacer(Modifier.height(Space.x4))
        NdmButton(t("devices-get-share"), Modifier.fillMaxWidth(), R.drawable.ic_share_2, Look.Soft) {
            val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, GET_COMPUTER)
            context.tryStart(Intent.createChooser(send, null))
        }
    }
}

/** What agents on the computer can do with NDM: nothing on the phone itself starts them. */
@Composable
private fun Agents() {
    val c = colors
    val context = LocalContext.current
    Card {
        Text(t("devices-agents-title"), Modifier.semantics { heading() }, c.ink, style = Type.heading)
        Spacer(Modifier.height(Space.x2))
        Text(t("devices-agents"), color = c.inkMuted, style = Type.body)
        Spacer(Modifier.height(Space.x4))
        NdmButton(t("devices-agents-how"), Modifier.fillMaxWidth(), R.drawable.ic_external_link) {
            context.tryStart(Intent(Intent.ACTION_VIEW, Uri.parse(AGENTS)))
        }
    }
}

/** No other device yet: what it is good for, and the two ways in. */
@Composable
private fun Intro(onAdd: () -> Unit, onJoin: () -> Unit) {
    val c = colors
    Column(
        Modifier.fillMaxWidth().padding(vertical = Space.x8, horizontal = Space.x2),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            DeviceTile(phone = true, online = true, 64.dp)
            // What runs between them.
            Canvas(Modifier.width(56.dp).height(8.dp)) {
                drawLine(
                    c.accent,
                    Offset(4.dp.toPx(), center.y),
                    Offset(size.width - 4.dp.toPx(), center.y),
                    3.dp.toPx(),
                    StrokeCap.Round,
                    PathEffect.dashPathEffect(floatArrayOf(1f, 8.dp.toPx())),
                )
            }
            DeviceTile(phone = false, online = true, 64.dp)
        }
        Spacer(Modifier.height(Space.x6))
        Text(t("devices-intro-title"), Modifier.semantics { heading() }, c.ink, style = Type.title, textAlign = TextAlign.Center)
        Spacer(Modifier.height(Space.x2))
        Text(t("devices-intro"), color = c.inkMuted, style = Type.body, textAlign = TextAlign.Center)
        Spacer(Modifier.height(Space.x6))
        NdmButton(t("devices-join"), Modifier.fillMaxWidth(), R.drawable.ic_scan_qr_code, Look.Primary, onClick = onJoin)
        Spacer(Modifier.height(Space.x2))
        NdmButton(t("devices-add"), Modifier.fillMaxWidth(), R.drawable.ic_plus, onClick = onAdd)
    }
}

@Composable
private fun DeviceTile(phone: Boolean, online: Boolean, size: Dp = 44.dp) {
    val c = colors
    Box(
        Modifier.size(size).clip(RoundedCornerShape(size * 0.26f)).background(if (online) c.accentSoft else c.surface2),
        Alignment.Center,
    ) {
        Glyph(if (phone) R.drawable.ic_smartphone else R.drawable.ic_monitor, if (online) c.accent else c.inkMuted, size * 0.5f)
    }
}

@Composable
private fun DeviceLine(d: Device, canManage: Boolean, onAsk: (Ask) -> Unit) {
    val c = colors
    var menu by remember { mutableStateOf(false) }
    Row(
        Modifier.fillMaxWidth().padding(vertical = 10.dp).semantics(mergeDescendants = true) {},
        Arrangement.spacedBy(12.dp),
        Alignment.CenterVertically,
    ) {
        DeviceTile(d.phone || d.`this`, d.online)
        Column(Modifier.weight(1f)) {
            Text(d.name, color = c.ink, style = Type.heading, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Text("${d.status} · ${d.roleLabel}", color = c.inkMuted, style = Type.secondary)
        }
        val items = buildList {
            if (canManage) add(Triple(t("devices-rename"), R.drawable.ic_pencil, Ask.Rename(d)))
            if (canManage && !d.`this`) {
                add(Triple(t("devices-role"), R.drawable.ic_shield, Ask.Role(d)))
                add(Triple(t("devices-remove"), R.drawable.ic_trash, Ask.Remove(d)))
            }
            if (d.`this`) add(Triple(t("devices-leave"), R.drawable.ic_log_out, Ask.Leave))
        }
        if (items.isNotEmpty()) {
            Box {
                IconAction(R.drawable.ic_more, "${t("devices-more")}: ${d.name}") { menu = true }
                DropdownMenu(menu, { menu = false }, shape = RoundedCornerShape(Radius.md), containerColor = c.surface1) {
                    for ((label, icon, a) in items) {
                        val ink = if (a is Ask.Remove || a == Ask.Leave) c.danger else c.ink
                        DropdownMenuItem(
                            { Text(label, color = ink, style = Type.body) },
                            leadingIcon = { Glyph(icon, ink) },
                            onClick = {
                                menu = false
                                onAsk(a)
                            },
                        )
                    }
                }
            }
        }
    }
}

/** The downloads of the others. */
@Composable
private fun Others(d: Devices, onToggle: (RemoteRow) -> Unit, onCopy: (RemoteRow) -> Unit) {
    val c = colors
    Column {
        Text(
            t("devices-downloads"),
            Modifier.padding(horizontal = Space.x2, vertical = Space.x2).semantics { heading() },
            c.inkMuted,
            style = Type.secondary.copy(fontWeight = Type.heading.fontWeight),
        )
        if (d.downloads.isEmpty()) {
            Card { Text(t("devices-downloads-none"), color = c.inkMuted, style = Type.body) }
            return
        }
        Card(padding = PaddingValues(start = 12.dp, top = Space.x1, bottom = Space.x1)) {
            // Newest first; what is older is on the device itself, unless it is not finished.
            d.downloads.filterIndexed { i, r -> i < 40 || r.unfinished }.forEach { Remote(it, { onToggle(it) }) { onCopy(it) } }
        }
    }
}

@Composable
private fun Remote(r: RemoteRow, onToggle: () -> Unit, onCopy: () -> Unit) {
    val c = colors
    RemoteItem(r, Modifier.fillMaxWidth().padding(vertical = 10.dp), onToggle) {
        when {
            r.copying -> Text(t("devices-copying-now"), Modifier.padding(top = 4.dp), c.accent, style = Type.secondary)
            r.copied -> Row(Modifier.padding(top = 4.dp), Arrangement.spacedBy(5.dp), Alignment.CenterVertically) {
                Glyph(R.drawable.ic_check, c.ok, 15.dp)
                Text(t("devices-copied-now"), color = c.ok, style = Type.secondary)
            }
            r.canCopy -> NdmButton(t("devices-copy"), Modifier.padding(top = Space.x2), R.drawable.ic_arrow_down_to_line, Look.Soft, onClick = onCopy)
        }
    }
}

@Composable
private fun RenameDialog(d: Device, onDismiss: () -> Unit, onSave: (String) -> Unit) {
    val c = colors
    var name by remember { mutableStateOf(d.name) }
    AlertDialog(
        onDismissRequest = onDismiss,
        shape = RoundedCornerShape(Radius.lg),
        containerColor = c.surface1,
        title = { Text(t("devices-rename"), color = c.ink, style = Type.title) },
        text = {
            OutlinedTextField(
                name,
                { name = it },
                label = { Text(t("devices-name"), style = Type.secondary) },
                textStyle = Type.body,
                singleLine = true,
                shape = RoundedCornerShape(Radius.md),
                colors = fieldColors(),
            )
        },
        confirmButton = {
            NdmButton(t("devices-save"), look = Look.Primary, enabled = name.isNotBlank() && name != d.name) { onSave(name.trim()) }
        },
        dismissButton = { NdmButton(t("add-cancel"), onClick = onDismiss) },
    )
}

@Composable
private fun RoleDialog(d: Device, onDismiss: () -> Unit, onSave: (DeviceRole) -> Unit) {
    val c = colors
    var role by remember { mutableStateOf(d.role) }
    val roles = listOf(
        DeviceRole.MEMBER to "devices-role-member",
        DeviceRole.ADMIN to "devices-role-admin",
        DeviceRole.RECEIVE_ONLY to "devices-role-receive",
    )
    AlertDialog(
        onDismissRequest = onDismiss,
        shape = RoundedCornerShape(Radius.lg),
        containerColor = c.surface1,
        title = { Text(d.name, color = c.ink, style = Type.title) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                for ((r, id) in roles) {
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .selectable(r == role, role = Role.RadioButton) { role = r }
                            .heightIn(min = 48.dp)
                            .padding(vertical = Space.x2),
                        Arrangement.spacedBy(12.dp),
                    ) {
                        RadioButton(r == role, null)
                        Column {
                            Text(t(id), color = c.ink, style = Type.heading)
                            Text(t("$id-help"), color = c.inkMuted, style = Type.secondary)
                        }
                    }
                }
            }
        },
        confirmButton = { NdmButton(t("devices-save"), look = Look.Primary, enabled = role != d.role) { onSave(role) } },
        dismissButton = { NdmButton(t("add-cancel"), onClick = onDismiss) },
    )
}
