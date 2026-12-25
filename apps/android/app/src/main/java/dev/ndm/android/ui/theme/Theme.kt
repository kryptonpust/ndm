package dev.ndm.android.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.LineHeightStyle
import androidx.compose.ui.unit.sp
import dev.ndm.android.R
import dev.ndm.core.FileKind
import dev.ndm.core.Tone

private val Geist = FontFamily(
    Font(R.font.geist_regular, FontWeight.Normal),
    Font(R.font.geist_medium, FontWeight.Medium),
    Font(R.font.geist_semibold, FontWeight.SemiBold),
)
private val GeistMono = FontFamily(Font(R.font.geist_mono_regular))

private fun TextToken.style(tabular: Boolean = false) = TextStyle(
    fontFamily = if (mono) GeistMono else Geist,
    fontSize = size.sp,
    lineHeight = lineHeight.sp,
    fontWeight = FontWeight(weight),
    letterSpacing = letterSpacing.sp,
    // Digits of equal width, so that numbers do not jump about.
    fontFeatureSettings = if (tabular) "tnum" else null,
    lineHeightStyle = LineHeightStyle(LineHeightStyle.Alignment.Center, LineHeightStyle.Trim.None),
)

/** The text styles of the design tokens. */
object Type {
    val title = TextTokens.title.style()
    val heading = TextTokens.heading.style()
    val body = TextTokens.body.style()
    val secondary = TextTokens.secondary.style()
    val figure = TextTokens.figure.style(tabular = true)
    val hash = TextTokens.hash.style()

    /** The title's size for a number that is the point of the screen. */
    val big = TextTokens.title.style(tabular = true)
}

val LocalPalette = staticCompositionLocalOf { LightPalette }

/** The palette in use. */
val colors: Palette
    @Composable get() = LocalPalette.current

fun Palette.of(tone: Tone): Color = when (tone) {
    Tone.MUTED -> inkMuted
    Tone.NORMAL -> ink
    Tone.PEER -> peer
    Tone.OK -> ok
    Tone.WARN -> warn
    Tone.DANGER -> danger
}

fun Palette.of(kind: FileKind): Color = when (kind) {
    FileKind.VIDEO -> kindVideo
    FileKind.AUDIO -> kindAudio
    FileKind.IMAGE -> kindImage
    FileKind.DOCUMENT -> kindDocument
    FileKind.ARCHIVE -> kindArchive
    FileKind.DISC -> kindDisc
    FileKind.APP -> kindApp
    FileKind.MODEL -> kindModel
    FileKind.FOLDER -> kindFolder
    FileKind.OTHER -> kindOther
}

@Composable
fun NdmTheme(dark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    val p = if (dark) DarkPalette else LightPalette
    val base = if (dark) darkColorScheme() else lightColorScheme()
    // Material components in our colours; what they do not cover we draw ourselves.
    val scheme = base.copy(
        primary = p.accent,
        onPrimary = p.onAccent,
        primaryContainer = p.accentSoft,
        onPrimaryContainer = p.accent,
        secondary = p.ink,
        onSecondary = p.onInk,
        secondaryContainer = p.accentSoft,
        onSecondaryContainer = p.accent,
        background = p.surface0,
        onBackground = p.ink,
        surface = p.surface1,
        onSurface = p.ink,
        surfaceVariant = p.surface2,
        onSurfaceVariant = p.inkMuted,
        surfaceTint = p.surface1,
        surfaceContainerLowest = p.surface1,
        surfaceContainerLow = p.surface1,
        surfaceContainer = p.surface1,
        surfaceContainerHigh = p.surface1,
        surfaceContainerHighest = p.surface2,
        outline = p.lineStrong,
        outlineVariant = p.line,
        error = p.danger,
        onError = p.surface1,
        errorContainer = p.dangerSoft,
        onErrorContainer = p.danger,
        inverseSurface = p.ink,
        inverseOnSurface = p.onInk,
        inversePrimary = p.accentSoft,
    )
    CompositionLocalProvider(LocalPalette provides p) {
        MaterialTheme(
            colorScheme = scheme,
            shapes = Shapes(
                extraSmall = RoundedCornerShape(Radius.sm),
                small = RoundedCornerShape(Radius.sm),
                medium = RoundedCornerShape(Radius.md),
                large = RoundedCornerShape(Radius.lg),
                extraLarge = RoundedCornerShape(Radius.lg),
            ),
            typography = Typography(
                headlineSmall = Type.title,
                titleLarge = Type.title,
                titleMedium = Type.heading,
                bodyLarge = Type.body,
                bodyMedium = Type.body,
                bodySmall = Type.secondary,
                labelLarge = Type.heading,
                labelMedium = Type.secondary,
                labelSmall = Type.secondary,
            ),
            content = content,
        )
    }
}
