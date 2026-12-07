package dev.orbit.companion.ui

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.keyframes
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.unit.Dp

/**
 * What a room control's icon is, which decides how it animates.
 *
 * The kind is not cosmetic: a bulb pulses and a fan turns, and neither reads correctly doing the other's
 * animation. Keeping it an enum rather than passing animation parameters means a caller cannot ask for a
 * rotating light bulb.
 */
internal enum class RoomIconKind { BULB, NIGHT, FAN }

/**
 * A room control's icon, animated by its state.
 *
 * The brief, in the user's words: *"it will be animated - on press it bounces or do some activity, based on
 * the state it go to. like it glows so bulb is shown to glow up. or a fan is shown to rotate. and also we
 * will keep the animation to be constantly shown. like the animation of changing state is different, and
 * when they are off they get silent, but if the state is high, they will show constant animation, like
 * smooth glowing, or the fan is constantly rotating."*
 *
 * So there are **two animations, not one**, and they are deliberately different things:
 *
 * * A **transient** bounce, on every change — the acknowledgement that a press did something.
 * * A **continuous** one while on — a slow brightness pulse for the lights, real rotation for the fan.
 *   Silent when off, which is what makes the room's state readable at a glance rather than requiring a
 *   second look at the labels.
 *
 * ## The fan's rate follows the fan
 *
 * *"the fan rotation speed will be linked to the actual speed of the fan. everytime the fan speed changing,
 * the rotation speed changes as well, but also the moment speed is changed, the icon should show a bounce
 * once."* Both are implemented: [fanSpeed] sets the rate, and a change to it triggers the bounce.
 *
 * ## Why the rotation is hand-accumulated instead of an infinite tween
 *
 * The obvious implementation — an `infiniteRepeatable` tween whose duration comes from the speed — **jumps
 * visibly every time the speed changes**, because changing an animation's duration restarts it from its
 * start value. The blades would snap back to zero on every speed change, which is precisely the moment the
 * user is looking at them.
 *
 * So the angle is accumulated per frame from the current rate. A rate change then only changes how fast the
 * angle grows; the blades keep turning from wherever they were. It costs one `withFrameNanos` loop per
 * visible fan icon, and only while the fan is actually on.
 *
 * The angle is read inside `graphicsLayer`'s lambda, so a new frame re-runs the layer block without
 * recomposing anything — the same reason the playhead's thumb and the nav pill read their positions in the
 * layout phase rather than in composition.
 */
@Composable
internal fun AnimatedRoomIcon(
    kind: RoomIconKind,
    on: Boolean,
    size: Dp,
    tint: Color,
    /** 0–4, and only meaningful for [RoomIconKind.FAN]. */
    fanSpeed: Int? = null,
) {
    // ── the transient bounce ────────────────────────────────────────────────
    val bounce = remember { Animatable(1f) }
    // Keyed on both, so a fan bounces when it is switched *and* when its speed moves — the second is what
    // the user asked for and is easy to miss, because the on/off state has not changed.
    LaunchedEffect(on, fanSpeed) {
        bounce.animateTo(
            1f,
            keyframes {
                durationMillis = 380
                1f at 0
                // Overshoot then settle. Slightly under 1 on the way back so it reads as a spring rather
                // than a step — a bounce that only ever grows looks like a resize.
                1.22f at 130
                0.97f at 260
                1f at 380
            },
        )
    }

    // ── the continuous animations ───────────────────────────────────────────
    // One always-running phase for the pulse. It runs regardless of `on` and is multiplied by it, so
    // nothing is drawn differently when off — cheaper than starting and stopping an animation, and the
    // pulse is already at speed the instant something is switched on.
    val pulse by rememberInfiniteTransition(label = "iconPulse").animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(tween(2400, easing = LinearEasing)),
        label = "pulse",
    )

    val spin = remember { mutableFloatStateOf(0f) }
    val rate = fanRate(fanSpeed, on)
    // Only while it is actually turning: a loop that runs at rate zero is a frame callback per frame for
    // nothing.
    LaunchedEffect(kind, rate > 0f) {
        if (kind != RoomIconKind.FAN || rate <= 0f) return@LaunchedEffect
        var last = withFrameNanos { it }
        while (true) {
            val now = withFrameNanos { it }
            val dt = (now - last) / 1_000_000_000f
            last = now
            // Read inside the loop, so a speed change takes effect without restarting anything.
            spin.floatValue = (spin.floatValue + fanRate(fanSpeed, on) * dt) % 360f
        }
    }

    val breathe = kotlin.math.sin(pulse * 2f * Math.PI.toFloat())
    Box(Modifier.size(size), contentAlignment = Alignment.Center) {
        Icon(
            iconFor(kind),
            contentDescription = null,
            tint = tint,
            modifier = Modifier
                .size(size)
                .graphicsLayer {
                    // The bounce applies to everything; the pulse and the spin apply to their own kind.
                    val lit = if (on) 1f else 0f
                    val pulseScale = if (kind == RoomIconKind.FAN) 0f else lit * 0.045f * breathe
                    scaleX = bounce.value * (1f + pulseScale)
                    scaleY = bounce.value * (1f + pulseScale)
                    // A light that is on breathes in brightness as well as size — the size alone is too
                    // subtle at this scale, and alpha alone reads as a fault rather than a glow.
                    alpha = if (on) 0.86f + 0.14f * (0.5f + 0.5f * breathe) else 0.55f
                    if (kind == RoomIconKind.FAN) rotationZ = spin.floatValue
                },
        )
    }
}

/**
 * Degrees per second for the fan icon, from the fan's own speed.
 *
 * Zero when the fan's relay is off or the speed is zero or unknown, so the icon is honestly still rather
 * than turning slowly at a fan that is not moving.
 *
 * The rates are not linear in the speed setting. Speed 1 to 4 spans a small range of real fan RPM, but an
 * icon rotating at a *realistic* difference between them would look identical at 1 and 2. These are chosen
 * so four settings are four visibly different speeds, which is what the icon is for — it reports the
 * setting, not the RPM.
 */
private fun fanRate(speed: Int?, on: Boolean): Float {
    if (!on) return 0f
    return when (speed) {
        1 -> 70f
        2 -> 130f
        3 -> 215f
        4 -> 330f
        else -> 0f
    }
}

private fun iconFor(kind: RoomIconKind): ImageVector = when (kind) {
    RoomIconKind.BULB -> OrbitIcons.Lights
    RoomIconKind.NIGHT -> OrbitIcons.NightLight
    RoomIconKind.FAN -> OrbitIcons.Fan
}
