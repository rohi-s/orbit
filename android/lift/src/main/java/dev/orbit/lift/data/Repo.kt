package dev.orbit.lift.data

import android.content.Context
import android.database.Cursor
import dev.orbit.lift.Metrics
import java.time.LocalDate

/**
 * Every query the app makes. Hand-written SQL, one place.
 */
class Repo(ctx: Context) {

    private val helper = Db(ctx.applicationContext)
    private val db get() = helper.writableDatabase

    private fun <T> Cursor.mapAll(f: (Cursor) -> T): List<T> =
        use { c -> ArrayList<T>().also { while (c.moveToNext()) it.add(f(c)) } }

    // ── library ──────────────────────────────────────────────────────────────

    fun exercises(): List<Exercise> =
        db.rawQuery("SELECT id,name,muscle FROM exercise ORDER BY sort, name", null)
            .mapAll { Exercise(it.getLong(0), it.getString(1), it.getString(2)) }

    fun exercise(id: Long): Exercise? =
        db.rawQuery("SELECT id,name,muscle FROM exercise WHERE id=?", arrayOf("$id"))
            .mapAll { Exercise(it.getLong(0), it.getString(1), it.getString(2)) }.firstOrNull()

    // ── today ────────────────────────────────────────────────────────────────

    private fun sessionId(day: LocalDate, create: Boolean): Long? {
        val d = day.toString()
        db.rawQuery("SELECT id FROM session WHERE day=?", arrayOf(d)).use {
            if (it.moveToNext()) return it.getLong(0)
        }
        if (!create) return null
        db.execSQL("INSERT INTO session(day) VALUES(?)", arrayOf(d))
        db.rawQuery("SELECT id FROM session WHERE day=?", arrayOf(d)).use {
            if (it.moveToNext()) return it.getLong(0)
        }
        return null
    }

    /**
     * What to show on Today: the weekday's planned exercises first, then anything already logged
     * today that the plan did not mention.
     *
     * The plan is only an ordering. Nothing here reports a shortfall, because doing two of three is
     * not a shortfall — it is a workout.
     */
    fun today(day: LocalDate): List<PlannedExercise> {
        val dow = day.dayOfWeek.value
        val planned = db.rawQuery(
            """SELECT e.id, e.name, e.muscle FROM plan p
               JOIN exercise e ON e.id = p.exercise_id
               WHERE p.dow = ? ORDER BY p.pos""", arrayOf("$dow"))
            .mapAll { Exercise(it.getLong(0), it.getString(1), it.getString(2)) }

        val sid = sessionId(day, create = false)
        val doneCounts = HashMap<Long, Int>()
        val extra = ArrayList<Exercise>()
        if (sid != null) {
            db.rawQuery(
                """SELECT e.id, e.name, e.muscle, COUNT(*) FROM set_entry s
                   JOIN exercise e ON e.id = s.exercise_id
                   WHERE s.session_id = ? GROUP BY e.id ORDER BY MIN(s.id)""", arrayOf("$sid"))
                .mapAll { Triple(Exercise(it.getLong(0), it.getString(1), it.getString(2)), it.getInt(3), 0) }
                .forEach { (ex, n, _) ->
                    doneCounts[ex.id] = n
                    if (planned.none { it.id == ex.id }) extra.add(ex)
                }
        }

        return (planned.map { it to true } + extra.map { it to false }).map { (ex, fromPlan) ->
            PlannedExercise(
                exercise = ex,
                fromPlan = fromPlan,
                setsToday = doneCounts[ex.id] ?: 0,
                lastWeight = lastWorkingWeight(ex.id, day),
                pr = prFor(ex.id),
            )
        }
    }

    // ── one exercise ─────────────────────────────────────────────────────────

    /** Heaviest ever, which is what the PR badge shows. */
    fun prFor(exerciseId: Long): Double? =
        db.rawQuery("SELECT MAX(weight) FROM set_entry WHERE exercise_id=?", arrayOf("$exerciseId"))
            .use { if (it.moveToNext() && !it.isNull(0)) it.getDouble(0) else null }

    /** Best estimated 1RM ever, computed in SQL so the whole table is not pulled into memory. */
    fun bestE1rm(exerciseId: Long): Double? =
        db.rawQuery("SELECT MAX(weight * (1.0 + reps/30.0)) FROM set_entry WHERE exercise_id=?",
            arrayOf("$exerciseId"))
            .use { if (it.moveToNext() && !it.isNull(0)) it.getDouble(0) else null }

    private fun lastWorkingWeight(exerciseId: Long, before: LocalDate): Double? =
        db.rawQuery(
            """SELECT s.weight FROM set_entry s JOIN session ss ON ss.id = s.session_id
               WHERE s.exercise_id = ? AND ss.day < ?
               ORDER BY ss.day DESC, s.weight DESC LIMIT 1""",
            arrayOf("$exerciseId", before.toString()))
            .use { if (it.moveToNext()) it.getDouble(0) else null }

    /**
     * The previous session's sets for this exercise — what the grid pre-fills with.
     *
     * Strictly *before* today, so re-opening an exercise mid-session does not suggest what was just
     * done as if it were history.
     */
    fun lastTime(exerciseId: Long, before: LocalDate): LastTime? {
        val day = db.rawQuery(
            """SELECT ss.day FROM set_entry s JOIN session ss ON ss.id = s.session_id
               WHERE s.exercise_id = ? AND ss.day < ? ORDER BY ss.day DESC LIMIT 1""",
            arrayOf("$exerciseId", before.toString()))
            .use { if (it.moveToNext()) it.getString(0) else null } ?: return null
        val sets = db.rawQuery(
            """SELECT s.id,s.session_id,s.exercise_id,s.set_no,s.reps,s.weight,s.drop_reps,s.drop_weight,s.note
               FROM set_entry s JOIN session ss ON ss.id = s.session_id
               WHERE s.exercise_id = ? AND ss.day = ? ORDER BY s.set_no""",
            arrayOf("$exerciseId", day))
            .mapAll { readSet(it) }
        return LastTime(LocalDate.parse(day), sets)
    }

    fun setsFor(exerciseId: Long, day: LocalDate): List<SetEntry> {
        val sid = sessionId(day, create = false) ?: return emptyList()
        return db.rawQuery(
            """SELECT id,session_id,exercise_id,set_no,reps,weight,drop_reps,drop_weight,note
               FROM set_entry WHERE session_id=? AND exercise_id=? ORDER BY set_no""",
            arrayOf("$sid", "$exerciseId")).mapAll { readSet(it) }
    }

    private fun readSet(c: Cursor) = SetEntry(
        id = c.getLong(0), sessionId = c.getLong(1), exerciseId = c.getLong(2),
        setNo = c.getInt(3), reps = c.getInt(4), weight = c.getDouble(5),
        dropReps = if (c.isNull(6)) null else c.getInt(6),
        dropWeight = if (c.isNull(7)) null else c.getDouble(7),
        note = if (c.isNull(8)) null else c.getString(8),
    )

    /**
     * Replace the day's sets for one exercise, in a transaction.
     *
     * Replace rather than merge because the grid shows every set at once and is therefore the whole
     * truth for that exercise on that day. Deleting a row in the UI has to mean it is gone, and a
     * merge would quietly resurrect it.
     */
    fun saveSets(exerciseId: Long, day: LocalDate, drafts: List<SetDraft>, note: String?) {
        val sid = sessionId(day, create = true) ?: return
        val now = System.currentTimeMillis()
        db.beginTransaction()
        try {
            db.execSQL("DELETE FROM set_entry WHERE session_id=? AND exercise_id=?",
                arrayOf("$sid", "$exerciseId"))
            var n = 0
            drafts.forEach { d ->
                val reps = d.reps.trim().toIntOrNull() ?: return@forEach
                val w = d.weight.trim().replace(',', '.').toDoubleOrNull() ?: return@forEach
                if (reps <= 0 || w <= 0) return@forEach
                n++
                db.execSQL(
                    """INSERT INTO set_entry(session_id,exercise_id,set_no,reps,weight,drop_reps,drop_weight,note,logged_at)
                       VALUES(?,?,?,?,?,?,?,?,?)""",
                    arrayOf<Any?>(sid, exerciseId, n, reps, w,
                        d.dropReps.trim().toIntOrNull(),
                        d.dropWeight.trim().replace(',', '.').toDoubleOrNull(),
                        if (n == 1) note?.ifBlank { null } else null, now))
            }
            // A session with nothing in it is noise in the streak and the calendar.
            db.execSQL("DELETE FROM session WHERE id=? AND NOT EXISTS(SELECT 1 FROM set_entry WHERE session_id=?)",
                arrayOf("$sid", "$sid"))
            db.setTransactionSuccessful()
        } finally { db.endTransaction() }
    }

    /** Per-session best set and total volume, oldest first. The History chart. */
    fun history(exerciseId: Long): List<ExerciseHistory> =
        db.rawQuery(
            """SELECT ss.day,
                      MAX(s.weight * (1.0 + s.reps/30.0)),
                      SUM(s.weight * s.reps),
                      MAX(s.weight)
               FROM set_entry s JOIN session ss ON ss.id = s.session_id
               WHERE s.exercise_id = ? GROUP BY ss.day ORDER BY ss.day""",
            arrayOf("$exerciseId"))
            .mapAll { ExerciseHistory(LocalDate.parse(it.getString(0)), it.getDouble(1), it.getDouble(2), it.getDouble(3)) }

    // ── stats ────────────────────────────────────────────────────────────────

    fun trainedDays(): List<LocalDate> =
        db.rawQuery("SELECT day FROM session ORDER BY day", null)
            .mapAll { LocalDate.parse(it.getString(0)) }

    fun stats(today: LocalDate): Stats {
        val days = trainedDays()
        val totals = db.rawQuery("SELECT COUNT(*), COALESCE(SUM(weight*reps),0) FROM set_entry", null)
            .use { if (it.moveToNext()) it.getInt(0) to it.getDouble(1) else 0 to 0.0 }
        val last = days.lastOrNull { it <= today }
        return Stats(
            currentStreak = Metrics.weekStreak(days, today),
            longestStreak = Metrics.longestWeekStreak(days),
            totalSessions = days.size,
            totalSets = totals.first,
            totalVolumeKg = totals.second,
            daysSinceLast = last?.let { java.time.temporal.ChronoUnit.DAYS.between(it, today).toInt() },
            trainedDays = days.toHashSet(),
        )
    }

    /** Volume per muscle over the last `days`, for the balance bars on Today. */
    fun volumeByMuscle(since: LocalDate): List<Pair<String, Double>> =
        db.rawQuery(
            """SELECT e.muscle, SUM(s.weight*s.reps) FROM set_entry s
               JOIN exercise e ON e.id=s.exercise_id
               JOIN session ss ON ss.id=s.session_id
               WHERE ss.day >= ? GROUP BY e.muscle ORDER BY 2 DESC""",
            arrayOf(since.toString()))
            .mapAll { it.getString(0) to it.getDouble(1) }

    fun lastTrainedByMuscle(): Map<String, LocalDate> =
        db.rawQuery(
            """SELECT e.muscle, MAX(ss.day) FROM set_entry s
               JOIN exercise e ON e.id=s.exercise_id
               JOIN session ss ON ss.id=s.session_id GROUP BY e.muscle""", null)
            .mapAll { it.getString(0) to LocalDate.parse(it.getString(1)) }.toMap()

    // ── session timing ───────────────────────────────────────────────────────

    /** Millis in and out for a day. Either may be null: started-but-not-finished is a real state. */
    fun sessionTimes(day: LocalDate): Pair<Long?, Long?> =
        db.rawQuery("SELECT started_at, ended_at FROM session WHERE day=?", arrayOf(day.toString()))
            .use {
                if (it.moveToNext())
                    (if (it.isNull(0)) null else it.getLong(0)) to (if (it.isNull(1)) null else it.getLong(1))
                else null to null
            }

    fun startSession(day: LocalDate) {
        val sid = sessionId(day, create = true) ?: return
        // Only if unset, so reopening the app mid-workout cannot quietly restart the clock.
        db.execSQL("UPDATE session SET started_at=? WHERE id=? AND started_at IS NULL",
            arrayOf<Any>(System.currentTimeMillis(), sid))
    }

    fun endSession(day: LocalDate) {
        val sid = sessionId(day, create = true) ?: return
        db.execSQL("UPDATE session SET ended_at=? WHERE id=?",
            arrayOf<Any>(System.currentTimeMillis(), sid))
    }

    fun clearSessionTimes(day: LocalDate) {
        val sid = sessionId(day, create = false) ?: return
        db.execSQL("UPDATE session SET started_at=NULL, ended_at=NULL WHERE id=?", arrayOf("$sid"))
    }

    /** Median minutes in the gym, over sessions that recorded both ends. */
    fun medianSessionMinutes(): Int? {
        val mins = db.rawQuery(
            "SELECT (ended_at - started_at)/60000 FROM session WHERE started_at IS NOT NULL AND ended_at IS NOT NULL AND ended_at > started_at",
            null).mapAll { it.getInt(0) }.sorted()
        return if (mins.isEmpty()) null else mins[mins.size / 2]
    }

    // ── deletion ─────────────────────────────────────────────────────────────

    /** Remove an exercise from a day entirely — for one added by mistake. */
    fun deleteExerciseFromDay(exerciseId: Long, day: LocalDate) {
        val sid = sessionId(day, create = false) ?: return
        db.beginTransaction()
        try {
            db.execSQL("DELETE FROM set_entry WHERE session_id=? AND exercise_id=?",
                arrayOf("$sid", "$exerciseId"))
            // An empty day should not count as a session, but a day whose only record is the clock
            // still did happen, so the timing columns keep it alive.
            db.execSQL("""DELETE FROM session WHERE id=?
                          AND NOT EXISTS(SELECT 1 FROM set_entry WHERE session_id=?)
                          AND started_at IS NULL""", arrayOf("$sid", "$sid"))
            db.setTransactionSuccessful()
        } finally { db.endTransaction() }
    }

    /** Exercises with at least one logged set — what the Progress card swipes through. */
    fun recordedExercises(): List<Exercise> =
        db.rawQuery(
            """SELECT e.id, e.name, e.muscle FROM exercise e
               WHERE EXISTS(SELECT 1 FROM set_entry s WHERE s.exercise_id = e.id)
               ORDER BY e.sort, e.name""", null)
            .mapAll { Exercise(it.getLong(0), it.getString(1), it.getString(2)) }

    // ── sync ─────────────────────────────────────────────────────────────────
    //
    // Whole-table reads, used only by Sync. Deliberately not filtered or paged: the push replaces
    // the hub's copy wholesale, so a partial read would silently truncate the history there.

    /** Every session, with its clock. `(id, day, (started_at, ended_at))`. */
    fun allSessionsForSync(): List<Triple<Long, String, Pair<Long?, Long?>>> =
        db.rawQuery("SELECT id, day, started_at, ended_at FROM session ORDER BY day", null)
            .mapAll {
                Triple(it.getLong(0), it.getString(1),
                    (if (it.isNull(2)) null else it.getLong(2)) to
                    (if (it.isNull(3)) null else it.getLong(3)))
            }

    /** Every logged set. */
    fun allSetsForSync(): List<SetEntry> =
        db.rawQuery(
            """SELECT id,session_id,exercise_id,set_no,reps,weight,drop_reps,drop_weight,note
               FROM set_entry ORDER BY id""", null).mapAll { readSet(it) }

    // ── body weight ──────────────────────────────────────────────────────────

    fun bodyweights(): List<Pair<LocalDate, Double>> =
        db.rawQuery("SELECT day,kg FROM bodyweight ORDER BY day", null)
            .mapAll { LocalDate.parse(it.getString(0)) to it.getDouble(1) }

    fun saveBodyweight(day: LocalDate, kg: Double) =
        db.execSQL("INSERT OR REPLACE INTO bodyweight(day,kg) VALUES(?,?)", arrayOf<Any>(day.toString(), kg))

    /**
     * Whether to ask for body weight — every 10 days, never sooner.
     *
     * Four entries in nine months says this must never become a nag, so the interval is wide and a
     * dismissal is remembered for the full period rather than until the next launch.
     */
    fun bodyweightDue(today: LocalDate): Boolean {
        val last = bodyweights().lastOrNull()?.first
        val snoozed = pref("bw_snoozed")?.let { runCatching { LocalDate.parse(it) }.getOrNull() }
        if (snoozed != null && java.time.temporal.ChronoUnit.DAYS.between(snoozed, today) < 10) return false
        if (last == null) return true
        return java.time.temporal.ChronoUnit.DAYS.between(last, today) >= 10
    }

    fun snoozeBodyweight(today: LocalDate) = setPref("bw_snoozed", today.toString())

    fun pref(k: String): String? =
        db.rawQuery("SELECT v FROM prefs WHERE k=?", arrayOf(k))
            .use { if (it.moveToNext()) it.getString(0) else null }

    fun setPref(k: String, v: String) =
        db.execSQL("INSERT OR REPLACE INTO prefs(k,v) VALUES(?,?)", arrayOf<Any>(k, v))
}
