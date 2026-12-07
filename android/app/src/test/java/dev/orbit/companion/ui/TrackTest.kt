package dev.orbit.companion.ui

import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * The slider's arithmetic.
 *
 * Every case here is one that actually happened or one that was one edit away from happening. The
 * headline is [an_unmeasured_control_does_not_jump_to_maximum]: that is the bug the user reported as
 * *"it goes way up, like the ratio and all"*, and it is a ratio taken against a width of one pixel.
 */
class TrackTest {

    private fun f(x: Float, w: Float, current: Float = 0.5f) = fractionFor(x, w, current)

    @Test
    fun the_middle_of_the_bar_is_a_half() {
        assertEquals(0.5f, f(100f, 200f), 1e-6f)
    }

    @Test
    fun the_ends_are_zero_and_one() {
        assertEquals(0f, f(0f, 200f), 1e-6f)
        assertEquals(1f, f(200f, 200f), 1e-6f)
    }

    @Test
    fun a_touch_outside_the_bar_is_clamped_not_extrapolated() {
        // A drag that leaves the control keeps reporting positions past its edges. Without the clamp a
        // finger 100 px past the right edge would ask for 150%.
        assertEquals(1f, f(300f, 200f), 1e-6f)
        assertEquals(0f, f(-80f, 200f), 1e-6f)
    }

    @Test
    fun an_unmeasured_control_does_not_jump_to_maximum() {
        // THE bug. A `pointerInput` body runs before the node is measured, so the width really is 0.
        // The broken version coerced that to 1 px and every touch became `x / 1` clamped to 1.0 — the
        // level slammed to 100% on contact.
        //
        // The defined answer is "leave the level alone": no touch inside a control of unknown width can
        // be meaningfully placed, so the worst case must be a press that does nothing rather than one
        // that goes to the top.
        assertEquals(0.42f, f(137f, 0f, current = 0.42f), 1e-6f)
        assertEquals(0.42f, f(137f, -5f, current = 0.42f), 1e-6f)
    }

    @Test
    fun the_fallback_is_itself_clamped() {
        // The current value comes from callers, and one of them divides a device figure by 255. A
        // fallback that passed a bad value straight through would move the bug rather than fix it.
        assertEquals(1f, f(10f, 0f, current = 4f), 1e-6f)
        assertEquals(0f, f(10f, 0f, current = -1f), 1e-6f)
    }

    @Test
    fun non_finite_input_cannot_reach_the_device() {
        // `size.width.toFloat()` cannot be NaN, but the x can arrive from a synthesised event, and a NaN
        // level sent to the strip or the phone is a volume nobody can undo from the UI.
        //
        // Infinity is treated as nonsense rather than as "very far right", which is a deliberate choice
        // and this test originally asserted the opposite: it expected 1.0, on the reasoning that any
        // out-of-range x clamps. But an infinite coordinate is not a finger position at all — it is a
        // broken event — and for a *volume* the safe response to nonsense is to leave the level where it
        // is, not to move it to the top. Same answer as NaN, for the same reason.
        assertEquals(0.3f, f(Float.NaN, 200f, current = 0.3f), 1e-6f)
        assertEquals(0.3f, f(10f, Float.NaN, current = 0.3f), 1e-6f)
        assertEquals(0.3f, f(Float.POSITIVE_INFINITY, 200f, current = 0.3f), 1e-6f)
        assertEquals(0.3f, f(Float.NEGATIVE_INFINITY, 200f, current = 0.3f), 1e-6f)
    }

    @Test
    fun the_mapping_is_linear_across_the_bar() {
        // Guards the class of bug where a control feels wrong rather than broken — a doubled or halved
        // ratio still lands 0 at 0 and 1 at the far end, and only the middle gives it away.
        val w = 400f
        for (i in 0..10) {
            val expected = i / 10f
            assertEquals(expected, f(w * expected, w), 1e-6f)
        }
    }
}
