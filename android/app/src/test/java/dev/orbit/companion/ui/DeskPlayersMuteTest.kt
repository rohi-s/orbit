package dev.orbit.companion.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Holding this phone's own mute over the laptop's answer — BACKLOG #62.
 *
 * Worth pinning down rather than eyeballing, and for a sharper reason than the slider had. A level
 * that lags by one round trip reads as lag, which is forgivable; a *mute glyph* that flips back to
 * unmuted for 180 ms and then to muted reads as the tap having failed and then somehow worked, because
 * a boolean has no in-between value to soften the wrong frame with. The arithmetic that produces that
 * is three comparisons and looks correct however it is written, so it is tested.
 */
class DeskPlayersMuteTest {

    private val hold = DeskPlayers.MUTE_HOLD_MS

    @Test
    fun with_nothing_outstanding_the_wire_is_the_authority() {
        assertEquals(true, DeskPlayers.settleMute(reported = true, target = null, ageMs = 0).shown)
        assertEquals(false, DeskPlayers.settleMute(reported = false, target = null, ageMs = 0).shown)
        assertFalse(DeskPlayers.settleMute(reported = true, target = null, ageMs = 0).holding)
    }

    @Test
    fun a_laptop_that_reports_no_mute_at_all_is_not_drawn_as_unmuted() {
        // The case that matters: an older daemon build, or a sink `wpctl` cannot read. "Unknown" has to
        // survive as null all the way to the glyph, because a speaker icon confidently saying "sound is
        // coming out" when nothing knows is the failure this whole item is about.
        assertNull(DeskPlayers.settleMute(reported = null, target = null, ageMs = 0).shown)
        // Even with a tap outstanding. There is no longer a quantity to hold, and holding one would keep
        // drawing a mute state for a laptop that has stopped describing one.
        val v = DeskPlayers.settleMute(reported = null, target = true, ageMs = 0)
        assertNull(v.shown)
        assertFalse(v.holding)
    }

    @Test
    fun an_echo_of_the_state_from_before_the_tap_is_dropped_not_applied() {
        // This is the packet that would make the glyph flicker. The laptop is still saying "not muted"
        // because it has not seen our op yet.
        val v = DeskPlayers.settleMute(reported = false, target = true, ageMs = 100)
        assertEquals(true, v.shown)
        assertTrue("the hold has to survive an echo, or it buys nothing", v.holding)
    }

    @Test
    fun the_answer_arriving_clears_the_hold_early() {
        // Which is what makes the hold cheap: it almost never runs to its full length.
        val v = DeskPlayers.settleMute(reported = true, target = true, ageMs = 100)
        assertEquals(true, v.shown)
        assertFalse(v.holding)
    }

    @Test
    fun the_hold_expires_and_the_laptop_wins_even_when_it_disagrees() {
        // A hold that could outlast a real change would let the glyph lie indefinitely after one dropped
        // packet — worse than a wrong frame, because nothing would ever correct it.
        val v = DeskPlayers.settleMute(reported = false, target = true, ageMs = hold + 1)
        assertEquals(false, v.shown)
        assertFalse(v.holding)
    }

    @Test
    fun the_boundary_is_inclusive_so_the_hold_is_still_ours_at_exactly_the_window() {
        assertEquals(true, DeskPlayers.settleMute(reported = false, target = true, ageMs = hold).shown)
    }

    @Test
    fun unmuting_is_held_the_same_way_as_muting() {
        // Not symmetric by accident: the earlier version of this reasoning only guarded the mute
        // direction, on the grounds that unmute is the "safe" one. It is not — an unmute that appears to
        // fail gets tapped again, and the second tap arrives as a mute.
        val v = DeskPlayers.settleMute(reported = true, target = false, ageMs = 100)
        assertEquals(false, v.shown)
        assertTrue(v.holding)
    }
}
