package dev.ndm.android.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.ndm.android.t
import dev.ndm.android.work.ProgressOverlay
import dev.ndm.core.OverlaySetting

/** The settings switch for the bar over other apps. */
@Composable
fun OverlayLine() {
    val context = LocalContext.current
    val setting by ProgressOverlay.setting.collectAsStateWithLifecycle()
    val help = if (setting == OverlaySetting.LOST) "overlay-setting-lost" else "overlay-setting-help"
    SwitchLine(t("overlay-setting"), setting == OverlaySetting.ON, t(help)) { ProgressOverlay.set(context, it) }
}
