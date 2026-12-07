package dev.orbit.companion

import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.system.Os
import android.system.OsConstants
import android.util.Base64
import android.util.Log
import androidx.annotation.RequiresApi
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import java.io.FileOutputStream
import java.security.MessageDigest
import java.util.concurrent.ConcurrentHashMap

/**
 * `filetransfer` - T5, PROJECT_PLAN section 6. Both directions.
 *
 * ## The shape of the problem
 *
 * Section 3.4 says the foreground service will be killed and that this is the normal case,
 * not an error path. A file transfer is the longest-running thing Orbit does, so it is the
 * feature most certain to be interrupted. The design consequence is that **nothing is
 * held only in memory that a restart would need**: bytes go to a `.part` file on disk as
 * they arrive, the sender's queue is in `SharedPreferences`, and PROTOCOL.md's
 * `accept.offset` is what lets a restarted transfer pick up rather than start over.
 *
 * That is also why the receiver writes to `<name>.part` and renames only after the sha256
 * verifies: an interrupted transfer must never be mistakable for a finished file. A photo
 * that is 60% of a JPEG still opens, still shows a thumbnail, and is indistinguishable
 * from a real one until you look at it.
 *
 * ## Why MediaStore rather than a file path
 *
 * `MediaStore.Downloads` writes into `Download/Orbit/` with **no storage permission at
 * all** on API 29+. The alternatives both cost a user tap that this feature does not need:
 * `WRITE_EXTERNAL_STORAGE` is a runtime prompt and is a no-op on modern Android anyway,
 * and `MANAGE_EXTERNAL_STORAGE` is a special-access grant that Play treats as a red flag.
 * On API 28 and below there is no `MediaStore.Downloads`, so receiving is declined with a
 * stated reason rather than by quietly asking for a permission.
 *
 * ## Hashing
 *
 * PROTOCOL.md: `sha256` is optional in `offer` and required in `done`, precisely because
 * "hashing a large file before sending costs a full read on a phone; hashing while
 * streaming costs nothing". So the sender feeds `MessageDigest` from the same read that
 * produces the chunks and states the result at the end - the file is never read twice.
 */
class OrbitFileTransfer(
    private val ctx: Context,
    private val scope: CoroutineScope,
) {

    companion object {
        private const val TAG = "OrbitFiles"
        const val PLUGIN = "filetransfer"

        /**
         * PROTOCOL.md fixes this at 64 KiB, giving ~87 KiB lines after base64. Raising it
         * would not raise throughput much and would raise the peak allocation on both
         * ends, which matters more on the phone than the extra syscalls do.
         */
        private const val CHUNK = 64 * 1024

        /** `progress` is advisory and rate-limited to ~2/second. */
        private const val PROGRESS_INTERVAL_MS = 500L

        /**
         * How long an offer waits for an answer before giving up.
         *
         * Not optional: without it, a daemon that does not implement `filetransfer` yet
         * would leave a suspended coroutine and a prefs entry per shared file, forever.
         */
        private const val ACCEPT_TIMEOUT_MS = 120_000L

        /**
         * How long an inbound transfer may go silent before it is abandoned.
         *
         * PROTOCOL.md fixes this at ~90s in both directions. Without it a sender that
         * vanished mid-transfer leaves an open descriptor and a MediaStore row pending
         * forever, and on this phone "the peer vanished" is the common case rather than
         * the exception - it is what a laptop lid closing looks like from here.
         */
        private const val STALL_TIMEOUT_MS = 90_000L
        private const val STALL_SWEEP_MS = 15_000L

        private const val PREFS = "orbit-files"
        /** `part.<partName>` -> `<declaredSize>|<uri>`, so a resume can find its bytes. */
        private const val K_PART = "part."
        /** `out.<id>` -> `<uri>`, the queue of things we still owe the laptop. */
        private const val K_OUT = "out."
        private const val K_PURPOSE = "purpose."
        /** How many link-ups a queued send has been offered across, so it cannot retry forever. */
        private const val K_TRIES = "tries."
        /** Which document a queued page belongs to, so a restart does not orphan it. */
        private const val K_DOC = "doc."

        /**
         * How many times a queued file may be offered before it is abandoned.
         *
         * Each attempt costs one link-up, not one timer, so this is generous in wall-clock terms
         * while still bounded — a file the laptop will never accept must not be retried for ever.
         */
        private const val MAX_OFFER_TRIES = 8

        private const val ORBIT_DIR = "Orbit"

        /** Receiving needs `MediaStore.Downloads`, which arrived in API 29. */
        val receiveSupported: Boolean get() = Build.VERSION.SDK_INT >= 29
    }

    private val prefs by lazy { ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE) }
    private val resolver get() = ctx.contentResolver

    private class Incoming(
        val id: String,
        val finalName: String,
        val mime: String?,
        val declaredSize: Long?,
        val uri: Uri,
        val pfd: ParcelFileDescriptor,
        val sink: FileOutputStream,
        val digest: MessageDigest,
        var written: Long,
        /**
         * What the sender said this file is *for*. `"clipboard"` means put it on the clipboard
         * rather than just filing it in Downloads; anything else is an ordinary file.
         */
        val purpose: String = "",
        var lastProgressMs: Long = 0L,
        /** Wall clock of the last byte or control message. Drives the stall sweep. */
        var lastActivityMs: Long = System.currentTimeMillis(),
    )

    private class Outgoing(val id: String, val uri: Uri) {
        /** Completed by the peer's `accept` with its offset. */
        val accepted = CompletableDeferred<Long>()
        var job: Job? = null
    }

    private val incoming = ConcurrentHashMap<String, Incoming>()
    private val outgoing = ConcurrentHashMap<String, Outgoing>()

    /** Start the stall sweep. One coroutine for all transfers, not one per transfer. */
    init {
        scope.launch {
            while (true) {
                kotlinx.coroutines.delay(STALL_SWEEP_MS)
                runCatching { sweepStalled() }
                    .onFailure { Log.d(TAG, "stall sweep failed: ${it.message}") }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Inbound dispatch
    // -----------------------------------------------------------------------

    /**
     * Handle one inbound `filetransfer` body.
     *
     * Called **synchronously, on [OrbitLink]'s reader thread**, and that is the design
     * rather than an oversight. Chunks must be applied in the order they arrived; handing
     * each one to a coroutine on a dispatcher reintroduces the possibility of reordering,
     * and a reordered write produces a file that fails its hash for a reason that is
     * almost impossible to reproduce. Doing the work on the reader thread also gives free
     * flow control: while we are writing, we are not reading, so the TCP window closes and
     * the sender slows down.
     *
     * The work per chunk is a base64 decode, a 64 KiB write and a hash update - tens of
     * microseconds. The only long operation, seeding a resumed digest, happens once per
     * transfer in `offer`.
     */
    fun handleInbound(body: JsonObject) {
        val op = body.str("op") ?: return
        val id = body.str("id")
        try {
            when (op) {
                // Receiving.
                "offer" -> id?.let { onOffer(it, body) }
                "chunk" -> id?.let { onChunk(it, body) }
                "done" -> id?.let { onDone(it, body) }
                // Sending.
                "accept" -> id?.let { onAccept(it, body) }
                "reject" -> id?.let { onReject(it, body) }
                // `progress` is the receiver telling the sender how it is going. It is
                // advisory by protocol and the sender must not wait for it, so there is
                // nothing to do here beyond making it visible in a bug report.
                "progress" -> Log.d(TAG, "peer progress on $id: ${body.long("received")}")
                // Either direction.
                "cancel", "error" -> id?.let { onAbort(it, op, body.str("reason")) }
                else -> Log.d(TAG, "ignoring unrecognised op '$op'")
            }
        } catch (e: Exception) {
            Log.w(TAG, "op '$op' on $id failed: ${e.message}")
            id?.let { fail(it, "phone-side failure handling $op: ${e.message}") }
        }
    }

    // -----------------------------------------------------------------------
    // Receiving
    // -----------------------------------------------------------------------

    private fun onOffer(id: String, body: JsonObject) {
        // An offer for a transfer already in flight is a re-offer after the *laptop*
        // restarted. Answer with what we have rather than opening a second sink onto the
        // same file, which would interleave two writers at two offsets.
        incoming[id]?.let { existing ->
            Log.i(TAG, "re-offer of $id, already have ${existing.written} bytes")
            existing.lastActivityMs = System.currentTimeMillis()
            send(accept(id, existing.written, existing.finalName))
            return
        }

        if (!receiveSupported) {
            // Declined with the real reason, per section 3.2. The alternative would be to
            // request a storage permission this feature does not otherwise need.
            send(reject(id, "phone is on API ${Build.VERSION.SDK_INT}; " +
                "receiving needs MediaStore.Downloads (API 29+)"))
            return
        }

        val rawName = body.str("name") ?: run {
            send(reject(id, "offer has no name"))
            return
        }
        val name = safeName(rawName)
        val mime = body.str("mime")
        val declaredSize = body.long("size")
        val partName = "$name.part"

        val (uri, offset, digest) = openPart(partName, declaredSize) ?: run {
            send(reject(id, "no writable space in Download/$ORBIT_DIR"))
            return
        }

        val pfd = try {
            resolver.openFileDescriptor(uri, "rw")
        } catch (e: Exception) {
            null
        } ?: run {
            send(reject(id, "could not open Download/$ORBIT_DIR/$partName for writing"))
            return
        }

        try {
            // Position the descriptor at the resume point before wrapping it. A
            // FileOutputStream over a FileDescriptor writes wherever the descriptor
            // currently points, so without the lseek a resumed transfer would overwrite
            // the bytes it already has and then fail its hash.
            Os.lseek(pfd.fileDescriptor, offset, OsConstants.SEEK_SET)
        } catch (e: Exception) {
            runCatching { pfd.close() }
            send(reject(id, "cannot seek to offset $offset: ${e.message}"))
            return
        }

        incoming[id] = Incoming(
            id = id,
            finalName = name,
            mime = mime,
            declaredSize = declaredSize,
            uri = uri,
            pfd = pfd,
            sink = FileOutputStream(pfd.fileDescriptor),
            digest = digest,
            written = offset,
            purpose = body.str("purpose") ?: "",
        )
        // Recorded so a *phone* restart can find these bytes again. The declared size is
        // stored alongside so a later offer of a different file that happens to share a
        // name is not mistaken for a resume of this one.
        prefs.edit().putString(K_PART + partName, "${declaredSize ?: -1L}|$uri").apply()

        send(accept(id, offset, name))
        if (name != rawName) {
            // Logged, not just corrected. A peer asking for a path outside the destination
            // directory is either buggy or hostile, and either way it should be visible in
            // a bug report rather than quietly fixed up.
            Log.w(TAG, "offer name was rewritten: ${rawName.take(120)} -> $name")
        }
        Log.i(TAG, "accepting $name into Download/$ORBIT_DIR at offset $offset")
    }

    /**
     * Find or create the `.part` sink, and return it with the offset to resume from and a
     * digest already fed the bytes that are on disk.
     *
     * Seeding the digest costs one read of the partial file. That is unavoidable: `done`
     * carries a sha256 of the *whole* file, so the bytes a previous process life wrote
     * have to go through the hash even though they are already safely on disk. It happens
     * once per resumed transfer, not once per chunk.
     */
    @RequiresApi(29)
    private fun openPart(
        partName: String,
        declaredSize: Long?,
    ): Triple<Uri, Long, MessageDigest>? {
        val stored = prefs.getString(K_PART + partName, null)
        if (stored != null) {
            val bar = stored.lastIndexOf('|')
            val storedSize = stored.substring(0, bar.coerceAtLeast(0)).toLongOrNull() ?: -1L
            val uri = runCatching { Uri.parse(stored.substring(bar + 1)) }.getOrNull()
            val sizeMatches = declaredSize == null || storedSize < 0 || storedSize == declaredSize
            val onDisk = uri?.let { fileLength(it) }
            if (uri != null && onDisk != null && sizeMatches) {
                val seeded = seedDigest(uri, onDisk)
                if (seeded != null) return Triple(uri, onDisk, seeded)
                Log.w(TAG, "could not re-hash the partial $partName; starting over")
            }
            // Stale: a different file with the same name, a row the system reclaimed, or
            // an unreadable partial. Drop it rather than resuming onto the wrong bytes.
            uri?.let { runCatching { resolver.delete(it, null, null) } }
            prefs.edit().remove(K_PART + partName).apply()
        }

        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, partName)
            // Deliberately octet-stream while pending, not the real mime type.
            // MediaProvider rewrites DISPLAY_NAME to match the declared type's canonical
            // extension, so declaring image/jpeg here turns "photo.jpg.part" back into
            // "photo.jpg" and destroys the whole point of the .part suffix.
            put(MediaStore.MediaColumns.MIME_TYPE, "application/octet-stream")
            put(
                MediaStore.MediaColumns.RELATIVE_PATH,
                Environment.DIRECTORY_DOWNLOADS + "/" + ORBIT_DIR,
            )
            // Hides the partial from other apps' media scans, and is what we clear to
            // publish the finished file.
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = try {
            resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
        } catch (e: Exception) {
            Log.w(TAG, "MediaStore insert failed: ${e.message}")
            null
        } ?: return null
        return Triple(uri, 0L, MessageDigest.getInstance("SHA-256"))
    }

    private fun onChunk(id: String, body: JsonObject) {
        val inc = incoming[id] ?: run {
            // No state for this id: we were killed, or never accepted it. An error is
            // required rather than silence - the sender is otherwise streaming into a void.
            send(error(id, "no transfer in progress for this id on the phone"))
            return
        }
        val data = body.str("data") ?: run { fail(id, "chunk has no data"); return }
        val offset = body.long("offset") ?: inc.written

        if (offset < inc.written) {
            // A duplicate after a reconnect. Harmless and expected; applying it would
            // rewind the digest to a state that no longer matches the file.
            Log.d(TAG, "ignoring already-written chunk at $offset (have ${inc.written})")
            return
        }
        if (offset > inc.written) {
            // A gap. PROTOCOL.md is explicit that an offset we cannot honour is answered
            // with `error` and never ignored, because a silently skipped range produces a
            // file that is the right length and the wrong content.
            fail(id, "chunk offset $offset leaves a gap; phone has ${inc.written} bytes")
            return
        }

        val bytes = try {
            Base64.decode(data, Base64.DEFAULT)
        } catch (e: Exception) {
            fail(id, "chunk at $offset is not valid base64")
            return
        }

        // Overrun guard. A sender that keeps pushing past the size it offered is either
        // buggy or hostile; either way the bytes must not be written, because the only
        // bound on the destination directory is the size the peer declared.
        val limit = inc.declaredSize
        if (limit != null && limit >= 0 && inc.written + bytes.size > limit) {
            fail(id, "chunk at $offset would write ${inc.written + bytes.size} bytes " +
                "against an offer of $limit")
            return
        }

        inc.sink.write(bytes)
        inc.digest.update(bytes)
        inc.written += bytes.size
        inc.lastActivityMs = System.currentTimeMillis()

        val now = System.currentTimeMillis()
        if (now - inc.lastProgressMs >= PROGRESS_INTERVAL_MS) {
            inc.lastProgressMs = now
            // Advisory, so `offer` rather than `send`: dropping a progress packet to keep
            // the socket free for the next chunk is the right trade every time.
            OrbitBus.offer(PLUGIN, buildJsonObject {
                put("op", "progress")
                put("id", id)
                put("received", inc.written)
            })
        }
    }

    private fun onDone(id: String, body: JsonObject) {
        val inc = incoming.remove(id) ?: run {
            send(error(id, "no transfer in progress for this id on the phone"))
            return
        }
        val expected = body.str("sha256")
        val actual = hex(inc.digest.digest())

        runCatching { inc.sink.flush() }
        runCatching { inc.pfd.close() }

        if (expected == null) {
            // Required by PROTOCOL.md. Without it there is nothing to verify against, and
            // publishing an unverified file under its final name is exactly what the
            // .part convention exists to prevent.
            discard(inc, "done carried no sha256, so the file could not be verified")
            send(error(id, "done must carry sha256"))
            return
        }
        if (!expected.equals(actual, ignoreCase = true)) {
            discard(inc, "sha256 mismatch: expected $expected, got $actual")
            send(error(id, "sha256 mismatch after ${inc.written} bytes; partial deleted"))
            return
        }

        publish(inc)
    }

    /** Verified: clear IS_PENDING and drop the `.part` suffix, in one update. */
    @Suppress("DEPRECATION")
    private fun publish(inc: Incoming) {
        var attempt = 0
        var name = inc.finalName
        while (attempt < 20) {
            val values = ContentValues().apply {
                put(MediaStore.MediaColumns.DISPLAY_NAME, name)
                inc.mime?.let { put(MediaStore.MediaColumns.MIME_TYPE, it) }
                put(MediaStore.MediaColumns.IS_PENDING, 0)
            }
            try {
                resolver.update(inc.uri, values, null, null)
                prefs.edit().remove(K_PART + inc.finalName + ".part").apply()
                Log.i(TAG, "received Download/$ORBIT_DIR/$name (${inc.written} bytes, sha256 ok)")
                if (inc.purpose == "clipboard") toClipboard(inc, name)
                return
            } catch (e: Exception) {
                // A name collision throws here rather than auto-uniquifying on update.
                // Suffixing is what a browser does and is less surprising than clobbering
                // a file the user already had.
                attempt++
                name = uniquify(inc.finalName, attempt)
            }
        }
        Log.w(TAG, "could not publish ${inc.finalName}: 20 names all taken")
    }

    /**
     * Put a received file on the phone's clipboard.
     *
     * Only after the sha256 has verified and the file has been published under its final name. A
     * clipboard entry pointing at a `.part` file would be a paste that yields a truncated image,
     * which is the failure the whole `.part` convention exists to prevent.
     *
     * The clip carries the MediaStore URI rather than the bytes: `ClipData` is not a place to put
     * megabytes, and the system grants the pasting app transient read access to URIs in the clip.
     */
    private fun toClipboard(inc: Incoming, name: String) {
        // On the main thread, like OrbitClipboard does for the identical call.
        //
        // This runs on OrbitLink's reader thread, and `setPrimaryClip` throws from a background thread on
        // some OEM builds rather than failing quietly — which meant the user pasted their *previous*
        // clipboard content while the laptop had been told the transfer succeeded.
        android.os.Handler(android.os.Looper.getMainLooper()).post {
            try {
                val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                val clip = ClipData.newUri(resolver, name, inc.uri)
                cm.setPrimaryClip(clip)
                Log.i(TAG, "clipboard: $name is now on the phone's clipboard")
            } catch (e: Exception) {
                // Not fatal. The file is already saved in Downloads, so the transfer succeeded even if
                // the clipboard did not take it.
                Log.w(TAG, "could not put $name on the clipboard: $e")
            }
        }
    }

    private fun discard(inc: Incoming, why: String) {
        Log.w(TAG, "discarding ${inc.finalName}: $why")
        runCatching { resolver.delete(inc.uri, null, null) }
        prefs.edit().remove(K_PART + inc.finalName + ".part").apply()
    }

    // -----------------------------------------------------------------------
    // Sending
    // -----------------------------------------------------------------------

    /**
     * Queue shared files for the laptop. Called from [ShareActivity] via [OrbitService].
     *
     * The queue is persisted before anything is sent, so a kill between the share and the
     * transfer leaves a record to retry from rather than a file the user believes they sent.
     */
    fun enqueueOutgoing(uris: List<Uri>, purpose: String = "", docId: String = "") {
        val e = prefs.edit()
        val started = mutableListOf<Pair<String, Uri>>()
        for (u in uris) {
            val id = randomId()
            e.putString(K_OUT + id, u.toString())
            // Persisted alongside the URI so a transfer resumed after a kill is still recognised
            // as a scan. Without this a document photo that survived a restart would arrive as an
            // ordinary file and quietly not be processed.
            if (purpose.isNotEmpty()) e.putString(K_PURPOSE + id, purpose)
            // Persisted for the same reason as the purpose: a page that survives a process kill has to
            // still know which document it is a page *of*, or it reappears as a lone photo and the
            // document it belonged to is quietly one page short.
            if (docId.isNotEmpty()) e.putString(K_DOC + id, docId)
            started += id to u
        }
        // commit(), not apply(): the launches below can fail in a way that ends the
        // process, and an entry that was never flushed is a file silently not sent.
        e.commit()
        for ((id, u) in started) launchOffer(id, u, purpose, docId)
    }

    /**
     * Re-offer everything still in the persisted queue. Called when a link comes up.
     *
     * This is the sender half of section 3.4: after a kill, the laptop may already hold a
     * partial `.part` for one of these, and its `accept.offset` will say so.
     */
    fun resumePersistedOutgoing() {
        for ((k, v) in prefs.all) {
            if (!k.startsWith(K_OUT)) continue
            val id = k.removePrefix(K_OUT)
            if (outgoing.containsKey(id)) continue
            val uri = runCatching { Uri.parse(v as String) }.getOrNull() ?: continue
            // Carry the purpose across the restart, or a document photo that survived a kill
            // arrives as an ordinary file and is silently never scanned.
            val purpose = prefs.getString(K_PURPOSE + id, "") ?: ""
            val docId = prefs.getString(K_DOC + id, "") ?: ""
            Log.i(TAG, "resuming queued send $id${if (purpose.isEmpty()) "" else " ($purpose)"}")
            launchOffer(id, uri, purpose, docId)
        }
    }

    private fun launchOffer(
        id: String,
        uri: Uri,
        purpose: String = "",
        docId: String = "",
    ) {
        val o = Outgoing(id, uri)
        outgoing[id] = o
        o.job = scope.launch {
            try {
                val name = safeName(queryString(uri, OpenableColumns.DISPLAY_NAME) ?: "file")
                val size = querySize(uri)
                val mime = resolver.getType(uri)

                // Nothing to offer to. Queue it now rather than emitting an offer into a dropped
                // outbound flow and then waiting out the two-minute accept timeout — the answer is
                // already known, and two minutes of apparent progress is worse than an honest wait.
                if (!OrbitBus.linkUp.value) {
                    keepQueued(id, "no link")
                    return@launch
                }

                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "offer")
                    put("id", id)
                    put("name", name)
                    // Additive and optional (docs/PROTOCOL.md): tells the laptop this photo is a
                    // document to be scanned rather than a file to be filed.
                    if (purpose.isNotEmpty()) put("purpose", purpose)
                    // Ties this page to the others. Without it the laptop treats the photo as a
                    // document in its own right and finalises it immediately, which is the behaviour
                    // this replaces.
                    if (docId.isNotEmpty()) put("doc_id", docId)
                    // Omitted when the provider will not tell us, rather than guessed:
                    // determining it otherwise means reading the whole stream first, which
                    // is the extra full read this design exists to avoid. The `done`
                    // sha256 still makes the transfer verifiable without it.
                    if (size != null) put("size", size)
                    if (mime != null) put("mime", mime)
                    put("chunk_size", CHUNK)
                })

                val offset = withTimeoutOrNull(ACCEPT_TIMEOUT_MS) { o.accepted.await() }
                if (offset == null) {
                    // No answer is NOT the same as a refusal, and this used to treat them alike:
                    // `forgetOut` deleted the persisted queue entry, which defeated the persistence
                    // in exactly the case it exists for. A scan taken with the laptop unreachable was
                    // queued, offered into nothing, and silently dropped a couple of minutes later —
                    // no file, no error, nothing for the user to act on. That is how three document
                    // scans disappeared.
                    //
                    // An outright refusal arrives as a `reject`, which is handled elsewhere and does
                    // forget the entry. Silence only ever means "not now".
                    keepQueued(id, if (OrbitBus.linkUp.value) "no answer" else "no link")
                    return@launch
                }
                pump(o, name, offset)
            } catch (e: kotlinx.coroutines.CancellationException) {
                throw e
            } catch (e: LinkLostException) {
                // Kept, not forgotten: `resumePersistedOutgoing` re-offers it on the next link-up and
                // the laptop's `accept.offset` says how much of it already arrived.
                Log.i(TAG, "link lost while sending ${e.transferId}; it stays queued")
                keepQueued(e.transferId, "link lost mid-transfer")
            } catch (e: SecurityException) {
                // The read grant came from the share intent and did not survive whatever
                // just happened to this process. Nothing here can recover it, so say so in
                // terms the user can act on rather than retrying forever.
                Log.w(TAG, "lost read access to $uri: ${e.message}")
                send(cancel(id, "the phone lost read permission for this file; share it again"))
                forgetOut(id)
            } catch (e: Exception) {
                Log.w(TAG, "send $id failed: ${e.message}")
                send(cancel(id, "phone-side send failed: ${e.message}"))
                forgetOut(id)
            }
        }
    }

    /**
     * Stream the file out, hashing as it goes.
     *
     * One read, from byte zero, always - even on a resume that only transmits the tail.
     * `done.sha256` covers the whole file, so every byte must pass through the digest; but
     * only the bytes past `startOffset` are put on the wire. Hashing beforehand would mean
     * reading the file twice, and on a phone that is the difference between a transfer
     * that costs one pass over the storage and one that costs two.
     */
    private suspend fun pump(o: Outgoing, name: String, startOffset: Long) {
        val digest = MessageDigest.getInstance("SHA-256")
        var pos = 0L
        var seq = 0
        val stream = resolver.openInputStream(o.uri)
            ?: throw IllegalStateException("provider returned no stream for ${o.uri}")

        stream.use { ins ->
            val buf = ByteArray(CHUNK)
            while (true) {
                // Checked every chunk, because nothing downstream reports a drop.
                //
                // `OrbitBus.send` succeeds into a flow whose collector discards messages when the link
                // is gone, and `OrbitLink.send` returns false rather than throwing. So a link that died
                // mid-transfer used to let this loop run to completion, send `done` into nothing, call
                // `forgetOut` — deleting the persisted queue entry — and log "sent". The file was then
                // unrecoverable: the laptop had a partial it would never be offered again, and the phone
                // had forgotten it existed. That is precisely the loss the persisted queue exists to
                // prevent.
                if (!OrbitBus.linkUp.value) {
                    throw LinkLostException(o.id)
                }
                val n = ins.read(buf)
                if (n < 0) break
                if (n == 0) continue
                digest.update(buf, 0, n)
                val blockStart = pos
                pos += n
                if (pos > startOffset) {
                    val from = if (blockStart >= startOffset) 0
                               else (startOffset - blockStart).toInt()
                    OrbitBus.send(PLUGIN, buildJsonObject {
                        put("op", "chunk")
                        put("id", o.id)
                        put("seq", seq++)
                        put("offset", blockStart + from)
                        // NO_WRAP is load-bearing, not tidiness: the default encoder
                        // inserts a newline every 76 characters and the transport is one
                        // packet per line, so a wrapped chunk would split the packet and
                        // desynchronise the peer's reader for the rest of the session.
                        put("data", Base64.encodeToString(buf, from, n - from, Base64.NO_WRAP))
                    })
                }
            }
        }

        if (!OrbitBus.linkUp.value) {
            // The last chunk may have gone out but `done` would not, and without `done` the laptop has
            // no hash and will not publish the file. Retry rather than forget.
            throw LinkLostException(o.id)
        }
        OrbitBus.send(PLUGIN, buildJsonObject {
            put("op", "done")
            put("id", o.id)
            put("sha256", hex(digest.digest()))
        })
        forgetOut(o.id)
        Log.i(TAG, "sent $name ($pos bytes, resumed from $startOffset)")
    }

    /**
     * Thrown when the link disappears mid-transfer.
     *
     * A distinct type so the handler can tell "the link went away, keep the file queued" from a genuine
     * failure like losing read permission, which must not be retried for ever.
     */
    private class LinkLostException(val transferId: String) :
        Exception("the link went away mid-transfer")

    private fun onAccept(id: String, body: JsonObject) {
        val o = outgoing[id] ?: run {
            Log.d(TAG, "accept for unknown transfer $id")
            return
        }
        body.str("name")?.let { used ->
            // The receiver tells us the name it actually used after reducing ours to a
            // basename. Worth surfacing: it is the only way to know where the file landed.
            Log.i(TAG, "laptop stored $id as '$used'")
        }
        o.accepted.complete(body.long("offset") ?: 0L)
    }

    private fun onReject(id: String, body: JsonObject) {
        Log.i(TAG, "laptop rejected $id: ${body.str("reason")}")
        // Forgotten rather than retried. A rejection is a decision, and re-offering on
        // every reconnect would turn "no space in ~/Downloads/Orbit" into a loop.
        outgoing.remove(id)?.job?.cancel()
        forgetOut(id)
    }

    private fun onAbort(id: String, op: String, reason: String?) {
        Log.i(TAG, "$op on $id: ${reason ?: "no reason given"}")
        outgoing.remove(id)?.let { it.job?.cancel(); forgetOut(id) }
        incoming.remove(id)?.let { inc ->
            runCatching { inc.pfd.close() }
            // The partial stays on disk and stays recorded. If the laptop offers this file
            // again, `openPart` finds it and the transfer resumes instead of restarting -
            // which is the entire reason the .part convention is worth its complexity.
            Log.i(TAG, "kept ${inc.written} bytes of ${inc.finalName} for a later resume")
        }
    }

    /**
     * Abandon inbound transfers that have gone quiet, per PROTOCOL.md's ~90s rule.
     *
     * The asymmetry in what happens to the partial is the point: bytes on disk *are* the
     * resume mechanism, so a partial with content is kept and stays recorded for a later
     * `accept.offset`. An empty one has nothing to resume from, and leaving zero-byte
     * `.part` files in the user's Download folder is how a feature stops being trusted.
     */
    private fun sweepStalled() {
        val now = System.currentTimeMillis()
        for ((id, inc) in incoming) {
            if (now - inc.lastActivityMs < STALL_TIMEOUT_MS) continue
            incoming.remove(id)
            runCatching { inc.sink.flush() }
            runCatching { inc.pfd.close() }
            if (inc.written > 0L) {
                Log.w(TAG, "abandoning stalled $id; kept ${inc.written} bytes of " +
                    "${inc.finalName} for a later resume")
            } else {
                discard(inc, "stalled with no bytes received")
            }
            send(error(id, "abandoned after ${STALL_TIMEOUT_MS / 1000}s of silence"))
        }
    }

    /** Abandon a receive and tell the peer why. */
    private fun fail(id: String, reason: String) {
        incoming.remove(id)?.let { inc ->
            runCatching { inc.pfd.close() }
            discard(inc, reason)
        }
        send(error(id, reason))
    }

    /**
     * Leave a queued send in the persisted queue so the next link-up retries it.
     *
     * Only the in-memory job is dropped. [resumePersistedOutgoing] re-offers whatever is still in
     * prefs when a link comes up, so this is what turns "the laptop was not there" into "it arrives
     * when the laptop is there" instead of "it is gone".
     */
    private fun keepQueued(id: String, why: String) {
        outgoing.remove(id)
        val tries = prefs.getInt(K_TRIES + id, 0) + 1
        if (tries >= MAX_OFFER_TRIES) {
            Log.w(TAG, "giving up on queued send $id after $tries attempts ($why)")
            forgetOut(id)
            return
        }
        prefs.edit().putInt(K_TRIES + id, tries).apply()
        Log.i(TAG, "send $id still queued ($why); attempt $tries of $MAX_OFFER_TRIES, " +
            "will retry when the laptop is reachable")
    }

    private fun forgetOut(id: String) {
        outgoing.remove(id)
        prefs.edit()
            .remove(K_OUT + id)
            .remove(K_PURPOSE + id)
            .remove(K_TRIES + id)
            .remove(K_DOC + id)
            .apply()
    }

    // -----------------------------------------------------------------------
    // Small helpers
    // -----------------------------------------------------------------------

    private fun send(body: JsonObject) {
        // Control messages are small and must not be lost - a dropped `accept` stalls the
        // whole transfer - but this is called from the reader thread, which must not
        // suspend. `offer` on a 32-slot buffer that only bulk chunks ever fill is the
        // right compromise, and a lost accept is recovered by the sender's own timeout.
        OrbitBus.offer(PLUGIN, body)
    }

    /**
     * `accept` carries the name we actually used, per PROTOCOL.md.
     *
     * We reduce `name` to a basename before it becomes a path, so `../../tmp/x` lands as
     * `x` inside `Download/Orbit`. A sender cannot know that happened unless we say so,
     * and a receiver that rewrites silently leaves the sender describing a file that is
     * not where it thinks it is.
     */
    private fun accept(id: String, offset: Long, name: String) = buildJsonObject {
        put("op", "accept"); put("id", id); put("offset", offset); put("name", name)
    }

    private fun reject(id: String, reason: String) = buildJsonObject {
        put("op", "reject"); put("id", id); put("reason", reason)
    }

    private fun error(id: String, reason: String) = buildJsonObject {
        put("op", "error"); put("id", id); put("reason", reason)
    }

    private fun cancel(id: String, reason: String) = buildJsonObject {
        put("op", "cancel"); put("id", id); put("reason", reason)
    }

    private fun randomId(): String {
        val b = ByteArray(8).also { java.security.SecureRandom().nextBytes(it) }
        return b.joinToString("") { "%02x".format(it) }
    }

    private fun hex(bytes: ByteArray) = bytes.joinToString("") { "%02x".format(it) }

    /**
     * Reduce a peer-supplied name to something safe to hand MediaStore.
     *
     * The name arrives over the wire from another machine, so it is untrusted input.
     * Stripping directory separators is the point: `../../../evil` as a DISPLAY_NAME is
     * the traversal this closes, and MediaProvider's own validation is not something to
     * rely on for it.
     */
    private fun safeName(raw: String): String {
        val base = raw.substringAfterLast('/').substringAfterLast('\\')
        val cleaned = base.filter { it.code >= 0x20 && it != ':' }.trim()
        // 200 leaves room for the ".part" suffix and a " (n)" collision suffix inside the
        // 255-byte limit that every Android filesystem enforces.
        val trimmed = if (cleaned.length > 200) cleaned.take(200) else cleaned
        // "." and ".." survive basename reduction and are directory entries, not names.
        // MediaStore would reject them, but not before we had opened a row for them.
        if (trimmed.isBlank() || trimmed == "." || trimmed == "..") return "orbit-file"
        return trimmed
    }

    /** `photo.jpg` -> `photo (1).jpg`. Suffix before the extension, as a browser does. */
    private fun uniquify(name: String, n: Int): String {
        val dot = name.lastIndexOf('.')
        return if (dot <= 0) "$name ($n)"
        else name.substring(0, dot) + " ($n)" + name.substring(dot)
    }

    private fun fileLength(uri: Uri): Long? = try {
        // statSize on the descriptor, not the SIZE column: the column is populated by
        // MediaProvider and lags behind a file we are still appending to.
        resolver.openFileDescriptor(uri, "r")?.use { it.statSize.takeIf { s -> s >= 0 } }
    } catch (e: Exception) {
        null
    }

    // Block body, not an expression body: the early `return null`s below are non-local
    // returns out of `use {}` (legal, because `use` is inline) and Kotlin forbids `return`
    // in a function whose body is an expression. Rewriting them as a nested null-dance
    // would obscure the point, which is that a short read means we cannot trust the digest.
    private fun seedDigest(uri: Uri, upTo: Long): MessageDigest? {
      return try {
        val md = MessageDigest.getInstance("SHA-256")
        if (upTo > 0L) {
            resolver.openInputStream(uri)?.use { ins ->
                var remaining = upTo
                val buf = ByteArray(CHUNK)
                while (remaining > 0) {
                    val want = minOf(buf.size.toLong(), remaining).toInt()
                    val n = ins.read(buf, 0, want)
                    if (n <= 0) return null
                    md.update(buf, 0, n)
                    remaining -= n
                }
            } ?: return null
        }
        md
      } catch (e: Exception) {
        null
      }
    }

    private fun queryString(uri: Uri, column: String): String? = try {
        resolver.query(uri, arrayOf(column), null, null, null)?.use { c ->
            if (c.moveToFirst() && !c.isNull(0)) c.getString(0) else null
        }
    } catch (e: Exception) {
        null
    }

    private fun querySize(uri: Uri): Long? {
        val fromColumn = try {
            resolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { c ->
                if (c.moveToFirst() && !c.isNull(0)) c.getLong(0) else null
            }
        } catch (e: Exception) {
            null
        }
        if (fromColumn != null && fromColumn >= 0) return fromColumn
        // Some providers (notably ones backing ACTION_SEND from chat apps) leave SIZE
        // null but do report a length on the descriptor.
        return try {
            resolver.openAssetFileDescriptor(uri, "r")?.use {
                it.length.takeIf { l -> l >= 0 && l != android.content.res.AssetFileDescriptor.UNKNOWN_LENGTH }
            }
        } catch (e: Exception) {
            null
        }
    }
}
