package dev.orbit.companion

import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * The one notification's summary line.
 *
 * Small, but it is the whole readout for a feature that lost its own notification row in backlog #29,
 * and the pluralisation and the empty case are exactly the sort of thing that reads fine in the source
 * and looks wrong in the shade. The zero case is the one with a decision behind it — see
 * [shadeSummary].
 */
class OrbitShadeTest {

    @Test
    fun no_notes_appends_nothing() {
        // Not "· no notes": an empty list is not a fault report, and the link half of the line is the
        // half worth keeping when Android truncates.
        assertEquals("Connected to rohi-s", shadeSummary("Connected to rohi-s", 0))
    }

    @Test
    fun a_negative_count_is_treated_as_none() {
        // Cannot happen from `OrbitNotes.count`, and is here because the alternative reads as "-1
        // notes" on a phone if it ever does.
        assertEquals("Looking for laptop…", shadeSummary("Looking for laptop…", -3))
    }

    @Test
    fun one_note_is_singular() {
        assertEquals("Connected to rohi-s · 1 note", shadeSummary("Connected to rohi-s", 1))
    }

    @Test
    fun more_than_one_is_plural() {
        assertEquals("Connected to rohi-s · 4 notes", shadeSummary("Connected to rohi-s", 4))
    }

    @Test
    fun the_status_is_never_rewritten() {
        // The status strings are written at the call sites in `OrbitService` and carry the peer's own
        // device name, including the ellipsis characters. This function must pass them through
        // untouched — trimming or capitalising here would silently disagree with the log lines.
        val odd = "Reconnecting to  rohi-s…"
        assertEquals("$odd · 2 notes", shadeSummary(odd, 2))
    }
}
