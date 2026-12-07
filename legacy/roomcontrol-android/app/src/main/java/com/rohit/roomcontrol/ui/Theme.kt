package com.rohit.roomcontrol.ui

import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext

private val Accent = Color(0xFF3E9BE0)

private val DarkScheme = darkColorScheme(
    primary = Accent,
    onPrimary = Color(0xFF04121F),
    background = Color(0xFF0F1115),
    surface = Color(0xFF1B1E25),
    surfaceVariant = Color(0xFF232830),
    onBackground = Color(0xFFE6EBF2),
    onSurface = Color(0xFFE6EBF2),
    outline = Color(0xFF3A414E)
)

private val LightScheme = lightColorScheme(
    primary = Color(0xFF1B6FA8),
    background = Color(0xFFF4F6FA),
    surface = Color(0xFFFFFFFF),
    surfaceVariant = Color(0xFFE9EEF5),
    onBackground = Color(0xFF141922),
    onSurface = Color(0xFF141922)
)

@Composable
fun RoomTheme(content: @Composable () -> Unit) {
    val dark = isSystemInDarkTheme()
    val ctx = LocalContext.current
    // Material You on Android 12+, hand-tuned fallback below that.
    val scheme = when {
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.S ->
            if (dark) dynamicDarkColorScheme(ctx) else dynamicLightColorScheme(ctx)
        dark -> DarkScheme
        else -> LightScheme
    }
    MaterialTheme(colorScheme = scheme, content = content)
}
