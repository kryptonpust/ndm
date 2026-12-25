package dev.ndm.android.ui

import android.app.Activity
import android.content.Context
import androidx.compose.runtime.Composable
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/** The build without ads (`-Pndm.ads=false`): the names of `src/ads`, doing nothing. */
object Ads {
    /** What the About card says of NDM. */
    const val ABOUT = "settings-source-no-ads"

    val running: Boolean get() = false

    fun hasChoices(context: Context): Boolean = false

    fun showChoices(activity: Activity) {}
}

class AdBarState {
    val open: Boolean get() = false
}

@Composable
fun rememberAdBar(screen: Any): AdBarState = AdBarState()

@Composable
fun adBarHeight(): Dp = 0.dp

@Composable
fun AdBar(bar: AdBarState) {}

@Composable
fun AdCard() {}
