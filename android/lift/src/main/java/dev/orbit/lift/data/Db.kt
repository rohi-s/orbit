package dev.orbit.lift.data

import android.content.Context
import android.database.sqlite.SQLiteDatabase
import android.database.sqlite.SQLiteOpenHelper
import android.util.Log

/**
 * Storage. Plain SQLite, deliberately.
 *
 * Room would mean adding KSP to the build for five tables whose queries are hand-written anyway.
 * The ask here was reliability, and the most reliable dependency is the one that is not there.
 *
 * ## The phone is the source of truth
 *
 * Nothing in this file knows about the network. A set is committed locally before anything else can
 * happen, because the gym has no Wi-Fi and that has to be irrelevant. Sync, when it exists, is a
 * one-way push out of here — never a merge back in, so there is no conflict resolution to get wrong.
 */
class Db(private val ctx: Context) : SQLiteOpenHelper(ctx, NAME, null, VERSION) {

    companion object {
        const val NAME = "lift.db"
        const val VERSION = 2
        private const val TAG = "LiftDb"
    }

    override fun onConfigure(db: SQLiteDatabase) {
        db.setForeignKeyConstraintsEnabled(true)
    }

    override fun onCreate(db: SQLiteDatabase) {
        db.execSQL("""
            CREATE TABLE exercise(
              id INTEGER PRIMARY KEY,
              name TEXT NOT NULL UNIQUE,
              muscle TEXT NOT NULL,
              sort INTEGER NOT NULL DEFAULT 0
            )""".trimIndent())

        // The weekday split, and nothing stronger than a suggestion. Doing two of three chest
        // exercises is a complete workout, so nothing here is ever compared against what was done.
        db.execSQL("""
            CREATE TABLE plan(
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              dow INTEGER NOT NULL,
              pos INTEGER NOT NULL,
              exercise_id INTEGER NOT NULL REFERENCES exercise(id)
            )""".trimIndent())

        db.execSQL("""
            CREATE TABLE session(
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              day TEXT NOT NULL UNIQUE,
              started_at INTEGER,
              ended_at INTEGER
            )""".trimIndent())

        // `logged_at` is kept per set even though logging happens in batches, because it costs
        // nothing and it is the only reason the 116-second entry gap was measurable at all. Data
        // about how the app is used is worth more than it looks.
        db.execSQL("""
            CREATE TABLE set_entry(
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              session_id INTEGER NOT NULL REFERENCES session(id) ON DELETE CASCADE,
              exercise_id INTEGER NOT NULL REFERENCES exercise(id),
              set_no INTEGER NOT NULL,
              reps INTEGER NOT NULL,
              weight REAL NOT NULL,
              drop_reps INTEGER,
              drop_weight REAL,
              note TEXT,
              logged_at INTEGER
            )""".trimIndent())

        db.execSQL("CREATE TABLE bodyweight(day TEXT PRIMARY KEY, kg REAL NOT NULL)")
        db.execSQL("CREATE TABLE prefs(k TEXT PRIMARY KEY, v TEXT NOT NULL)")
        db.execSQL("CREATE INDEX idx_set_ex ON set_entry(exercise_id)")
        db.execSQL("CREATE INDEX idx_set_sess ON set_entry(session_id)")
        db.execSQL("CREATE INDEX idx_plan_dow ON plan(dow, pos)")

        seed(db)
    }

    /**
     * Nine months of real history, imported from the spreadsheet at first run.
     *
     * This matters more than it sounds: without it every exercise shows no PR, no last weight and
     * no trend on day one, which is precisely the information that makes the app worth opening.
     * 841 sets across 45 sessions.
     */
    private fun seed(db: SQLiteDatabase) {
        val t0 = System.currentTimeMillis()
        var n = 0
        try {
            ctx.assets.open("seed.sql").bufferedReader().useLines { lines ->
                db.beginTransaction()
                try {
                    lines.forEach { raw ->
                        val s = raw.trim()
                        if (s.isNotEmpty() && !s.startsWith("--")) { db.execSQL(s); n++ }
                    }
                    db.setTransactionSuccessful()
                } finally { db.endTransaction() }
            }
            Log.i(TAG, "seeded $n rows in ${System.currentTimeMillis() - t0} ms")
        } catch (e: Exception) {
            // A failed seed must not leave an unusable app. The schema is already created, so an
            // empty database is a working one — it just starts from nothing.
            Log.e(TAG, "seed failed after $n rows: ${e.message}")
        }
    }

    /**
     * v1 -> v2 adds time in and time out.
     *
     * ALTER TABLE rather than a rebuild: the history is the whole value of this database and a
     * recreate-and-copy migration is the classic way to lose it. Both columns are nullable, so
     * every session already recorded stays valid with no back-fill and no guesses about when a
     * workout in January started.
     */
    override fun onUpgrade(db: SQLiteDatabase, old: Int, new: Int) {
        if (old < 2) {
            db.execSQL("ALTER TABLE session ADD COLUMN started_at INTEGER")
            db.execSQL("ALTER TABLE session ADD COLUMN ended_at INTEGER")
            Log.i(TAG, "migrated to v2: session timing")
        }
    }
}
