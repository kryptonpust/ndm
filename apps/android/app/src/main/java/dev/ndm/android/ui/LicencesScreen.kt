package dev.ndm.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** The GPL and the licences of everything in the app (`scripts/release/notices.py` writes them). */
@Composable
fun LicencesScreen(onBack: () -> Unit) {
    val c = colors
    val context = LocalContext.current
    val parts by produceState(emptyList<String>()) {
        value = withContext(Dispatchers.IO) {
            context.assets.open("licences.txt").bufferedReader().use { it.readText() }.pieces()
        }
    }
    Column(Modifier.fillMaxSize().background(c.surface0).windowInsetsPadding(barInsets)) {
        ScreenBar(t("settings-about-licences"), onBack)
        SelectionContainer {
            LazyColumn(contentPadding = PaddingValues(horizontal = Space.x4)) {
                items(parts) { Text(it, color = c.inkMuted, style = Type.secondary) }
                item { BottomRoom() }
            }
        }
    }
}

/** Short pieces: the whole is far too long to be laid out at once. */
private fun String.pieces(): List<String> =
    lines().map { if (it.startsWith("=====")) "" else it }.chunked(30) { it.joinToString("\n") }
