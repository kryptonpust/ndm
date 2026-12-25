package dev.ndm.android.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.ndm.android.Background
import dev.ndm.android.Maker
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors

/** The question about background limits, when it comes up by itself. */
@Composable
fun BackgroundPrompt() {
    val context = LocalContext.current
    val ask by Background.ask.collectAsStateWithLifecycle()
    if (!ask) return
    BackgroundDialog(
        onLater = { Background.answered(context) },
        onSettings = {
            Background.answered(context)
            Background.openSettings(context)
        },
    )
}

@Composable
private fun BackgroundDialog(onLater: () -> Unit, onSettings: () -> Unit) {
    val c = colors
    val context = LocalContext.current
    val maker = Maker.current()
    AlertDialog(
        onDismissRequest = onLater,
        shape = RoundedCornerShape(Radius.lg),
        containerColor = c.surface1,
        title = { Text(t("background-title"), color = c.ink, style = Type.title) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), Arrangement.spacedBy(Space.x2)) {
                Text(t("background-body"), color = c.inkMuted, style = Type.body)
                if (maker != null) {
                    maker.steps.forEach { Text(t(it), color = c.ink, style = Type.body) }
                    // Leaves the question open: there is a second step.
                    NdmButton(t(maker.button), look = Look.Soft) { maker.open(context) }
                }
            }
        },
        confirmButton = { NdmButton(t("background-open"), look = Look.Primary, onClick = onSettings) },
        dismissButton = { NdmButton(t("background-later"), onClick = onLater) },
    )
}

/** The settings screen's line; opens the same help. */
@Composable
fun BackgroundLine() {
    val state by Background.state.collectAsStateWithLifecycle()
    var open by rememberSaveable { mutableStateOf(false) }
    LinkLine(
        t("settings-background"),
        t(if (state.limited) "settings-background-limited" else "settings-background-allowed"),
        R.drawable.ic_smartphone,
    ) { open = true }
    if (open) BackgroundHelp { open = false }
}

/** The same help, opened from the settings screen. */
@Composable
fun BackgroundHelp(onClose: () -> Unit) {
    val context = LocalContext.current
    BackgroundDialog(
        onLater = onClose,
        onSettings = {
            onClose()
            Background.openSettings(context)
        },
    )
}

/** A whole sentence that leads somewhere: [LinkLine] cuts its value after two lines. */
@Composable
fun WarningLine(text: String, onClick: () -> Unit) {
    val c = colors
    Row(
        Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).heightIn(min = 56.dp).padding(vertical = Space.x2),
        Arrangement.spacedBy(12.dp),
        Alignment.CenterVertically,
    ) {
        Glyph(R.drawable.ic_bell, c.warn)
        Text(text, Modifier.weight(1f), color = c.warn, style = Type.body)
        Glyph(R.drawable.ic_chevron_right, c.inkMuted, 18.dp)
    }
}
