package dev.orbit.lift.data

import java.time.LocalDate

data class Exercise(val id: Long, val name: String, val muscle: String)

/** One logged set. `dropReps`/`dropWeight` exist so a drop set stops living in the notes field. */
data class SetEntry(
    val id: Long,
    val sessionId: Long,
    val exerciseId: Long,
    val setNo: Int,
    val reps: Int,
    val weight: Double,
    val dropReps: Int? = null,
    val dropWeight: Double? = null,
    val note: String? = null,
)

/** What the grid edits: one row, not yet necessarily saved. */
data class SetDraft(
    var reps: String,
    var weight: String,
    var dropReps: String = "",
    var dropWeight: String = "",
    val existingId: Long? = null,
)

data class ExerciseHistory(val day: LocalDate, val bestE1rm: Double, val volume: Double, val topWeight: Double)

data class LastTime(val day: LocalDate, val sets: List<SetEntry>)

/** A single entry on the Today screen. */
data class PlannedExercise(
    val exercise: Exercise,
    val fromPlan: Boolean,
    val setsToday: Int,
    val lastWeight: Double?,
    val pr: Double?,
)

data class Stats(
    val currentStreak: Int,
    val longestStreak: Int,
    val totalSessions: Int,
    val totalSets: Int,
    val totalVolumeKg: Double,
    val daysSinceLast: Int?,
    val trainedDays: Set<LocalDate>,
)
