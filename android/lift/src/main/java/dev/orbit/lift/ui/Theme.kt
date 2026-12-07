package dev.orbit.lift.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * The palette. Dark, near-black, one violet accent that carries everything.
 *
 * Built for a dim gym at six in the morning: high contrast on the numbers, low light everywhere
 * else, and colour reserved for the two things worth noticing — a personal record, and a live
 * streak. If everything glows, nothing reads.
 */
object Ink {
    val bg        = Color(0xFF0A0A0F)
    val surface   = Color(0xFF14141C)
    val surfaceHi = Color(0xFF1C1C28)
    val line      = Color(0xFF262633)

    val accent    = Color(0xFF7C5CFF)
    val accentDim = Color(0xFF5B3FE0)
    val accentSoft= Color(0x337C5CFF)

    val gold      = Color(0xFFFFC84A)   // a PR, and nothing else
    val mint      = Color(0xFF3DDC97)   // a live streak
    val rose      = Color(0xFFFF6B8A)   // volume, the second line on a chart

    val text      = Color(0xFFF2F2F7)
    val textDim   = Color(0xFF9A9AAE)
    val textFaint = Color(0xFF5A5A6E)
}

val NumberFont = FontFamily.Monospace

/** The ambient wash behind every screen. Two soft lights, top-left cool, bottom-right warm. */
fun screenBrush() = Brush.linearGradient(
    0f to Color(0xFF12121C), 0.45f to Ink.bg, 1f to Color(0xFF0E0A18),
    start = Offset.Zero, end = Offset(900f, 2000f),
)

fun accentBrush() = Brush.linearGradient(listOf(Ink.accent, Color(0xFF9B7BFF), Ink.accentDim))
fun goldBrush() = Brush.linearGradient(listOf(Color(0xFFFFD87A), Ink.gold, Color(0xFFE0A21F)))

private val Scheme = darkColorScheme(
    primary = Ink.accent, onPrimary = Color.White,
    secondary = Ink.mint, background = Ink.bg, onBackground = Ink.text,
    surface = Ink.surface, onSurface = Ink.text,
    surfaceVariant = Ink.surfaceHi, onSurfaceVariant = Ink.textDim,
    outline = Ink.line, error = Ink.rose,
)

@Composable
fun LiftTheme(content: @Composable () -> Unit) {
    @Suppress("UNUSED_EXPRESSION") isSystemInDarkTheme()   // the app is dark regardless
    MaterialTheme(
        colorScheme = Scheme,
        typography = Typography(
            displayLarge = MaterialTheme.typography.displayLarge.copy(
                fontFamily = NumberFont, fontWeight = FontWeight.Bold, fontSize = 52.sp),
            titleLarge = MaterialTheme.typography.titleLarge.copy(fontWeight = FontWeight.Bold),
            labelSmall = MaterialTheme.typography.labelSmall.copy(letterSpacing = 1.4.sp),
        ),
        content = content,
    )
}

/** A card with a hairline edge and a faint inner lift, used for every raised surface. */
@Composable
fun Panel(
    modifier: Modifier = Modifier,
    tint: Color = Ink.surface,
    radius: Int = 22,
    content: @Composable ColumnScope.() -> Unit,
) {
    Surface(
        modifier = modifier,
        color = Color.Transparent,
        shape = RoundedCornerShape(radius.dp),
    ) {
        Column(
            Modifier
                .background(
                    Brush.verticalGradient(listOf(tint.copy(alpha = 0.98f), tint.copy(alpha = 0.86f))),
                    RoundedCornerShape(radius.dp))
                .background(
                    Brush.verticalGradient(
                        0f to Color.White.copy(alpha = 0.045f), 0.5f to Color.Transparent),
                    RoundedCornerShape(radius.dp))
                .padding(1.dp),
            content = content,
        )
    }
}

/** Small uppercase caption used above every block. */
@Composable
fun Caption(text: String, color: Color = Ink.textFaint) {
    Text(text.uppercase(), color = color, style = MaterialTheme.typography.labelSmall,
        fontWeight = FontWeight.SemiBold)
}
