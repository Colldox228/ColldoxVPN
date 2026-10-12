package org.aethervpn.app.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp

object AetherColors {
    val Background = Color(0xFF0B0F1A)
    val Surface = Color(0xFF131A2A)
    val SurfaceHigh = Color(0xFF1B2438)
    val Outline = Color(0xFF2A3550)
    val Primary = Color(0xFF3DDC97)
    val Secondary = Color(0xFF5B8CFF)
    val Warning = Color(0xFFFFB547)
    val Error = Color(0xFFFF5C7A)
    val TextPrimary = Color(0xFFE8ECF5)
    val TextSecondary = Color(0xFF8A94AD)
    val Idle = Color(0xFF4A5675)
}

private val scheme = darkColorScheme(
    primary = AetherColors.Primary,
    onPrimary = Color(0xFF00281A),
    secondary = AetherColors.Secondary,
    onSecondary = Color.White,
    tertiary = AetherColors.Warning,
    background = AetherColors.Background,
    onBackground = AetherColors.TextPrimary,
    surface = AetherColors.Surface,
    onSurface = AetherColors.TextPrimary,
    surfaceVariant = AetherColors.SurfaceHigh,
    onSurfaceVariant = AetherColors.TextSecondary,
    surfaceContainer = AetherColors.Surface,
    surfaceContainerHigh = AetherColors.SurfaceHigh,
    outline = AetherColors.Outline,
    outlineVariant = AetherColors.Outline,
    error = AetherColors.Error,
    onError = Color.White,
)

private val typography = Typography().let { t ->
    t.copy(
        headlineMedium = t.headlineMedium.copy(fontWeight = FontWeight.SemiBold),
        titleLarge = t.titleLarge.copy(fontWeight = FontWeight.SemiBold),
        titleMedium = t.titleMedium.copy(fontWeight = FontWeight.SemiBold),
    )
}

/** Monospace style for addresses, keys and the log. */
val MonoStyle = TextStyle(fontFamily = FontFamily.Monospace, fontSize = 12.sp, lineHeight = 16.sp)

@Composable
fun AetherTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = scheme, typography = typography, content = content)
}
