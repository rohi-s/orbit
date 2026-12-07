package dev.orbit.companion

import android.Manifest
import android.content.ContentResolver
import android.content.Context
import android.content.pm.PackageManager
import android.database.Cursor
import android.net.Uri
import android.provider.ContactsContract
import android.provider.Telephony
import android.telephony.SmsManager
import android.util.Log
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.add
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * SMS: conversation list, one thread's messages, and sending.
 *
 * ## Nothing is read until it is asked for
 *
 * The laptop asks; this answers. There is no background sync and no observer pushing history across the
 * link, because a phone holds years of messages and almost none of them are wanted. Only two things
 * travel unprompted: a newly arrived message, which the user is waiting for, and nothing else.
 *
 * ## Permissions are reported, never assumed
 *
 * `READ_SMS` and `SEND_SMS` are runtime permissions and are routinely absent — this app can be
 * installed and useful without them. Every entry point therefore checks, and a missing grant produces an
 * `error` op naming the permission rather than an empty list. An empty list would be indistinguishable
 * from "you have no messages", which sends the user looking in the wrong place.
 *
 * ## Contact names
 *
 * Resolved through `PhoneLookup` when `READ_CONTACTS` is granted, and simply omitted when it is not. A
 * number is a usable label; a missing name is not worth failing over, and it is not worth demanding a
 * second permission to get.
 */
object OrbitSms {

    const val PLUGIN = "sms"
    private const val TAG = "OrbitSms"

    /** Hard ceiling on a single reply, regardless of what the laptop asks for. */
    private const val MAX_LIMIT = 200

    // -----------------------------------------------------------------------
    // Permissions
    // -----------------------------------------------------------------------

    private fun has(ctx: Context, perm: String): Boolean =
        ctx.checkSelfPermission(perm) == PackageManager.PERMISSION_GRANTED

    fun canRead(ctx: Context): Boolean = has(ctx, Manifest.permission.READ_SMS)
    fun canSend(ctx: Context): Boolean = has(ctx, Manifest.permission.SEND_SMS)

    /** Permissions this feature wants, for the pairing screen to request in one go. */
    val PERMISSIONS = arrayOf(
        Manifest.permission.READ_SMS,
        Manifest.permission.SEND_SMS,
        Manifest.permission.RECEIVE_SMS,
        Manifest.permission.READ_CONTACTS,
    )

    // -----------------------------------------------------------------------
    // Inbound requests from the laptop
    // -----------------------------------------------------------------------

    suspend fun onPacket(ctx: Context, body: JsonObject) {
        when (val op = body.str("op")) {
            "list_conversations" -> {
                if (!requireRead(ctx)) return
                val limit = (body.int("limit") ?: 50).coerceIn(1, MAX_LIMIT)
                val list = runCatching { conversations(ctx, limit) }
                    .onFailure { Log.w(TAG, "listing conversations failed: ${it.message}") }
                    .getOrNull() ?: return reportError("could not read conversations")
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "conversations")
                    put("conversations", list)
                })
                // Counted, not printed. Snippets are message content.
                Log.i(TAG, "sent ${list.size} conversations")
            }

            "list_messages" -> {
                if (!requireRead(ctx)) return
                val thread = body.long("thread_id") ?: return reportError("no thread_id")
                val limit = (body.int("limit") ?: 50).coerceIn(1, MAX_LIMIT)
                val before = body.long("before")
                val msgs = runCatching { messages(ctx, thread, limit, before) }
                    .onFailure { Log.w(TAG, "listing messages failed: ${it.message}") }
                    .getOrNull() ?: return reportError("could not read thread $thread")
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "messages")
                    put("thread_id", thread)
                    put("messages", msgs)
                })
                Log.i(TAG, "sent ${msgs.size} messages for thread $thread")
            }

            "send" -> {
                val to = body.str("to") ?: return reportError("no recipient")
                val text = body.str("body") ?: return reportError("nothing to send")
                if (!canSend(ctx)) {
                    return reportError(
                        "SEND_SMS is not granted, so Orbit cannot send messages"
                    )
                }
                val result = runCatching { sendSms(ctx, to, text) }
                if (result.isSuccess) {
                    Log.i(TAG, "sent an SMS of ${text.length} chars")
                    // Best effort, and expected to fail on modern Android: only the *default SMS app*
                    // may write to the SMS provider. Attempted anyway because when it does work the
                    // message appears in the phone's own Messages app and in the thread list, and when
                    // it does not, a message sent from the laptop simply has no history — which is
                    // confusing in a way worth one cheap attempt to avoid.
                    recordSent(ctx, to, text)
                    OrbitBus.send(PLUGIN, buildJsonObject {
                        put("op", "sent"); put("ok", true); put("to", to)
                    })
                } else {
                    val why = result.exceptionOrNull()?.message ?: "unknown failure"
                    Log.w(TAG, "sending failed: $why")
                    OrbitBus.send(PLUGIN, buildJsonObject {
                        put("op", "sent"); put("ok", false); put("to", to); put("error", why)
                    })
                }
            }

            // Look a name up in contacts, for sending to someone with no SMS thread yet.
            //
            // Needed because resolving names against the conversation list only works for people you
            // have already texted — the first message to a contact is exactly the case that failed.
            "find_contact" -> {
                val query = body.str("query")?.trim().orEmpty()
                if (query.isEmpty()) return reportError("no query")
                if (!has(ctx, Manifest.permission.READ_CONTACTS)) {
                    return reportError("READ_CONTACTS is not granted, so Orbit cannot look up names")
                }
                val matches = runCatching { findContacts(ctx, query) }
                    .onFailure { Log.w(TAG, "contact lookup failed: ${it.message}") }
                    .getOrNull() ?: return reportError("could not search contacts")
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "contacts")
                    put("query", query)
                    put("matches", matches)
                })
                Log.i(TAG, "contact lookup for a ${query.length}-char query: ${matches.size} match(es)")
            }

            "mark_read" -> {
                val thread = body.long("thread_id") ?: return
                // Best effort and deliberately quiet. Writing to the SMS provider needs to be the
                // default SMS app on modern Android, which Orbit is not and should not become — so this
                // usually cannot succeed, and failing loudly over a read receipt would be noise.
                runCatching { markThreadRead(ctx, thread) }
                    .onFailure { Log.d(TAG, "could not mark thread $thread read: ${it.message}") }
            }

            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    private suspend fun requireRead(ctx: Context): Boolean {
        if (canRead(ctx)) return true
        reportError("READ_SMS is not granted, so Orbit cannot read messages")
        return false
    }

    private suspend fun reportError(reason: String) {
        Log.w(TAG, reason)
        OrbitBus.send(PLUGIN, buildJsonObject {
            put("op", "error")
            put("reason", reason)
        })
    }

    // -----------------------------------------------------------------------
    // Reading
    // -----------------------------------------------------------------------

    /**
     * The most recent conversations, newest first.
     *
     * Built from the message table grouped by thread rather than from
     * `Telephony.Sms.Conversations`, because that view exposes only a snippet and a message count — no
     * address and no timestamp — so a list built from it cannot be sorted or labelled without a second
     * query per row anyway.
     */
    private fun conversations(ctx: Context, limit: Int): kotlinx.serialization.json.JsonArray {
        val seen = LinkedHashMap<Long, MutableMap<String, Any>>()
        val cols = arrayOf(
            Telephony.Sms.THREAD_ID,
            Telephony.Sms.ADDRESS,
            Telephony.Sms.BODY,
            Telephony.Sms.DATE,
            Telephony.Sms.READ,
        )
        ctx.contentResolver.query(
            Telephony.Sms.CONTENT_URI, cols, null, null,
            "${Telephony.Sms.DATE} DESC",
        )?.use { c ->
            while (c.moveToNext() && seen.size <= limit * 4) {
                val thread = c.getLong(0)
                val entry = seen.getOrPut(thread) {
                    mutableMapOf(
                        "thread_id" to thread,
                        // The first row for a thread is its newest message, because of the sort order.
                        "address" to (c.getString(1) ?: ""),
                        "snippet" to (c.getString(2) ?: "").lineSequence().firstOrNull().orEmpty(),
                        "at" to c.getLong(3),
                        "unread" to 0,
                        "count" to 0,
                    )
                }
                entry["count"] = (entry["count"] as Int) + 1
                if (c.getInt(4) == 0) entry["unread"] = (entry["unread"] as Int) + 1
                if (seen.size > limit && (entry["count"] as Int) > 1) {
                    // Enough threads collected; stop counting the tail of history. The counts on the
                    // threads that made the cut are then approximate, and `count` is only ever shown as
                    // a rough size, never used for anything that has to be exact.
                    break
                }
            }
        }

        val names = HashMap<String, String?>()
        return buildJsonArray {
            seen.values.take(limit).forEach { e ->
                val address = e["address"] as String
                val name = names.getOrPut(address) { contactName(ctx, address) }
                add(buildJsonObject {
                    put("thread_id", e["thread_id"] as Long)
                    put("address", address)
                    if (!name.isNullOrBlank()) put("name", name)
                    put("snippet", e["snippet"] as String)
                    put("at", e["at"] as Long)
                    put("unread", e["unread"] as Int)
                    put("count", e["count"] as Int)
                })
            }
        }
    }

    /** One thread's messages, oldest first, optionally the page before a timestamp. */
    private fun messages(
        ctx: Context,
        threadId: Long,
        limit: Int,
        before: Long?,
    ): kotlinx.serialization.json.JsonArray {
        val cols = arrayOf(
            Telephony.Sms._ID,
            Telephony.Sms.ADDRESS,
            Telephony.Sms.BODY,
            Telephony.Sms.DATE,
            Telephony.Sms.TYPE,
            Telephony.Sms.READ,
        )
        // Parameterised, not interpolated. The thread id arrives over the network, and while it is
        // parsed as a number here, building SQL by concatenation is a habit that eventually meets a
        // value that is not.
        val where = StringBuilder("${Telephony.Sms.THREAD_ID} = ?")
        val args = mutableListOf(threadId.toString())
        if (before != null && before > 0) {
            where.append(" AND ${Telephony.Sms.DATE} < ?")
            args.add(before.toString())
        }
        val rows = ArrayList<Map<String, Any>>()
        ctx.contentResolver.query(
            Telephony.Sms.CONTENT_URI, cols, where.toString(), args.toTypedArray(),
            // Newest first with a LIMIT gives the most recent page; reversed below so the laptop
            // receives them in reading order.
            "${Telephony.Sms.DATE} DESC LIMIT $limit",
        )?.use { c ->
            while (c.moveToNext()) {
                rows.add(
                    mapOf(
                        "id" to c.getLong(0),
                        "address" to (c.getString(1) ?: ""),
                        "body" to (c.getString(2) ?: ""),
                        "at" to c.getLong(3),
                        // MESSAGE_TYPE_SENT/OUTBOX/QUEUED all mean "we sent it". Deciding from the
                        // address instead would be wrong for shortcodes and for texts to yourself.
                        "from_me" to (
                            c.getInt(4) == Telephony.Sms.MESSAGE_TYPE_SENT ||
                                c.getInt(4) == Telephony.Sms.MESSAGE_TYPE_OUTBOX ||
                                c.getInt(4) == Telephony.Sms.MESSAGE_TYPE_QUEUED
                            ),
                        "read" to (c.getInt(5) != 0),
                    )
                )
            }
        }
        return buildJsonArray {
            rows.asReversed().forEach { r ->
                add(buildJsonObject {
                    put("id", r["id"] as Long)
                    put("thread_id", threadId)
                    put("address", r["address"] as String)
                    put("body", r["body"] as String)
                    put("at", r["at"] as Long)
                    put("from_me", r["from_me"] as Boolean)
                    put("read", r["read"] as Boolean)
                })
            }
        }
    }

    /**
     * Contacts whose name contains `query`, de-duplicated by number.
     *
     * De-duplicated because one person commonly has the same number stored on several raw contacts
     * (imported from a SIM, a Google account and WhatsApp), which would otherwise look like an ambiguous
     * match to the same person and get refused.
     */
    private fun findContacts(ctx: Context, query: String): kotlinx.serialization.json.JsonArray {
        val byNumber = LinkedHashMap<String, String>()
        ctx.contentResolver.query(
            ContactsContract.CommonDataKinds.Phone.CONTENT_URI,
            arrayOf(
                ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME,
                ContactsContract.CommonDataKinds.Phone.NUMBER,
            ),
            "${ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME} LIKE ?",
            arrayOf("%$query%"),
            "${ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME} ASC",
        )?.use { c ->
            while (c.moveToNext()) {
                val name = c.getString(0) ?: continue
                val number = (c.getString(1) ?: continue).filter { it.isDigit() || it == '+' }
                if (number.isBlank()) continue
                byNumber.putIfAbsent(number, name)
            }
        }
        return buildJsonArray {
            byNumber.entries.take(20).forEach { (number, name) ->
                add(buildJsonObject {
                    put("name", name)
                    put("number", number)
                })
            }
        }
    }

    /** Contact name for a number, or null. Silent when `READ_CONTACTS` is not granted. */
    private fun contactName(ctx: Context, address: String): String? {
        if (address.isBlank() || !has(ctx, Manifest.permission.READ_CONTACTS)) return null
        val uri: Uri = Uri.withAppendedPath(
            ContactsContract.PhoneLookup.CONTENT_FILTER_URI, Uri.encode(address)
        )
        return runCatching {
            ctx.contentResolver.query(
                uri, arrayOf(ContactsContract.PhoneLookup.DISPLAY_NAME), null, null, null
            )?.use { c: Cursor -> if (c.moveToFirst()) c.getString(0) else null }
        }.getOrNull()
    }

    private fun markThreadRead(ctx: Context, threadId: Long) {
        val values = android.content.ContentValues().apply { put(Telephony.Sms.READ, 1) }
        ctx.contentResolver.update(
            Telephony.Sms.CONTENT_URI, values,
            "${Telephony.Sms.THREAD_ID} = ? AND ${Telephony.Sms.READ} = 0",
            arrayOf(threadId.toString()),
        )
    }

    // -----------------------------------------------------------------------
    // Sending
    // -----------------------------------------------------------------------

    private fun sendSms(ctx: Context, to: String, text: String) {
        val manager = if (android.os.Build.VERSION.SDK_INT >= 31) {
            ctx.getSystemService(SmsManager::class.java)
        } else {
            @Suppress("DEPRECATION")
            SmsManager.getDefault()
        } ?: throw IllegalStateException("no SmsManager on this device")

        // Split, because a message over one SMS worth of characters silently fails to send as a single
        // part on many devices — and "silently" is the operative word.
        val parts = manager.divideMessage(text)
        if (parts.size > 1) {
            manager.sendMultipartTextMessage(to, null, parts, null, null)
        } else {
            manager.sendTextMessage(to, null, text, null, null)
        }
    }

    /**
     * Try to file a sent message in the phone's own SMS database.
     *
     * Fails silently on anything since KitKat unless Orbit is the default SMS app, which it should not
     * become — that would make it responsible for delivery, MMS and the whole messaging surface. Logged
     * at debug on failure so it does not look like the send failed, because it did not.
     */
    private fun recordSent(ctx: Context, to: String, text: String) {
        runCatching {
            val values = android.content.ContentValues().apply {
                put(Telephony.Sms.ADDRESS, to)
                put(Telephony.Sms.BODY, text)
                put(Telephony.Sms.DATE, System.currentTimeMillis())
                put(Telephony.Sms.READ, 1)
                put(Telephony.Sms.TYPE, Telephony.Sms.MESSAGE_TYPE_SENT)
            }
            val uri = ctx.contentResolver.insert(Telephony.Sms.Sent.CONTENT_URI, values)
            if (uri != null) {
                Log.i(TAG, "filed the sent message in the SMS database")
            } else {
                Log.d(TAG, "the SMS provider declined the sent message (not the default SMS app)")
            }
        }.onFailure {
            Log.d(TAG, "could not file the sent message: ${it.message}")
        }
    }

    // -----------------------------------------------------------------------
    // Inbound messages
    // -----------------------------------------------------------------------

    private const val PREFS = "orbit-sms"
    private const val KEY_UNSENT = "unsent"

    /**
     * Keep a received message that could not be forwarded.
     *
     * There is no resync path for inbound messages — the laptop can ask for conversations, but only when
     * it thinks to — so a message that arrives with the link down is otherwise lost entirely. Stored as a
     * small JSON list and flushed on the next connect.
     */
    fun rememberUnsent(ctx: Context, threadId: Long, id: Long, address: String, body: String) {
        val prefs = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        runCatching {
            val existing = prefs.getString(KEY_UNSENT, null)
                ?.let { orbitJson.parseToJsonElement(it).jsonArray.toList() }
                .orEmpty()
            // Bounded: a phone left offline for a week should not accumulate without limit.
            val kept = existing.takeLast(50)
            val next = buildJsonArray {
                kept.forEach { add(it) }
                add(buildJsonObject {
                    put("thread_id", threadId); put("id", id)
                    put("address", address); put("body", body); put("at", id)
                })
            }
            prefs.edit().putString(KEY_UNSENT, next.toString()).commit()
        }.onFailure { Log.w(TAG, "could not store the unsent message: ${it.message}") }
    }

    /** Send anything that arrived while the link was down. Called on connect. */
    suspend fun flushUnsent(ctx: Context) {
        val prefs = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val raw = prefs.getString(KEY_UNSENT, null) ?: return
        val items = runCatching { orbitJson.parseToJsonElement(raw).jsonArray }.getOrNull() ?: return
        if (items.isEmpty()) return
        // Cleared first: a failure here would otherwise re-send the same backlog on every connect for
        // ever, and the laptop de-duplicates by id anyway.
        prefs.edit().remove(KEY_UNSENT).commit()
        Log.i(TAG, "forwarding ${items.size} message(s) that arrived while offline")
        for (e in items) {
            val o = e.jsonObject
            runCatching {
                pushReceived(
                    o.long("thread_id") ?: 0L,
                    o.long("id") ?: 0L,
                    o.str("address").orEmpty(),
                    o.str("body").orEmpty(),
                    o.long("at") ?: 0L,
                )
            }.onFailure { Log.w(TAG, "could not forward a stored message: ${it.message}") }
        }
    }

    /**
     * Push a newly arrived message to the laptop.
     *
     * Called from [OrbitSmsReceiver]. Deliberately the only thing sent unprompted: a message arriving is
     * the one SMS event the user is actively waiting for.
     */
    suspend fun pushReceived(
        threadId: Long,
        id: Long,
        address: String,
        body: String,
        at: Long,
    ) {
        OrbitBus.send(PLUGIN, buildJsonObject {
            put("op", "received")
            put("message", buildJsonObject {
                put("id", id)
                put("thread_id", threadId)
                put("address", address)
                put("body", body)
                put("at", at)
                put("from_me", false)
                put("read", false)
            })
        })
    }
}
