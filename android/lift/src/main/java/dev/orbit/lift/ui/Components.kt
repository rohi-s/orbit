package dev.orbit.lift.ui

import androidx.compose.animation.core.*
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.*
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.lift.data.ExerciseHistory
import java.time.LocalDate
import kotlin.math.*

/** A number that counts up when it changes. Used for every headline figure. */
@Composable
fun AnimatedNumber(
    value: Double,
    modifier: Modifier = Modifier,
    decimals: Int = 1,
    suffix: String = "",
    color: Color = Ink.text,
    size: Int = 34,
) {
    val v by animateFloatAsState(
        targetValue = value.toFloat(),
        animationSpec = spring(dampingRatio = 0.85f, stiffness = Spring.StiffnessLow),
        label = "num",
    )
    val shown = if (decimals == 0) "${v.roundToInt()}"
                else String.format("%.${decimals}f", v)
    Text(
        shown + suffix, modifier = modifier, color = color,
        fontFamily = NumberFont, fontWeight = FontWeight.Bold, fontSize = size.sp,
    )
}

/**
 * The progress chart: estimated 1RM as the bright line, volume as the faint one behind it.
 *
 * Two series because they answer different questions and disagree — 2 reps at 15 kg beats 10 at 7.5
 * on strength and loses badly on work done. Drawing only one would quietly pick a side.
 *
 * The line draws itself in on first composition, which is the one animation here that is not
 * decoration: it makes the direction of travel legible before any number is read.
 */
@Composable
fun ProgressChart(
    points: List<ExerciseHistory>,
    modifier: Modifier = Modifier,
    showVolume: Boolean = true,
) {
    val grow = remember(points) { Animatable(0f) }
    LaunchedEffect(points) {
        grow.snapTo(0f)
        grow.animateTo(1f, tween(900, easing = FastOutSlowInEasing))
    }
    if (points.size < 2) {
        Box(modifier, contentAlignment = Alignment.Center) {
            Text("not enough sessions yet", color = Ink.textFaint, fontSize = 13.sp)
        }
        return
    }
    val e1 = points.map { it.bestE1rm.toFloat() }
    val vol = points.map { it.volume.toFloat() }
    Canvas(modifier) {
        val pad = 14.dp.toPx()
        val w = size.width - pad * 2
        val h = size.height - pad * 2

        fun path(vals: List<Float>): Path {
            val lo = vals.min(); val hi = vals.max()
            val span = (hi - lo).takeIf { it > 0.001f } ?: 1f
            val p = Path()
            vals.forEachIndexed { i, v ->
                val x = pad + w * i / (vals.size - 1f)
                val y = pad + h - h * (v - lo) / span * 0.88f - h * 0.06f
                if (i == 0) p.moveTo(x, y) else p.lineTo(x, y)
            }
            return p
        }

        // horizon lines
        repeat(4) { i ->
            val y = pad + h * i / 3f
            drawLine(Ink.line.copy(alpha = 0.5f), Offset(pad, y), Offset(pad + w, y), 1f)
        }

        if (showVolume) {
            clipToWidth(pad + w * grow.value) {
                drawPath(path(vol), Ink.rose.copy(alpha = 0.35f),
                    style = Stroke(2.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
            }
        }

        val p = path(e1)
        // glow under the bright line
        clipToWidth(pad + w * grow.value) {
            drawPath(p, Ink.accent.copy(alpha = 0.10f), style = Stroke(7.dp.toPx(), cap = StrokeCap.Round))
            drawPath(p, Brush.horizontalGradient(listOf(Ink.accentDim, Ink.accent, Color(0xFFB79CFF))),
                style = Stroke(2.6.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
        }

        // the latest point, once the line has arrived
        if (grow.value > 0.98f) {
            val lo = e1.min(); val hi = e1.max(); val span = (hi - lo).takeIf { it > 0.001f } ?: 1f
            val x = pad + w
            val y = pad + h - h * (e1.last() - lo) / span * 0.88f - h * 0.06f
            drawCircle(Ink.accent.copy(alpha = 0.25f), 10.dp.toPx(), Offset(x, y))
            drawCircle(Ink.accent, 4.dp.toPx(), Offset(x, y))
        }
    }
}

/**
 * The calendar heatmap — one column per week, one cell per day, a year back.
 *
 * Asked for alongside the streak. It is also the most honest object in the app: 45 training days in
 * a 258-day span is visible at a glance and no wording can soften it.
 */
@Composable
fun Heatmap(days: Set<LocalDate>, today: LocalDate, modifier: Modifier = Modifier, weeks: Int = 26) {
    val start = remember(today) { dev.orbit.lift.Metrics.mondayOf(today).minusWeeks((weeks - 1).toLong()) }
    val fade by animateFloatAsState(1f, tween(600), label = "hm")
    Canvas(modifier) {
        val gap = 3.dp.toPx()
        val cell = ((size.width + gap) / weeks) - gap
        val side = min(cell, (size.height - gap * 6) / 7f)
        for (wk in 0 until weeks) {
            for (d in 0 until 7) {
                val day = start.plusWeeks(wk.toLong()).plusDays(d.toLong())
                if (day > today) continue
                val on = days.contains(day)
                val x = wk * (side + gap)
                val y = d * (side + gap)
                drawRoundRect(
                    color = if (on) Ink.accent.copy(alpha = 0.90f * fade)
                            else Ink.surfaceHi.copy(alpha = 0.55f * fade),
                    topLeft = Offset(x, y), size = Size(side, side),
                    cornerRadius = CornerRadius(side * 0.3f),
                )
                if (on) drawRoundRect(
                    color = Ink.accent.copy(alpha = 0.18f * fade),
                    topLeft = Offset(x - 1.5f, y - 1.5f), size = Size(side + 3, side + 3),
                    cornerRadius = CornerRadius(side * 0.35f),
                )
            }
        }
    }
}

/** A short horizontal bar, used for the per-muscle volume balance. */
@Composable
fun MiniBar(fraction: Float, color: Color, modifier: Modifier = Modifier) {
    val f by animateFloatAsState(fraction.coerceIn(0f, 1f),
        spring(dampingRatio = 0.8f, stiffness = Spring.StiffnessLow), label = "bar")
    Box(modifier.height(6.dp).background(Ink.surfaceHi, CircleShape)) {
        Box(Modifier.fillMaxHeight().fillMaxWidth(f)
            .background(Brush.horizontalGradient(listOf(color.copy(alpha = 0.7f), color)), CircleShape))
    }
}

/** The one celebration in the app: rays and a ring when a set beats the all-time best. */
@Composable
fun PrBurst(modifier: Modifier = Modifier) {
    val t = rememberInfiniteTransition(label = "pr")
    val pulse by t.animateFloat(
        0.9f, 1.12f,
        infiniteRepeatable(tween(1400, easing = FastOutSlowInEasing), RepeatMode.Reverse),
        label = "pulse")
    val spin by t.animateFloat(
        0f, 360f, infiniteRepeatable(tween(18000, easing = LinearEasing)), label = "spin")
    Canvas(modifier) {
        val c = Offset(size.width / 2, size.height / 2)
        val r = min(size.width, size.height) / 2 * pulse
        repeat(12) { i ->
            val a = Math.toRadians((spin + i * 30.0))
            drawLine(
                Ink.gold.copy(alpha = 0.30f),
                Offset(c.x + cos(a).toFloat() * r * 0.55f, c.y + sin(a).toFloat() * r * 0.55f),
                Offset(c.x + cos(a).toFloat() * r, c.y + sin(a).toFloat() * r),
                2.2f, cap = StrokeCap.Round)
        }
        drawCircle(Ink.gold.copy(alpha = 0.16f), r * 0.62f, c)
        drawCircle(Ink.gold.copy(alpha = 0.55f), r * 0.62f, c, style = Stroke(1.6.dp.toPx()))
    }
}

/** Reveal the left `right` pixels only. Named away from DrawScope.clipRect deliberately:
 *  same leading parameter, and the call would otherwise resolve to this function itself. */
private fun DrawScope.clipToWidth(right: Float, block: DrawScope.() -> Unit) {
    clipRect(left = 0f, top = 0f, right = right, bottom = size.height) { block() }
}
