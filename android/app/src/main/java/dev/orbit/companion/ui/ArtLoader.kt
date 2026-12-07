package dev.orbit.companion.ui

import android.graphics.BitmapFactory
import android.util.Log
import android.util.LruCache
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.net.HttpURLConnection
import java.net.URL

/**
 * Fetches and caches cover art.
 *
 * ## Why this is hand-rolled
 *
 * No Coil, no Glide. `integration::http` on the daemon side states this project's position on
 * dependencies — one has to earn its place — and what is needed here is genuinely small: fetch an image
 * over HTTP, decode it, keep a few in memory. An image-loading library brings transformations, disk
 * caching, placeholder chaining and a lifecycle-aware request manager, none of which is wanted for one
 * 76 dp tile.
 *
 * ## What it deliberately refuses
 *
 * **Anything that is not `http` or `https`.** Firefox does sometimes publish an `mpris:artUrl`, and when it
 * does it is a `file://` path inside Firefox's own profile directory on the *laptop* — which this phone
 * cannot open and must not try to. A `file://` URL reaching a phone is not artwork, it is a path that
 * happens to look like one. The daemon filters these too; this is the second gate, because the consequence
 * of getting it wrong is an exception on a background thread rather than a missing image.
 *
 * **Anything oversized.** [MAX_BYTES] caps a download, because the URL comes from a media source and
 * nothing about the protocol promises a thumbnail. YouTube's `hqdefault.jpg` is ~23 kB and its
 * `maxresdefault.jpg` is ~205 kB, so the cap sits well above the real cases while still bounding a
 * pathological one.
 *
 * ## Failure is silent and permanent per URL
 *
 * A URL that fails is cached as a failure so the next composition does not retry it. Art is decoration:
 * a card with no image is fine, and a card that re-requests a dead URL on every recomposition is not.
 */
object ArtLoader {
    private const val TAG = "ArtLoader"

    /** Roughly a dozen covers at 76 dp, which is more than any one screen shows. */
    private val cache = LruCache<String, Result>(12)

    /** 512 kB: comfortably above `maxresdefault.jpg` and far below anything that would hurt. */
    private const val MAX_BYTES = 512 * 1024

    private const val CONNECT_MS = 6_000
    private const val READ_MS = 6_000

    private class Result(val image: ImageBitmap?)

    /**
     * The art for `url`, or null.
     *
     * Suspending and cached, so a recomposition with the same URL is free and a different one does not
     * block the frame it was requested on.
     */
    /**
     * What is already in memory for `url`, without fetching — for a caller that must draw on the first
     * frame or not at all (the cover's flight in `ArtFlight.kt`). Null means "not loaded", not "no art".
     */
    fun peek(url: String?): ImageBitmap? =
        url?.takeIf { it.isNotBlank() }?.let { cache.get(it)?.image }

    suspend fun load(url: String?): ImageBitmap? {
        val u = url?.takeIf { it.isNotBlank() } ?: return null
        // The scheme gate. See the class note on why `file://` reaches here at all.
        if (!u.startsWith("http://") && !u.startsWith("https://")) {
            Log.d(TAG, "refusing a non-http art url")
            return null
        }
        cache.get(u)?.let { return it.image }

        val image = withContext(Dispatchers.IO) {
            var conn: HttpURLConnection? = null
            try {
                conn = (URL(u).openConnection() as HttpURLConnection).apply {
                    connectTimeout = CONNECT_MS
                    readTimeout = READ_MS
                    instanceFollowRedirects = true
                    setRequestProperty("Accept", "image/*")
                }
                if (conn.responseCode != 200) {
                    Log.d(TAG, "art fetch answered HTTP ${conn.responseCode}")
                    return@withContext null
                }
                // Bounded read. `readBytes()` with no limit would trust a remote Content-Length.
                val bytes = conn.inputStream.use { input ->
                    val out = java.io.ByteArrayOutputStream()
                    val buf = ByteArray(16 * 1024)
                    var total = 0
                    while (true) {
                        val n = input.read(buf)
                        if (n <= 0) break
                        total += n
                        if (total > MAX_BYTES) {
                            Log.d(TAG, "art exceeded ${MAX_BYTES / 1024}kB; dropped")
                            return@withContext null
                        }
                        out.write(buf, 0, n)
                    }
                    out.toByteArray()
                }
                BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()
            } catch (e: Exception) {
                Log.d(TAG, "art fetch failed: ${e.message}")
                null
            } finally {
                runCatching { conn?.disconnect() }
            }
        }
        // Cached either way — a failure is remembered so it is not retried every recomposition.
        cache.put(u, Result(image))
        return image
    }
}

/**
 * The art for `url` as composition state, or null while loading and after a failure.
 *
 * Keyed on the URL so a track change starts a new fetch and a recomposition does not.
 */
@Composable
fun rememberArt(url: String?): ImageBitmap? {
    var image by remember(url) { mutableStateOf<ImageBitmap?>(null) }
    LaunchedEffect(url) { image = ArtLoader.load(url) }
    return image
}
