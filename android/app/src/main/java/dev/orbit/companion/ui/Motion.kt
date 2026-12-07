package dev.orbit.companion.ui

import android.content.Context
import android.database.ContentObserver
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.Easing
import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext

/**
 * The phone's motion vocabulary — the same rules the desktop indicator already follows.
 *
 * `extension/lib/island.js` and `extension/lib/components.js` bake three constraints into the desktop
 * side, and they are copied here rather than re-derived, because a product whose two halves ease
 * differently reads as two products:
 *
 *  * **Every duration is an exact multiple of 16 ms.** `components.js`'s note is the reason: a duration
 *    that is not a whole number of frames cannot be displayed as written, so it lands on the next frame
 *    boundary and the *ratios* between animations drift. The four named durations below are byte-for-byte
 *    `DURATION.TAP / MORPH / EXPAND / RING`.
 *  * **Spring-ish, never linear.** The desktop's `spring()` picks `EASE_OUT_BACK` for anything that
 *    changes shape or position (so a thing reads as one object arriving, not two states swapping) and
 *    `EASE_OUT_QUAD` for anything hard-clamped — its note explains why: BACK overshoots the target, and
 *    an opacity of 280 clamps to 255, turning the bounce into a visible stall at full brightness. Both
 *    curves are reproduced as cubic béziers below, and [orbitSpec] picks between them the same way.
 *  * **Animations off means still, not absent.** `spring()` applies the end state *immediately* when
 *    `enable_animations` is false — the UI must be in the same place, just without the journey. So
 *    [orbitSpec] degrades to [snap] rather than to nothing, and every caller of it must be written so
 *    that a snapped animation still shows the state (an `AnimatedVisibility` that snaps still appears;
 *    a decorative pulse that only exists as motion is not used at all).
 *
 * ## What must not be animated
 *
 * Anything whose *value* someone reads while it changes. The laptop's battery percentage, the round-trip
 * figure, the playhead and its times, the volume percentage: these are numbers, they are already
 * tabular-figured for a measured reason (see `Theme.kt`), and tweening them would make them
 * unreadable for the duration of the tween while adding no information. Colour and geometry animate;
 * digits do not.
 *
 * One exception, by the user's choice on 2026-09-25: the playhead **bar** glides between the
 * one-second ticks while its figures keep stepping. It is extrapolation rather than a tween, and the
 * floored clock is the less accurate of the two — `rememberGlidingFraction` has the argument.
 */
object OrbitMotion {
    /** One frame at 60 Hz. The target device (SM-A035F) has exactly one refresh mode, 60 Hz. */
    const val FRAME_MS = 16

    /** 96 ms — press feedback. Must feel instant or it reads as lag, not as motion. */
    const val TAP = FRAME_MS * 6

    /** 192 ms — a thing changing shape or position. The workhorse. */
    const val MORPH = FRAME_MS * 12

    /** 320 ms — something growing into existence, e.g. a card that was not there before. */
    const val EXPAND = FRAME_MS * 20

    /** 640 ms — one half-cycle of a repeating pulse. Only used where the still form is also legible. */
    const val RING = FRAME_MS * 40

    /**
     * `Clutter.AnimationMode.EASE_OUT_BACK` as a cubic bézier.
     *
     * Control points from the standard `easeOutBack` definition; the y overshoot past 1 is the point —
     * it is what makes the nav pill *arrive* rather than stop dead. Compose only constrains the x
     * ordinates to 0..1, so the 1.275 is legal.
     */
    val EaseOutBack: Easing = CubicBezierEasing(0.175f, 0.885f, 0.320f, 1.275f)

    /** `EASE_OUT_QUAD`. For opacity and anything else whose range is hard-clamped. */
    val EaseOutQuad: Easing = CubicBezierEasing(0.250f, 0.460f, 0.450f, 0.940f)
}

/**
 * A spec for one animation, honouring the user's reduced-motion setting.
 *
 * @param overshoot false for opacity, alpha, and any value clamped at its endpoints — see
 *   [OrbitMotion.EaseOutQuad].
 */
@Composable
fun <T> orbitSpec(
    durationMs: Int = OrbitMotion.MORPH,
    overshoot: Boolean = true,
): FiniteAnimationSpec<T> = if (reducedMotion()) {
    // The desktop's contract, not a disabled animation: the end state is applied on the spot.
    snap()
} else {
    tween(
        durationMillis = durationMs,
        easing = if (overshoot) OrbitMotion.EaseOutBack else OrbitMotion.EaseOutQuad,
    )
}

/**
 * Whether the user has asked for less motion, read live.
 *
 * Android has no single "reduce motion" flag. What it has are the three animation scales in
 * `Settings.Global`, and the accessibility and developer-options switches that a user actually reaches
 * both write to those: Samsung's Accessibility → "Reduce animations" sets all three to 0 on this device,
 * and so does the developer-options triple. Any one of them being 0 is taken as the request, because a
 * user who has zeroed the *transition* scale has asked for page changes not to fly about even if the
 * animator scale is still 1.
 *
 * Observed rather than read once. `St.Settings.get().enable_animations` is read fresh on every desktop
 * animation for exactly this reason — the setting is changed at runtime, and a value captured at process
 * start would leave the app animating for the rest of the session after the user turned it off.
 */
@Composable
fun reducedMotion(): Boolean {
    val ctx = LocalContext.current
    var reduced by remember { mutableStateOf(readReducedMotion(ctx)) }
    DisposableEffect(ctx) {
        val cr = ctx.contentResolver
        val observer = object : ContentObserver(Handler(Looper.getMainLooper())) {
            override fun onChange(selfChange: Boolean, uri: Uri?) {
                reduced = readReducedMotion(ctx)
            }
        }
        val registered = runCatching {
            for (key in SCALE_KEYS) {
                cr.registerContentObserver(Settings.Global.getUriFor(key), false, observer)
            }
        }.isSuccess
        onDispose { if (registered) runCatching { cr.unregisterContentObserver(observer) } }
    }
    return reduced
}

private val SCALE_KEYS = arrayOf(
    Settings.Global.ANIMATOR_DURATION_SCALE,
    Settings.Global.TRANSITION_ANIMATION_SCALE,
    Settings.Global.WINDOW_ANIMATION_SCALE,
)

private fun readReducedMotion(ctx: Context): Boolean {
    val cr = ctx.contentResolver
    return SCALE_KEYS.any { key ->
        // Defaults to 1f when the key has never been written, which is the platform default and not a
        // reduced-motion request. A throw here (a locked-down OEM build) is read the same way — the
        // safe reading of "cannot tell" is to animate, since the desktop's degrade path exists to be
        // *not worse*, and forcing it on everyone would be.
        runCatching { Settings.Global.getFloat(cr, key, 1f) }.getOrDefault(1f) == 0f
    }
}
