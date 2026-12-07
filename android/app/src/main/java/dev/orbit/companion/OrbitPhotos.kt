package dev.orbit.companion

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.database.ContentObserver
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.provider.MediaStore
import android.util.Log
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.add
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Announces new photos, and sends an original when asked.
 *
 * ## A thumbnail, not the photo
 *
 * A camera shot is 3-5 MB. Announcing one costs a few KB — a downscaled JPEG plus its metadata — and the
 * original is only transferred when the laptop asks. That keeps the common case ("something was taken,
 * do I care?") cheap, and it means the feature is usable on mobile data rather than something to switch
 * off.
 *
 * ## The observer reports change, not content
 *
 * `ContentObserver` on the images collection fires for any write — new photos, edits, deletions, and the
 * gallery's own bookkeeping. It carries no useful description of what happened, so the only reliable
 * approach is to remember the highest id seen and query for anything above it. Comparing timestamps
 * instead would miss a photo imported with an older date, and re-scanning everything would be a full
 * table read on every write.
 *
 * ## Screenshots are announced too
 *
 * They are the thing most often wanted on a laptop. The bucket name travels with the photo so the laptop
 * can tell them apart, rather than this deciding what counts as interesting.
 */
object OrbitPhotos {

    const val PLUGIN = "photos"
    private const val TAG = "OrbitPhotos"

    /** Long edge of the thumbnail. Big enough to recognise the shot, small enough to be a few KB. */
    private const val THUMB_PX = 320

    /** Ceiling on a thumbnail, so an odd image cannot produce a huge announcement. */
    private const val THUMB_MAX_BYTES = 48 * 1024

    private const val PREFS = "orbit-photos"
    private const val KEY_LAST_ID = "last_id"

    /**
     * How long to wait after a gallery change before looking at it.
     *
     * Two reasons, both observed. MediaStore inserts the row *before* the file is written, so an
     * immediate query reports `SIZE` as 0 — the first screenshot announced itself as "0 KB". And a single
     * photo fires the observer several times as the row is created and then updated, so querying on each
     * one means repeated work for one photo.
     */
    private const val DEBOUNCE_MS = 900L

    /**
     * How many new photos one pass announces.
     *
     * Bigger than the old 10 because the query returns the *newest* n: a batch import of 25 images had 15
     * of them stepped over for ever. Still bounded, so one pass cannot build an unbounded reply.
     */
    private const val ANNOUNCE_BATCH = 40

    /**
     * How many photos may carry a thumbnail in a single `list` reply.
     *
     * The per-thumbnail cap is 48 KiB, so an unbounded 200-photo reply held ~10 MB of base64, copied it
     * into a JSON array, then serialised another full copy as one line — a ~30 MB spike on a device running
     * with tens of megabytes free, which is the low-memory killer's cue to reap the service mid-reply.
     */
    private const val MAX_THUMBS_PER_REPLY = 25

    private var observer: ContentObserver? = null
    private var thread: HandlerThread? = null

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /** The permission needed to read the gallery, which differs by version. */
    private fun readPermission(): String =
        if (Build.VERSION.SDK_INT >= 33) Manifest.permission.READ_MEDIA_IMAGES
        else Manifest.permission.READ_EXTERNAL_STORAGE

    fun canRead(ctx: Context): Boolean =
        ctx.checkSelfPermission(readPermission()) == PackageManager.PERMISSION_GRANTED

    val PERMISSIONS: Array<String> get() = arrayOf(readPermission())

    // -----------------------------------------------------------------------
    // Watching
    // -----------------------------------------------------------------------

    /**
     * Start watching for new photos. Idempotent.
     *
     * On its own thread: the callback queries MediaStore and encodes a JPEG, and doing that on the main
     * thread is how a service earns an ANR.
     */
    fun startWatching(ctx: Context) {
        if (observer != null) return
        if (!canRead(ctx)) {
            Log.i(TAG, "not watching: no media permission yet")
            return
        }
        val t = HandlerThread("orbit-photos").apply { start() }
        thread = t
        val handler = Handler(t.looper)
        val scan = Runnable {
            runCatching { announceNew(ctx) }
                .onFailure { Log.w(TAG, "scan after a media change failed: ${it.message}") }
        }
        val obs = object : ContentObserver(handler) {
            override fun onChange(selfChange: Boolean, uri: Uri?) {
                // Any write at all. What actually changed is worked out by querying for ids above the
                // highest one already seen — see the class note. Debounced: see DEBOUNCE_MS.
                handler.removeCallbacks(scan)
                handler.postDelayed(scan, DEBOUNCE_MS)
            }
        }
        ctx.contentResolver.registerContentObserver(
            MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
            true,
            obs,
        )
        observer = obs
        // Establish the baseline without announcing: on first run every existing photo is "new", and
        // notifying for a thousand old pictures would be indefensible.
        if (!prefs(ctx).contains(KEY_LAST_ID)) {
            val newest = newestId(ctx)
            prefs(ctx).edit().putLong(KEY_LAST_ID, newest).apply()
            Log.i(TAG, "baseline set at id $newest; only later photos will be announced")
        }
        Log.i(TAG, "watching for new photos")
    }

    fun stopWatching(ctx: Context) {
        observer?.let { runCatching { ctx.contentResolver.unregisterContentObserver(it) } }
        observer = null
        thread?.quitSafely()
        thread = null
    }

    private fun newestId(ctx: Context): Long {
        queryImages(ctx, arrayOf(MediaStore.Images.Media._ID), null, null, 1)
            ?.use { c -> if (c.moveToFirst()) return c.getLong(0) }
        return 0L
    }

    /**
     * Query the images collection, newest first, with a row limit.
     *
     * The limit goes in a query `Bundle`, not appended to the sort order. MediaStore on API 30+ rejects
     * `"_id DESC LIMIT 30"` outright — `Invalid token LIMIT` — even though several other providers,
     * including the SMS one, accept exactly that. Different providers, different rules.
     */
    private fun queryImages(
        ctx: Context,
        projection: Array<String>,
        where: String?,
        args: Array<String>?,
        limit: Int,
    ): android.database.Cursor? {
        val bundle = android.os.Bundle().apply {
            putString(
                android.content.ContentResolver.QUERY_ARG_SQL_SORT_ORDER,
                "${MediaStore.Images.Media._ID} DESC",
            )
            putInt(android.content.ContentResolver.QUERY_ARG_LIMIT, limit)
            if (where != null) {
                putString(android.content.ContentResolver.QUERY_ARG_SQL_SELECTION, where)
            }
            if (args != null) {
                putStringArray(
                    android.content.ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS,
                    args,
                )
            }
        }
        return ctx.contentResolver.query(
            MediaStore.Images.Media.EXTERNAL_CONTENT_URI, projection, bundle, null
        )
    }

    /** Announce anything with an id above the last one seen. */
    private fun announceNew(ctx: Context) {
        // Nothing is consumed while the link is down.
        //
        // `OrbitBus.offer` returns true as long as the flow has buffer space; the message is discarded
        // later by the service's collector when there is no link. So an evening of photos was "announced"
        // into nothing, `last_id` advanced past them, and they were never mentioned again. The comment here
        // used to claim a crash re-announces rather than skipping — true for a crash, but the drop case is
        // far more common and did skip.
        if (!OrbitBus.linkUp.value) {
            Log.d(TAG, "not announcing yet: no link. The next change or connect will pick these up.")
            return
        }
        val last = prefs(ctx).getLong(KEY_LAST_ID, 0L)
        // Ask for more than a handful, because `_ID DESC LIMIT n` returns the *newest* n — so importing 25
        // images and taking 10 skipped the other 15 permanently once `last_id` jumped to the maximum.
        val fresh = query(ctx, sinceId = last, limit = ANNOUNCE_BATCH)
        if (fresh.isEmpty()) return
        var announced = 0
        // Advanced only over ids actually announced, and only contiguously from the oldest — so a partial
        // batch leaves the rest to the next pass instead of stepping over them.
        var highest = last
        for (p in fresh) {
            if (!OrbitBus.linkUp.value) {
                Log.i(TAG, "link went away mid-announcement; $announced sent, the rest wait")
                break
            }
            OrbitBus.offer(PLUGIN, buildJsonObject {
                put("op", "new")
                put("photo", p.toJson(withThumb = true))
            })
            highest = maxOf(highest, p.id)
            announced++
            Log.i(TAG, "announced photo ${p.id} from ${p.bucket}")
        }
        if (highest > last) prefs(ctx).edit().putLong(KEY_LAST_ID, highest).apply()
    }

    // -----------------------------------------------------------------------
    // Requests from the laptop
    // -----------------------------------------------------------------------

    suspend fun onPacket(ctx: Context, body: JsonObject) {
        when (val op = body.str("op")) {
            "list" -> {
                if (!canRead(ctx)) {
                    return reportError("no media permission, so Orbit cannot read the gallery")
                }
                val limit = (body.int("limit") ?: 30).coerceIn(1, 200)
                val list = runCatching { query(ctx, sinceId = 0, limit = limit) }
                    .onFailure { Log.w(TAG, "listing photos failed: ${it.message}") }
                    .getOrNull() ?: return reportError("could not read the gallery")
                // Metadata for everything asked for, thumbnails for the newest few. A list is for
                // choosing from, and the originals are fetched individually anyway.
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "photos")
                    put("photos", buildJsonArray {
                        list.reversed().forEachIndexed { i, e ->
                            add(e.toJson(withThumb = i < MAX_THUMBS_PER_REPLY))
                        }
                    })
                })
                Log.i(TAG, "sent ${list.size} photos, ${minOf(list.size, MAX_THUMBS_PER_REPLY)} with thumbnails")
            }

            "fetch" -> {
                val id = body.long("id") ?: return reportError("no id")
                if (!canRead(ctx)) {
                    return reportError("no media permission, so Orbit cannot read the gallery")
                }
                val uri = MediaStore.Images.Media.EXTERNAL_CONTENT_URI.buildUpon()
                    .appendPath(id.toString()).build()
                OrbitBus.send(PLUGIN, buildJsonObject { put("op", "sending"); put("id", id) })
                // Through the file-transfer queue with `purpose: "photo"`, so it gets chunking, resume
                // and hash verification, and lands in Pictures rather than Downloads.
                val intent = android.content.Intent(ctx, OrbitService::class.java).apply {
                    action = OrbitService.ACTION_SEND_FILES
                    putParcelableArrayListExtra(OrbitService.EXTRA_URIS, arrayListOf(uri))
                    putExtra(OrbitService.EXTRA_PURPOSE, "photo")
                    clipData = android.content.ClipData.newRawUri("orbit-photo", uri)
                    addFlags(android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
                runCatching { ctx.startForegroundService(intent) }
                    .onFailure { Log.w(TAG, "could not queue photo $id: ${it.message}") }
            }

            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    private suspend fun reportError(reason: String) {
        Log.w(TAG, reason)
        OrbitBus.send(PLUGIN, buildJsonObject { put("op", "error"); put("reason", reason) })
    }

    // -----------------------------------------------------------------------
    // Reading the gallery
    // -----------------------------------------------------------------------

    private class Entry(
        val id: Long,
        val name: String,
        val bytes: Long,
        val width: Int,
        val height: Int,
        val at: Long,
        val bucket: String,
        val thumb: String?,
    ) {
        fun toJson(withThumb: Boolean) = buildJsonObject {
            put("id", id)
            put("name", name)
            put("bytes", bytes)
            put("width", width)
            put("height", height)
            put("at", at)
            put("bucket", bucket)
            if (withThumb && thumb != null) put("thumb_b64", thumb)
        }
    }

    private fun query(ctx: Context, sinceId: Long, limit: Int): List<Entry> {
        val cols = arrayOf(
            MediaStore.Images.Media._ID,
            MediaStore.Images.Media.DISPLAY_NAME,
            MediaStore.Images.Media.SIZE,
            MediaStore.Images.Media.WIDTH,
            MediaStore.Images.Media.HEIGHT,
            MediaStore.Images.Media.DATE_ADDED,
            MediaStore.Images.Media.BUCKET_DISPLAY_NAME,
        )
        val where = if (sinceId > 0) "${MediaStore.Images.Media._ID} > ?" else null
        val args = if (sinceId > 0) arrayOf(sinceId.toString()) else null
        val out = ArrayList<Entry>()
        queryImages(ctx, cols, where, args, limit)?.use { c ->
            while (c.moveToNext()) {
                val id = c.getLong(0)
                val uri = MediaStore.Images.Media.EXTERNAL_CONTENT_URI.buildUpon()
                    .appendPath(id.toString()).build()
                out.add(
                    Entry(
                        id = id,
                        name = c.getString(1) ?: "photo-$id.jpg",
                        // Falls back to the file's real length when the column says 0. The column lags
                        // the write, and "0 KB" in a notification is worse than a moment's extra work.
                        bytes = c.getLong(2).takeIf { it > 0 } ?: sizeOf(ctx, uri),
                        width = c.getInt(3),
                        height = c.getInt(4),
                        // DATE_ADDED is seconds; the wire format is milliseconds everywhere else, and
                        // mixing the two silently puts photos in 1970.
                        at = c.getLong(5) * 1000L,
                        bucket = c.getString(6) ?: "",
                        thumb = thumbnail(ctx, uri),
                    )
                )
            }
        }
        // Oldest first when announcing a batch, so they arrive in the order they were taken.
        return out.asReversed()
    }

    /** The file's real length, for when MediaStore's `SIZE` column has not caught up. */
    private fun sizeOf(ctx: Context, uri: Uri): Long = runCatching {
        ctx.contentResolver.openFileDescriptor(uri, "r")?.use { it.statSize.coerceAtLeast(0L) } ?: 0L
    }.getOrDefault(0L)

    /** A small JPEG for the laptop to show, or null if it could not be made. */
    private fun thumbnail(ctx: Context, uri: Uri): String? = runCatching {
        val size = android.util.Size(THUMB_PX, THUMB_PX)
        val bmp = ctx.contentResolver.loadThumbnail(uri, size, null)
        OrbitImages.toBase64Jpeg(bmp, THUMB_MAX_BYTES)
    }.onFailure { Log.d(TAG, "no thumbnail for $uri: ${it.message}") }.getOrNull()
}
