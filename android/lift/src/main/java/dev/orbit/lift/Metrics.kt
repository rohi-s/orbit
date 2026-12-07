package dev.orbit.lift

import java.time.LocalDate
import kotlin.math.roundToInt

/**
 * The arithmetic, kept pure and away from the database and the UI.
 *
 * This file exists separately because it is the half that can be checked without a phone in the
 * loop — the companion app learned that the expensive way, when a slider bug read perfectly in the
 * source and behaved terribly on the device. See `MetricsTest`.
 */
object Metrics {

    /**
     * Estimated one-rep max, Epley: `w x (1 + reps / 30)`.
     *
     * Chosen over Brzycki against this user's actual distribution, not in the abstract. The two
     * agree closely from 4-12 reps, which is 95% of the logged sets, but 41 sets sit at 14-18 reps
     * and Brzycki's `36 / (37 - reps)` runs away up there — it is undefined at 37. Epley stays
     * well behaved across the whole range, so one formula covers everything and no set has to be
     * explained away.
     *
     * This is what answers "is 2 x 15kg better than 10 x 7.5kg?": 16.0 against 10.0, so yes, for
     * strength. Volume says the opposite, which is why [volume] is plotted alongside rather than
     * instead.
     */
    fun e1rm(weight: Double, reps: Int): Double {
        if (weight <= 0 || reps <= 0) return 0.0
        return weight * (1.0 + reps / 30.0)
    }

    /** Work done in one set. The hypertrophy half of the picture. */
    fun volume(weight: Double, reps: Int): Double =
        if (weight <= 0 || reps <= 0) 0.0 else weight * reps

    /** Round to the nearest 0.1 for display without dragging in a formatter. */
    fun oneDp(v: Double): Double = (v * 10.0).roundToInt() / 10.0

    /**
     * The streak, counted in **weeks that contain at least one session**, not consecutive days.
     *
     * A six-day split means an ordinary rest day would break a day-counted streak that was never
     * actually broken, which would make the number a liar and therefore useless. A week is the
     * honest unit for a weekly split.
     *
     * The current week counts only once it has a session in it, so the number never flatters — but
     * an empty week that is still in progress does not end the streak either, because there is
     * still time to train. That asymmetry is deliberate: the streak should not punish Monday
     * morning.
     */
    fun weekStreak(days: List<LocalDate>, today: LocalDate): Int {
        if (days.isEmpty()) return 0
        val weeks = days.map { mondayOf(it) }.toHashSet()
        val thisWeek = mondayOf(today)
        var cursor = if (weeks.contains(thisWeek)) thisWeek else thisWeek.minusWeeks(1)
        var n = 0
        while (weeks.contains(cursor)) { n++; cursor = cursor.minusWeeks(1) }
        return n
    }

    /** Longest run of consecutive weeks containing a session, over all history. */
    fun longestWeekStreak(days: List<LocalDate>): Int {
        if (days.isEmpty()) return 0
        val weeks = days.map { mondayOf(it) }.distinct().sorted()
        var best = 1; var run = 1
        for (i in 1 until weeks.size) {
            run = if (weeks[i - 1].plusWeeks(1) == weeks[i]) run + 1 else 1
            if (run > best) best = run
        }
        return best
    }

    fun mondayOf(d: LocalDate): LocalDate = d.minusDays(((d.dayOfWeek.value + 6) % 7).toLong())

    /**
     * What to suggest after a layoff.
     *
     * Returning from 149 days off, this user's Lat Pulldown went 37.5 -> 30, which is correct and
     * healthy. Showing an untouchable PR on that morning is worse than useless, so past a
     * fortnight the suggestion is deliberately backed off — roughly 10% per additional fortnight,
     * floored at 60%, and never applied to a gap short enough to be an ordinary rest.
     */
    fun returnFactor(daysSinceLast: Int): Double = when {
        daysSinceLast <= 14 -> 1.0
        else -> maxOf(0.60, 1.0 - 0.10 * ((daysSinceLast - 14) / 14.0 + 1.0))
    }

    /** Weight rounded to the nearest 2.5 kg, which is what the plates and the machine stack allow. */
    fun toPlate(kg: Double): Double = (kg / 2.5).roundToInt() * 2.5
}
