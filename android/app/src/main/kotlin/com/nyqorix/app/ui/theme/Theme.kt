package com.nyqorix.app.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp

object NyqorixColors {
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
    primary = NyqorixColors.Primary,
    onPrimary = Color(0xFF00281A),
    secondary = NyqorixColors.Secondary,
    onSecondary = Color.White,
    tertiary = NyqorixColors.Warning,
    background = NyqorixColors.Background,
    onBackground = NyqorixColors.TextPrimary,
    surface = NyqorixColors.Surface,
    onSurface = NyqorixColors.TextPrimary,
    surfaceVariant = NyqorixColors.SurfaceHigh,
    onSurfaceVariant = NyqorixColors.TextSecondary,
    surfaceContainer = NyqorixColors.Surface,
    surfaceContainerHigh = NyqorixColors.SurfaceHigh,
    outline = NyqorixColors.Outline,
    outlineVariant = NyqorixColors.Outline,
    error = NyqorixColors.Error,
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
fun NyqorixTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = scheme, typography = typography, content = content)
}
