package dev.ndm.android.ui

import android.content.Intent
import android.net.Uri
import android.provider.Settings as SystemSettings
import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.ndm.android.Background
import dev.ndm.android.Ndm
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import dev.ndm.android.work.Availability
import dev.ndm.android.work.Heat
import dev.ndm.android.work.Notifications
import dev.ndm.core.Field
import dev.ndm.core.Settings
import dev.ndm.core.WhenIdle

private const val PRIVACY_URL = "https://kryptonpust.github.io/ndm/privacy.html"

@Composable
fun SettingsScreen(ndm: Ndm, askNotifications: () -> Unit, onLicences: () -> Unit, onBack: () -> Unit) {
    val c = colors
    val context = LocalContext.current
    val changed by ndm.changed.collectAsStateWithLifecycle()
    // Coming back from the system's settings counts as a change too.
    val visible by ndm.visible.collectAsStateWithLifecycle()
    val settings by produceState<Settings?>(null, changed) { value = ndm.ready().settings() }
    val allowed = remember(visible, changed) { Notifications.allowed(context) }
    val pickFolder = rememberFolderPicker { uri, label -> ndm.run { it.setFolder(uri.toString(), label) } }

    fun change(id: String, value: String, done: (String?) -> Unit = {}) = ndm.run { core ->
        val error = core.changeSetting(id, value)
        done(error)
    }

    Column(Modifier.fillMaxSize().background(c.surface0).windowInsetsPadding(barInsets)) {
        ScreenBar(t("settings-title"), onBack)
        val s = settings ?: return
        Column(
            Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(horizontal = Space.x4),
            Arrangement.spacedBy(Space.x4),
        ) {
            Card(title = t("settings-downloads")) {
                LinkLine(t("settings-folder"), s.folder, R.drawable.ic_folder, onClick = pickFolder)
                if (s.customFolder) {
                    TextAction(t("add-folder-reset"), R.drawable.ic_rotate_cw) { ndm.run { it.setFolder(null, "") } }
                }
                Text(t("settings-files-note"), color = c.inkMuted, style = Type.secondary)
                s.fields.forEach { f -> NumberField(f) { v, done -> change(f.id, v, done) } }
            }
            Card(title = t("settings-new-downloads")) {
                s.conditions.forEach { x -> SwitchLine(x.label, x.on, x.help) { change(x.id, it.toString()) } }
            }
            Card(title = t("settings-notifications")) {
                if (!allowed) {
                    // Android's own question where it may still be asked, else its settings page.
                    WarningLine(t("settings-notifications-off"), askNotifications)
                } else {
                    Text(t("settings-notifications-on"), color = c.inkMuted, style = Type.secondary)
                    LinkLine(t("settings-notifications"), "Android", R.drawable.ic_bell) {
                        context.startActivity(
                            Intent(SystemSettings.ACTION_APP_NOTIFICATION_SETTINGS)
                                .putExtra(SystemSettings.EXTRA_APP_PACKAGE, context.packageName),
                        )
                    }
                }
                OverlayLine()
            }
            Card {
                BackgroundLine()
                val pauseWhenHot by Heat.pauseWhenHot.collectAsStateWithLifecycle()
                SwitchLine(t("settings-pause-hot"), pauseWhenHot, t("settings-pause-hot-help")) {
                    Heat.setPauseWhenHot(it)
                }
                WhenIdleChoice(ndm)
            }
            Card {
                s.checks.forEach { x -> SwitchLine(x.label, x.on, x.help) { change(x.id, it.toString()) } }
            }
            Card(title = t("settings-torrents")) {
                Text(t("settings-torrent-note"), color = c.inkMuted, style = Type.secondary)
                NumberField(s.upload) { v, done -> change(s.upload.id, v, done) }
                Text(s.portNote, color = c.inkMuted, style = Type.secondary)
            }
            Card(title = t("settings-browser")) { BrowserChoices() }
            Card(title = t("settings-about")) {
                Text(s.versionLine, color = c.ink, style = Type.body)
                Text(t(Ads.ABOUT), color = c.inkMuted, style = Type.secondary)
                val activity = LocalActivity.current
                // The choices are a web page too, which must not share a kept page's storage.
                if (activity != null && !Browser.holdsAds && remember(visible) { Ads.hasChoices(context) }) {
                    LinkLine(t("settings-ads"), t("settings-ads-choices"), R.drawable.ic_shield) { Ads.showChoices(activity) }
                }
                LinkLine(t("settings-privacy"), t("settings-privacy-help"), R.drawable.ic_shield) {
                    context.tryStart(Intent(Intent.ACTION_VIEW, Uri.parse(PRIVACY_URL)))
                }
                LinkLine(t("settings-about-licences"), s.licence, R.drawable.ic_file_text, onClick = onLicences)
            }
            BottomRoom()
        }
    }
}

/** "When nothing is downloading": one choice of three, so none can contradict another. */
@Composable
private fun WhenIdleChoice(ndm: Ndm) {
    val c = colors
    val context = LocalContext.current
    val chosen by Availability.choice.collectAsStateWithLifecycle()
    val devices by ndm.devices.collectAsStateWithLifecycle()
    val linked = Availability.linked(context, devices)
    var help by rememberSaveable { mutableStateOf(false) }
    Text(
        t("settings-when-idle"),
        Modifier.padding(top = Space.x2).semantics { heading() },
        color = c.ink,
        style = Type.heading,
    )
    Column(Modifier.selectableGroup()) {
        val choices = listOf(
            WhenIdle.DECIDE to "settings-idle-decide",
            WhenIdle.CLOSE to "settings-idle-close",
            WhenIdle.STAY to "settings-idle-stay",
        )
        for ((choice, id) in choices) {
            val enabled = choice != WhenIdle.STAY || linked
            Row(
                Modifier
                    .fillMaxWidth()
                    .selectable(choice == chosen, enabled = enabled, role = Role.RadioButton) {
                        if (choice != chosen) {
                            Availability.set(context, choice)
                            // Android may not let it stay: say so right away.
                            if (choice == WhenIdle.STAY && Background.state.value.limited) help = true
                        }
                    }
                    .heightIn(min = 48.dp)
                    .padding(vertical = Space.x2),
                Arrangement.spacedBy(12.dp),
            ) {
                RadioButton(choice == chosen, null, enabled = enabled)
                Column {
                    Text(t(id), color = if (enabled) c.ink else c.inkMuted, style = Type.heading)
                    Text(t(if (enabled) "$id-help" else "$id-unpaired"), color = c.inkMuted, style = Type.secondary)
                }
            }
        }
    }
    if (help) BackgroundHelp { help = false }
}

@Composable
private fun BrowserChoices() {
    RadioChoice(
        t("settings-browser-close"),
        t("settings-browser-close-help"),
        CLOSE_AFTER,
        Browser.closeAfter,
        { t(if (it == 0) "settings-browser-never" else "settings-browser-after-$it") },
        Browser::chooseCloseAfter,
    )
    RadioChoice(t("settings-browser-search"), null, Search.entries, Browser.search, { it.label }, Browser::chooseSearch)
}

@Composable
private fun <T> RadioChoice(title: String, help: String?, choices: List<T>, chosen: T, label: (T) -> String, onChoose: (T) -> Unit) {
    val c = colors
    Text(title, Modifier.padding(top = Space.x2).semantics { heading() }, color = c.ink, style = Type.heading)
    if (help != null) Text(help, color = c.inkMuted, style = Type.secondary)
    Column(Modifier.selectableGroup()) {
        for (choice in choices) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .selectable(choice == chosen, role = Role.RadioButton) { onChoose(choice) }
                    .heightIn(min = 48.dp)
                    .padding(vertical = Space.x2),
                Arrangement.spacedBy(12.dp),
                Alignment.CenterVertically,
            ) {
                RadioButton(choice == chosen, null)
                Text(label(choice), color = c.ink, style = Type.body)
            }
        }
    }
}

/** Saved when the person is done with it; what is wrong shows below it. */
@Composable
private fun NumberField(f: Field, onSave: (String, (String?) -> Unit) -> Unit) {
    var text by remember(f.text) { mutableStateOf(f.text) }
    var error by remember { mutableStateOf<String?>(null) }
    var focused by remember { mutableStateOf(false) }
    val focus = LocalFocusManager.current
    fun save() {
        if (text != f.text || error != null) onSave(text) { error = it }
    }
    OutlinedTextField(
        text,
        { text = it },
        Modifier.fillMaxWidth().padding(vertical = Space.x2).onFocusChanged {
            if (focused && !it.isFocused) save()
            focused = it.isFocused
        },
        textStyle = Type.body,
        label = { Text(f.label, style = Type.secondary) },
        placeholder = { Text(f.placeholder, style = Type.body) },
        supportingText = (error ?: f.help.ifEmpty { null })?.let { { Text(it, style = Type.secondary) } },
        isError = error != null,
        singleLine = true,
        shape = RoundedCornerShape(Radius.md),
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal, imeAction = ImeAction.Done),
        keyboardActions = KeyboardActions { focus.clearFocus() },
        colors = fieldColors(),
    )
}
