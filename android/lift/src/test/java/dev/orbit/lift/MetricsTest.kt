package dev.orbit.lift

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.LocalDate

/**
 * The arithmetic, pinned. These are the parts where being wrong is invisible on screen — a streak
 * that silently counts the wrong thing looks exactly like one that counts the right thing.
 */
class MetricsTest {

    @Test fun `the question that chose the formula`() {
        // 2 reps at 15kg against 10 reps at 7.5kg. For strength the heavy double wins; for work
        // done the lighter set wins by 2.5x. Both are true, which is why both get plotted.
        assertEquals(16.0, Metrics.e1rm(15.0, 2), 0.01)
        assertEquals(10.0, Metrics.e1rm(7.5, 10), 0.01)
        assertEquals(30.0, Metrics.volume(15.0, 2), 0.01)
        assertEquals(75.0, Metrics.volume(7.5, 10), 0.01)
    }

    @Test fun `e1rm is monotonic in both weight and reps`() {
        assertTrue(Metrics.e1rm(50.0, 8) > Metrics.e1rm(45.0, 8))
        assertTrue(Metrics.e1rm(50.0, 10) > Metrics.e1rm(50.0, 8))
    }

    @Test fun `nonsense in, zero out`() {
        assertEquals(0.0, Metrics.e1rm(0.0, 10), 0.0)
        assertEquals(0.0, Metrics.e1rm(50.0, 0), 0.0)
        assertEquals(0.0, Metrics.volume(-5.0, 5), 0.0)
    }

    @Test fun `a rest day does not break the streak`() {
        val d = LocalDate.of(2026, 9, 16)
        val days = listOf(d, d.minusDays(7), d.minusDays(14))
        assertEquals(3, Metrics.weekStreak(days, d))
    }

    @Test fun `a missed week ends it`() {
        val d = LocalDate.of(2026, 9, 16)
        val days = listOf(d, d.minusWeeks(2), d.minusWeeks(3))
        assertEquals(1, Metrics.weekStreak(days, d))
    }

    @Test fun `an untrained week still in progress does not end it`() {
        // Trained last week, nothing yet this week. Monday morning should not read zero.
        val d = LocalDate.of(2026, 9, 16)
        val days = listOf(d.minusWeeks(1), d.minusWeeks(2))
        assertEquals(2, Metrics.weekStreak(days, d))
    }

    @Test fun `no history is not a streak`() {
        assertEquals(0, Metrics.weekStreak(emptyList(), LocalDate.of(2026, 9, 16)))
        assertEquals(0, Metrics.longestWeekStreak(emptyList()))
    }

    @Test fun `longest streak spans the whole history`() {
        val d = LocalDate.of(2026, 9, 16)
        val days = listOf(d, d.minusWeeks(5), d.minusWeeks(6), d.minusWeeks(7), d.minusWeeks(8))
        assertEquals(4, Metrics.longestWeekStreak(days))
    }

    @Test fun `coming back from a layoff backs the weight off, an ordinary gap does not`() {
        assertEquals(1.0, Metrics.returnFactor(3), 0.001)
        assertEquals(1.0, Metrics.returnFactor(14), 0.001)
        assertTrue(Metrics.returnFactor(30) < 1.0)
        // The 149-day gap this user actually took must not floor below 60%.
        assertEquals(0.60, Metrics.returnFactor(149), 0.001)
    }

    @Test fun `weights land on real plates`() {
        assertEquals(47.5, Metrics.toPlate(47.3), 0.001)
        assertEquals(45.0, Metrics.toPlate(44.1), 0.001)
    }

    @Test fun `monday of any day is that week's monday`() {
        val wed = LocalDate.of(2026, 9, 16)
        val mon = Metrics.mondayOf(wed)
        assertEquals(java.time.DayOfWeek.MONDAY, mon.dayOfWeek)
        assertEquals(mon, Metrics.mondayOf(mon))
    }
}
