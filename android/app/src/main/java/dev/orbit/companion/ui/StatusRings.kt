package dev.orbit.companion.ui

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.keyframes
import androidx.compose.animation.core.tween
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * The traffic-light rings around the settings button.
 *
 * The user's brief: *"we are having an traffic light ring to view the status — and we will do this, if we
 * go to any screen, its related ring of the traffic light will bounce and show a text to its right
 * (outside all of ring to maintain design) that its online or offline in desired color... and you know
 * where you need to put the ring? its around the icon that is there on the right top corner. the setting
 * icon."*
 *
 * ## Why three rings and not one indicator
 *
 * Because there are three things that fail **independently**, and collapsing them loses the only
 * information worth having. `plugin::lights` reports the room controller and the strip separately for
 * exactly this reason, and `docs/archive/LIGHTS_TAB_REDESIGN.md` states the rule: *"The ESP and the strip
 * are different devices and fail separately. A dead strip must not make the ceiling light look
 * unreachable."* One amber dot meaning "something is wrong somewhere" would be a regression from what the
 * daemon already knows.
 *
 * **Outermost is the laptop link**, then the strip, then the room controller innermost. The comment here
 * originally claimed the opposite and the code always did this — caught by looking at a screenshot with the
 * link down and seeing the *outer* ring go red. The layout is kept and the comment corrected, because the
 * order the code chose is the better one: the link ring physically **encloses** the other two, which is
 * exactly the dependency — with the link down, the inner two are not offline, they are unknowable, and a
 * ring that contains them says that better than a ring nested inside them would.
 *
 * It is also the largest and most legible ring, which suits the status that is most often the answer.
 *
 * ## Three states, not two
 *
 * `null` is **unknown**, and it is not the same as offline. With the laptop link down, Orbit has no idea
 * what the ESPs are doing: reporting them red would be inventing a fact, and reporting them green would be
 * worse. Unknown draws dim and grey, matching the `noDaemon` colour the extension already uses to mean
 * "no daemon at all, which is a different fact from disconnected".
 *
 * ## The text goes on the LEFT, and that is a deliberate deviation
 *
 * The brief says the label sits to the right of the rings. The settings button is the **rightmost element
 * of the top bar**, so a label to its right would be off-screen — there is nothing there to put it in. It
 * is placed immediately left of the rings instead, which keeps what the instruction was protecting (the
 * words live *outside* the rings, so the composition around the icon is untouched) and is the only side
 * with room. Written down because it is a visible difference from what was asked for.
 */
private val RING_GAP = 3.dp
private val RING_STROKE = 2.dp
/** Clearance between the button's edge and the first ring. */
private val RING_INSET = 3.dp

@Composable
internal fun StatusRings(
    /** The laptop link. Never null — the phone always knows whether its own session is up. */
    link: Boolean,
    /** The strip, and the room controller. Null means unknown, which is not offline. */
    strip: Boolean?,
    room: Boolean?,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    val c = Orbit.colors
    // Outermost first in the list, so index 0 is drawn furthest out.
    val states = listOf(room, strip, link)

    // A bounce whenever any of them changes. Keyed on the triple so a single change animates all three
    // together rather than staggering them — they are one indicator with three parts, and staggering read
    // as three unrelated things twitching.
    val bounce = remember { Animatable(1f) }
    LaunchedEffect(link, strip, room) {
        bounce.animateTo(
            1f,
            keyframes {
                durationMillis = 420
                1f at 0
                1.16f at 140
                0.98f at 280
                1f at 420
            },
        )
    }

    // A slow breath on anything that is *wrong*, so a fault attracts the eye without a hard blink.
    // Deliberately not applied to the healthy case: three rings pulsing all the time is noise, and the
    // island's own rule is that motion should mean something.
    val breath by rememberInfiniteTransition(label = "ringBreath").animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(tween(2000, easing = LinearEasing)),
        label = "breath",
    )
    val anyBad = states.any { it == false }

    // ── Why the angles are accumulated per frame and not tweened ─────────────
    //
    // The first version drove all three from one `infiniteRepeatable(tween(0f..360f))` and multiplied it
    // by each ring's rate. That **visibly jumped every nine seconds**, reported as *"your ring has an
    // animation issue, it plays for few seconds and then it resets position."*
    //
    // The reason is arithmetic, not Compose. When the shared phase wraps 360 -> 0, a ring at rate 1.0
    // wraps with it and is seamless, because 360° and 0° are the same angle. A ring at rate 0.62 is at
    // 223.2° and snaps to 0°; one at 1.37 is at 493.2° (= 133.2°) and snaps to 0°. Two of the three
    // teleport, every cycle. Any rate that is not exactly 1.0 has this problem, and the whole point of the
    // different rates is that they are not 1.0.
    //
    // So each ring keeps **its own** angle and advances it by its own rate each frame, wrapping at its own
    // 360 — which is by definition seamless. This is the same technique and the same reason as the fan
    // icon in `RoomIcons.kt`: a tween whose value must wrap, or whose rate can change, has to be
    // accumulated rather than interpolated.
    //
    // Read inside the draw lambda, so a frame costs a redraw and never a recomposition.
    val angles = remember { List(3) { mutableFloatStateOf(it * 47f) } }
    LaunchedEffect(Unit) {
        var last = withFrameNanos { it }
        while (true) {
            val now = withFrameNanos { it }
            val dt = (now - last) / 1_000_000_000f
            last = now
            for (i in angles.indices) {
                val dir = if (i % 2 == 0) 1f else -1f
                val rate = when (i) { 0 -> 40f; 1 -> 25f; else -> 55f }
                angles[i].floatValue = (angles[i].floatValue + rate * dir * dt).mod(360f)
            }
        }
    }

    Box(modifier, contentAlignment = Alignment.Center) {
        Canvas(
            Modifier
                .matchParentSize()
                .graphicsLayer {
                    scaleX = bounce.value
                    scaleY = bounce.value
                },
        ) {
            val half = RING_STROKE.toPx() / 2f
            states.forEachIndexed { i, state ->
                val out = (states.size - 1 - i)
                val inset = RING_INSET.toPx() + half +
                    out * (RING_STROKE.toPx() + RING_GAP.toPx())
                val r = (size.minDimension / 2f) - inset
                val colour = when (state) {
                    true -> c.connected
                    false -> c.urgent
                    null -> c.noDaemon
                }

                // ── Motion carries the meaning ────────────────────────────────
                //
                // *"the ring should be curvy curcular when idle. rotating on its axis. you know teh
                // mordrn thing"* — so a healthy ring is an open arc turning slowly, not a closed circle.
                // Three of them at **different speeds and alternating directions**, because three arcs
                // sharing one rate read as a single rigid object rotating, which is the opposite of the
                // effect. Prime-ish multipliers keep them from re-synchronising into that look.
                //
                // The three states are then distinguishable by movement alone, before colour is read:
                //
                // * healthy  — turning. Motion means working.
                // * unknown  — still, dim, and a *wider* gap, so it reads as incomplete information.
                // * fault    — still, red, nearly closed, and breathing. Stillness plus a closed ring is
                //              what makes a fault feel stuck rather than busy.
                //
                // That ordering is deliberate: a person notices motion stopping faster than they notice
                // a hue change, and stopping is the thing worth noticing.
                val sweep: Float
                val start: Float
                when (state) {
                    true -> { sweep = 268f; start = angles[i].floatValue }
                    null -> { sweep = 190f; start = 40f + i * 55f }
                    false -> { sweep = 330f; start = -90f }
                }
                val alpha = when (state) {
                    // Breathes between most-of-the-way and full, never to invisible: a ring that vanishes
                    // cannot be counted, and counting them is how you tell which device.
                    false -> 0.72f + 0.28f *
                        (0.5f + 0.5f * kotlin.math.sin(breath * 2f * Math.PI.toFloat()))
                    true -> 0.92f
                    null -> 0.4f
                }
                drawArc(
                    color = colour.copy(alpha = alpha),
                    startAngle = start,
                    sweepAngle = sweep,
                    useCenter = false,
                    topLeft = Offset(size.width / 2f - r, size.height / 2f - r),
                    size = Size(r * 2f, r * 2f),
                    style = Stroke(width = RING_STROKE.toPx(), cap = StrokeCap.Round),
                )
            }
        }
        content()
    }
}

/**
 * The one-line status that sits beside the rings, or nothing at all when everything is fine.
 *
 * Names the device rather than saying "offline", because "offline" next to three rings still leaves the
 * question of *which*. Reports the worst thing only: two faults at once is rare and two lines of red in a
 * top bar is worse than one.
 */
@Composable
internal fun StatusRingLabel(
    link: Boolean,
    strip: Boolean?,
    room: Boolean?,
    modifier: Modifier = Modifier,
) {
    val c = Orbit.colors
    val (text, colour) = when {
        !link -> "Laptop offline" to c.urgent
        room == false && strip == false -> "Room and strip offline" to c.urgent
        room == false -> "Room controller offline" to c.urgent
        strip == false -> "Strip offline" to c.urgent
        else -> return
    }
    androidx.compose.material3.Text(
        text,
        // Bigger than `metricSmall`, and semi-bold. This is the one thing on the bar that means
        // something is wrong, and at caption size next to three coloured rings it lost that argument.
        fontSize = 13.sp,
        fontWeight = FontWeight.SemiBold,
        color = colour,
        maxLines = 1,
        // **No vertical padding or alignment here on purpose.** The caller pairs this with the rings in
        // a centre-aligned Row, because the app bar itself is `Alignment.Bottom` in portrait — which is
        // right for a title sitting on a baseline and wrong for a label that has to line up with the
        // centre of a circle. Aligning it from inside would only ever be guessing at the ring's height.
        modifier = modifier,
    )
}
