package dev.orbit.companion

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.RemoteInput
import android.content.Context
import android.content.Intent
import android.util.Log
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.add
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put

/**
 * The one line a collapsed note notification shows.
 *
 * Two things went wrong with taking `lines().first()`. A note that opens with a blank line showed an
 * **empty** notification — the text was all there under `BigTextStyle`, but collapsed it looked like a
 * note with nothing in it. And a three-line note was indistinguishable from a one-line note, so there
 * was no way to tell from the shade whether expanding was worth it.
 *
 * So: the first line that actually has something on it, and a trailing ellipsis **only when more text
 * follows**. Never on a note that is genuinely one line, because there the ellipsis would be a lie
 * about content that does not exist — and a long single line is already truncated by Android, which is
 * a different thing being said with the same glyph.
 */
internal fun collapsedPreview(text: String): String {
    val lines = text.lines()
    val head = lines.indexOfFirst { it.isNotBlank() }
    if (head < 0) return ""
    val more = lines.drop(head + 1).any { it.isNotBlank() }
    return if (more) "${lines[head].trim()} …" else lines[head].trim()
}


/**
 * Sticky notes on the phone, as notifications.
 *
 * ## Why notifications rather than a screen
 *
 * A sticky note is something that sits in view until dealt with, which is what a persistent notification
 * already is. It also means notes need no new screen, and — because Android notifications carry a text
 * input — a note can be *written* from the shade without opening anything.
 *
 * ## Editing is replying
 *
 * Each note's notification has a reply field. Typing in it replaces the note's text and syncs the change.
 * Creating a note is the same gesture in a different place: the **"Add note"** action on Orbit's one
 * persistent notification carries an identical reply field, so there is exactly one thing to learn.
 * That field used to be a blank "New note" notification of its own, and it was retired by backlog #29 —
 * three pieces of Orbit chrome in the shade before a single note existed was the complaint. See
 * [OrbitShade].
 *
 * ## Deleting is a button, not a swipe
 *
 * Dismissing a notification is far too easy to do by accident to mean "delete this permanently on both
 * devices". A swipe just hides it until the next sync brings it back; the Delete action is what deletes.
 */
object OrbitNotes {

    const val PLUGIN = "notes"
    private const val TAG = "OrbitNotes"
    private const val CHANNEL = "orbit-notes"

    /** Notification ids are derived from the note id, offset so they cannot clash with other features. */
    private const val ID_BASE = 5000

    const val KEY_REPLY = "orbit.note.reply"

    private data class Note(
        val id: String,
        val text: String,
        val updatedAt: Long,
        val pinned: Boolean,
    )

    private const val PREFS = "orbit-notes"
    private const val KEY_NOTES = "notes"

    private var notes: MutableMap<String, Note> = LinkedHashMap()
    private var loaded = false

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /**
     * Notes are kept on disk as well as in memory.
     *
     * The notifications outlive this process — they are `setOngoing`, and the process is killed routinely
     * on this device — so a singleton-only map produced ghosts: editing a note after a kill found no entry,
     * sent `pinned = false` and a fresh `at`, and silently unpinned the note and destroyed its creation
     * time on the laptop.
     */
    private fun load(ctx: Context) {
        if (loaded) return
        loaded = true
        val raw = prefs(ctx).getString(KEY_NOTES, null) ?: return
        runCatching {
            val arr = orbitJson.parseToJsonElement(raw).jsonArray
            val map = LinkedHashMap<String, Note>()
            for (e in arr) parse(e.jsonObject)?.let { map[it.id] = it }
            notes = map
            Log.i(TAG, "restored ${notes.size} note(s) from disk")
        }.onFailure { Log.w(TAG, "could not restore notes: ${it.message}") }
    }

    private fun persist(ctx: Context) {
        runCatching {
            val arr = buildJsonArray {
                for (n in notes.values) add(buildJsonObject {
                    put("id", n.id); put("text", n.text)
                    put("updated_at", n.updatedAt); put("pinned", n.pinned)
                })
            }
            prefs(ctx).edit().putString(KEY_NOTES, arr.toString()).apply()
        }.onFailure { Log.w(TAG, "could not save notes: ${it.message}") }
    }

    // -----------------------------------------------------------------------
    // From the laptop
    // -----------------------------------------------------------------------

    suspend fun onPacket(ctx: Context, body: JsonObject) {
        load(ctx)
        when (val op = body.str("op")) {
            "sync" -> {
                val incoming = runCatching {
                    body["notes"]?.jsonArray?.mapNotNull { parse(it.jsonObject) }
                }.getOrNull().orEmpty()
                // Tombstones are honoured by dropping anything they cover. The phone does not keep its own
                // tombstones: the laptop is the side with durable storage, and re-sending a delete it
                // already knows about is harmless.
                val deleted = runCatching {
                    body["tombstones"]?.jsonObject?.keys?.toSet()
                }.getOrNull().orEmpty()

                val previousIds = notes.keys.toSet()

                // ── Merge, do not replace ────────────────────────────────────────────────
                //
                // This block used to be `notes = LinkedHashMap()` followed by the incoming set, which
                // made the laptop's view authoritative and destroyed anything the phone knew and it did
                // not. That is the bug behind *"the notes arent pushed to laptop"*, and the actual
                // behaviour was worse than the report: a note written on the phone with the laptop away
                // was saved locally, the user was told "it will sync when the laptop is back", and then
                // the next reconnect **deleted it** — the laptop's sync did not mention it, so the
                // replace dropped it and `cancel` took its notification away. The promise in that toast
                // was the one thing the code could not keep.
                //
                // The daemon's own note says the two sides "merge with the same rule [so] they converge
                // without needing a leader". The daemon was merging. This side was not, so there was a
                // leader after all, and it was the one without the new note.
                //
                // The rule, matching `Store::merge_note` exactly: a tombstone beats everything, and
                // otherwise the later `updatedAt` wins.
                val merged = LinkedHashMap<String, Note>()
                for (n in incoming) if (n.id !in deleted) merged[n.id] = n

                // Anything local the laptop has not got, or has an older copy of, has to travel. Sent as
                // individual `put`s rather than a phone-side `sync`: the daemon already merges a `put`
                // and — checked, not assumed — does not answer one with a sync of its own, so this
                // cannot start the ping-pong the `reply` flag exists to prevent.
                val owed = mutableListOf<Note>()
                for ((id, mine) in notes) {
                    if (id in deleted)
                        continue          // genuinely deleted on the laptop; the tombstone is the truth
                    val theirs = merged[id]
                    if (theirs == null || mine.updatedAt > theirs.updatedAt) {
                        merged[id] = mine
                        owed += mine
                    }
                }
                notes = merged

                // Cancel what is no longer here. `redraw` only ever *shows* notes, so a note dropped by a
                // sync left its notification in the shade for ever — the phone could accumulate but never
                // clean up, and editing a ghost re-created the note on the laptop. Observed live: two
                // notes on the laptop, three notifications on the phone.
                //
                // Still correct with merging, and this is exactly what tombstones buy: a note the laptop
                // really deleted arrives as a tombstone and is dropped above, so it still disappears
                // here. Only notes the laptop has merely never *heard of* survive now.
                for (gone in previousIds - notes.keys) cancel(ctx, gone)
                persist(ctx)
                Log.i(TAG, "synced ${notes.size} note(s), ${deleted.size} tombstone(s), " +
                    "${(previousIds - notes.keys).size} withdrawn, ${owed.size} owed to the laptop")
                redraw(ctx)

                // Self-limiting: once the laptop has merged these, its next sync includes them, `theirs`
                // is no longer null and nothing is owed. No retry timer, no outbox to keep consistent.
                for (n in owed) {
                    Log.i(TAG, "pushing note ${n.id}, which the laptop did not have")
                    OrbitBus.send(PLUGIN, buildJsonObject {
                        put("op", "put")
                        put("note", buildJsonObject {
                            put("id", n.id)
                            put("text", n.text)
                            put("at", n.updatedAt)
                            put("updated_at", n.updatedAt)
                            put("source", "phone")
                            put("pinned", n.pinned)
                        })
                    })
                }
            }

            "put" -> {
                val n = body["note"]?.jsonObject?.let { parse(it) } ?: return
                val existing = notes[n.id]
                // Last write wins, the same rule the laptop uses, so the two converge without a leader.
                if (existing == null || n.updatedAt >= existing.updatedAt) {
                    notes[n.id] = n
                    persist(ctx)
                    show(ctx, n)
                    // A `put` can be a note this phone has never seen, so the count on the one
                    // notification changes here too — not only on a full redraw.
                    OrbitShade.refresh(ctx)
                    Log.i(TAG, "note ${n.id} updated")
                }
            }

            "delete" -> {
                val id = body.str("id") ?: return
                notes.remove(id)
                persist(ctx)
                cancel(ctx, id)
                Log.i(TAG, "note $id deleted")
            }

            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    private fun parse(o: JsonObject): Note? {
        val id = o.str("id") ?: return null
        return Note(
            id = id,
            text = o.str("text") ?: "",
            updatedAt = o.long("updated_at") ?: 0L,
            pinned = o.bool("pinned") ?: false,
        )
    }

    // -----------------------------------------------------------------------
    // To the laptop
    // -----------------------------------------------------------------------

    /** A reply arrived: either an edit of an existing note, or a new one. */
    suspend fun onReply(ctx: Context, noteId: String?, text: String) {
        load(ctx)
        val trimmed = text.trim()
        if (trimmed.isEmpty()) return
        // Applied locally first, then sent.
        //
        // The send goes into a flow whose collector discards it when the link is down, so a note typed
        // with the laptop asleep used to vanish: it was never added to the map, `redraw` did not draw it,
        // and the shade simply showed the empty prompt again. An edit was worse — it re-rendered the *old*
        // text, which reads as the reply having failed even when it worked.
        val now = System.currentTimeMillis()
        val id = if (noteId.isNullOrEmpty()) "p" + now.toString(16) else noteId
        val existing = notes[id]
        notes[id] = Note(
            id = id,
            text = trimmed,
            updatedAt = now,
            pinned = existing?.pinned ?: false,
        )
        persist(ctx)
        if (!OrbitBus.linkUp.value) {
            // Said out loud, because the note is only on the phone until the link returns.
            toast(ctx, "Saved on the phone; it will sync when the laptop is back")
        }
        if (noteId.isNullOrEmpty()) {
            Log.i(TAG, "creating a note from the shade (${trimmed.length} chars)")
            OrbitBus.send(PLUGIN, buildJsonObject {
                put("op", "put")
                put("note", buildJsonObject {
                    // The phone mints the id, because the note has to exist before the laptop answers —
                    // otherwise a note typed while disconnected would have nowhere to live.
                    put("id", id)
                    put("text", trimmed)
                    put("at", now)
                    put("updated_at", now)
                    put("source", "phone")
                    put("pinned", false)
                })
            })
        } else {
            Log.i(TAG, "editing note $noteId from the shade")
            OrbitBus.send(PLUGIN, buildJsonObject {
                put("op", "put")
                put("note", buildJsonObject {
                    put("id", noteId)
                    put("text", trimmed)
                    // The note's own timestamps, not fresh ones. Sending `at = now` after a process kill
                    // destroyed the creation time, and `pinned = false` silently unpinned it.
                    put("at", existing?.updatedAt ?: now)
                    put("updated_at", now)
                    put("source", "phone")
                    put("pinned", existing?.pinned ?: false)
                })
            })
        }
        // Redrawn immediately rather than waiting for the laptop to echo: a reply that appears to do
        // nothing for a second reads as a failure.
        redraw(ctx)
    }

    suspend fun onDeleteRequest(ctx: Context, noteId: String) {
        load(ctx)
        Log.i(TAG, "deleting note $noteId from the shade")
        notes.remove(noteId)
        persist(ctx)
        cancel(ctx, noteId)
        OrbitBus.send(PLUGIN, buildJsonObject {
            put("op", "delete")
            put("id", noteId)
            put("deleted_at", System.currentTimeMillis())
        })
    }

    // -----------------------------------------------------------------------
    // Drawing
    // -----------------------------------------------------------------------

    private fun channel(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        runCatching {
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL, "Notes", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "Your sticky notes, shared with the laptop."
                    setShowBadge(false)
                }
            )
        }
    }

    private fun redraw(ctx: Context) {
        channel(ctx)
        for (n in notes.values) show(ctx, n)
        // The blank "New note" prompt used to be posted here as a fourth ongoing notification. Its
        // reply field now lives on Orbit's one notification as the "Add note" action (backlog #29), so
        // what is left to do is tell that notification the count changed. Nothing about a note's own
        // notification changed — one note is still one notification, which is the whole design.
        OrbitShade.refresh(ctx)
    }

    private fun notifId(noteId: String): Int = ID_BASE + (noteId.hashCode() and 0xFFFF)

    /**
     * How many notes there are, for the one notification's summary line.
     *
     * Reads from disk on the first call, because the caller can easily be the first thing to run after
     * a process kill — the notes map is empty until [load] has run and an uninitialised zero would
     * report "no notes" over a shade full of them.
     */
    fun count(ctx: Context): Int {
        load(ctx)
        return notes.size
    }

    private fun show(ctx: Context, n: Note) {
        channel(ctx)
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return

        val reply = RemoteInput.Builder(KEY_REPLY).setLabel("Edit this note").build()
        val replyIntent = PendingIntent.getForegroundService(
            ctx,
            notifId(n.id),
            Intent(ctx, OrbitService::class.java)
                .setAction(OrbitService.ACTION_NOTE_REPLY)
                .putExtra(OrbitService.EXTRA_NOTE_ID, n.id),
            // Mutable, because RemoteInput has to write the typed text into it. An immutable intent here
            // silently delivers an empty reply.
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE,
        )
        val deleteIntent = PendingIntent.getForegroundService(
            ctx,
            notifId(n.id) + 1,
            Intent(ctx, OrbitService::class.java)
                .setAction(OrbitService.ACTION_NOTE_DELETE)
                .putExtra(OrbitService.EXTRA_NOTE_ID, n.id),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val first = collapsedPreview(n.text)
        val builder = Notification.Builder(ctx, CHANNEL)
            .setContentTitle(if (n.pinned) "📌 Note" else "Note")
            .setContentText(first)
            .setStyle(Notification.BigTextStyle().bigText(n.text))
            .setSmallIcon(android.R.drawable.ic_menu_edit)
            .setOnlyAlertOnce(true)
            // Ongoing so it stays put, which is the point of a sticky note. A swipe hides it until the
            // next sync; only the Delete action removes it for good.
            .setOngoing(true)
            .addAction(
                Notification.Action.Builder(
                    android.graphics.drawable.Icon.createWithResource(
                        ctx, android.R.drawable.ic_menu_edit
                    ),
                    "Edit",
                    replyIntent,
                ).addRemoteInput(reply).build()
            )
            .addAction(
                Notification.Action.Builder(
                    android.graphics.drawable.Icon.createWithResource(
                        ctx, android.R.drawable.ic_menu_delete
                    ),
                    "Delete",
                    deleteIntent,
                ).build()
            )
        runCatching { nm.notify(notifId(n.id), builder.build()) }
            .onFailure { Log.w(TAG, "could not show note ${n.id}: ${it.message}") }
    }

    private fun cancel(ctx: Context, noteId: String) {
        // Refreshed here as well as in `redraw`, because a delete cancels without redrawing and the
        // count on the one notification would otherwise stay one too high until the next sync.
        OrbitShade.refresh(ctx)
        runCatching {
            ctx.getSystemService(NotificationManager::class.java)?.cancel(notifId(noteId))
        }.onFailure {
            // Was a bare runCatching with no failure branch, so a cancel that did not work was completely
            // invisible — which is how a stale note notification went unexplained.
            Log.w(TAG, "could not cancel the notification for $noteId: ${it.message}")
        }
    }

    private fun toast(ctx: Context, text: String) {
        runCatching {
            android.os.Handler(android.os.Looper.getMainLooper()).post {
                android.widget.Toast.makeText(ctx, text, android.widget.Toast.LENGTH_SHORT).show()
            }
        }
    }
}
