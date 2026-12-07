package dev.orbit.companion.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.drag
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/**
 * Convert a touch x, in pixels, to a 0..1 level.
 *
 * Pulled out as a pure function for one reason: **the first version of this got it wrong in a way that
 * was invisible in the code and obvious on the device**, and a pure function is the half that can be
 * tested without a phone. See `TrackTest`.
 *
 * `widthPx` of zero or less is the case that caused the bug and is therefore the case with a defined
 * answer here: it means the control has not been measured, and no touch inside an unmeasured control
 * can be meaningfully placed — so it returns the current value rather than a position. Dividing by a
 * clamped 1 px, which is what the broken version did, turns every touch into 100%.
 */
internal fun fractionFor(xPx: Float, widthPx: Float, current: Float): Float {
    if (!widthPx.isFinite() || widthPx <= 0f) return current.coerceIn(0f, 1f)
    if (!xPx.isFinite()) return current.coerceIn(0f, 1f)
    return (xPx / widthPx).coerceIn(0f, 1f)
}

/**
 * The one bar this app drags.
 *
 * ## Why it exists
 *
 * *"thicker bar, with liquid kind of filling, that there is no circle that we drag."* Four screens had
 * grown their own 5 dp track with a 14 dp round thumb, each a copy of the last, and two of them had
 * already drifted apart — which was the second half of the same complaint.
 *
 * ## No thumb, and that is a functional change
 *
 * A thumb is a *handle*: it says "grab me here", which means the one place a drag may start is a 14 dp
 * circle and the rest of the control is dead. Without one the whole bar is live — press anywhere and the
 * level goes there. That is also what earns the extra thickness: the bar is the target now, not the
 * decoration around the target.
 *
 * ## The bug this was rewritten to kill
 *
 * The first version cached the width when the gesture block *started*:
 *
 * ```
 * .pointerInput(Unit) {
 *     width = size.width.toFloat().coerceAtLeast(1f)   // runs before the first layout
 *     ...
 * }
 * ```
 *
 * A `pointerInput` body runs when the node is attached, which is **before it has been measured**, so
 * `size.width` was 0. Coerced to 1, every `x / width` was ≥ 1 and clamped to 1.0 — so any touch slammed
 * the level to 100%. Reported as *"doesnt react well to touch and slide, it goes way up, like the
 * ratio and all"*, which is precisely a ratio computed against a width of one pixel.
 *
 * The width is now read **inside the gesture**, at the moment of the press, by which time layout has
 * certainly happened. And an unmeasured control no longer guesses: [fractionFor] returns the current
 * value, so the worst case is a touch that does nothing rather than one that jumps to maximum.
 *
 * ## One gesture handler, not two detectors
 *
 * The first version also ran `detectTapGestures` and `detectHorizontalDragGestures` in two separate
 * `pointerInput` blocks, both watching the same pointer. `awaitEachGesture` replaces both: the press
 * *is* the tap, and the drag is the same gesture continuing. That removes a whole class of question
 * about which detector consumed what, and it makes the control feel immediate — the level moves on the
 * press rather than after the system has decided the finger is dragging.
 *
 * ## The touch area is taller than the bar
 *
 * The bar is [thickness]; the gesture area is [touchHeight]. A 14 dp-tall touch target is below the
 * ~48 dp everything else in this app uses and it is the other half of "not reactive": a thumb that lands
 * two millimetres high does nothing at all. The visual bar is centred inside the taller area, so nothing
 * about the drawing changes.
 */
@Composable
fun OrbitTrack(
    /** 0f..1f, what to draw. */
    value: Float,
    modifier: Modifier = Modifier,
    /** Thickness of the drawn bar. */
    thickness: Dp = 14.dp,
    /** Height of the region that accepts touches. Never smaller than the bar. */
    touchHeight: Dp = 44.dp,
    enabled: Boolean = true,
    /** Fires on the press and on every movement, so the bar tracks the finger. */
    onChange: (Float) -> Unit,
    /** Fires once when the finger lifts or the gesture is cancelled. */
    onCommit: ((Float) -> Unit)? = null,
) {
    val c = Orbit.colors
    val shown = value.coerceIn(0f, 1f)

    Box(
        modifier
            .height(if (touchHeight > thickness) touchHeight else thickness)
            .then(
                if (!enabled) Modifier else Modifier.pointerInput(Unit) {
                    awaitEachGesture {
                        // `requireUnconsumed = false`: this control is often inside a scrollable
                        // column, and insisting on an unconsumed down means a press that the scroller
                        // has already looked at never reaches here.
                        val down = awaitFirstDown(requireUnconsumed = false)
                        // Read now, not when this block started. This is the fix.
                        var w = size.width.toFloat()
                        var v = fractionFor(down.position.x, w, shown)
                        onChange(v)
                        // Consumed so an enclosing vertical scroller does not also act on it. Taken
                        // after the value is applied, so a press that cannot be placed (unmeasured)
                        // still does not leak upward as a scroll.
                        down.consume()

                        drag(down.id) { change ->
                            // Re-read every time: a rotation or a layout change mid-drag would
                            // otherwise keep scaling against the old width for the rest of the gesture.
                            w = size.width.toFloat()
                            v = fractionFor(change.position.x, w, v)
                            onChange(v)
                            change.consume()
                        }
                        // Reached on a normal lift and on a cancel alike. A drag that left the control
                        // still ended somewhere, and dropping it would leave the bar drawn at a level
                        // the device was never told about.
                        onCommit?.invoke(v)
                    }
                }
            ),
        contentAlignment = Alignment.CenterStart,
    ) {
        Box(
            Modifier
                .fillMaxWidth()
                .height(thickness)
                .clip(RoundedCornerShape(Orbit.radii.pill))
                .background(if (enabled) c.track else c.chip),
            contentAlignment = Alignment.CenterStart,
        ) {
            // The fill, clipped by the parent's pill so a low level reads as a rounded sliver rather
            // than a square stub inside a round track. That clipping is the "liquid" part of the
            // request: the fill takes the shape of the vessel instead of being a rectangle drawn in it.
            Box(
                Modifier
                    .fillMaxHeight()
                    .fillMaxWidth(shown)
                    .background(if (enabled) c.accent else c.dim),
            )
        }
    }
}
