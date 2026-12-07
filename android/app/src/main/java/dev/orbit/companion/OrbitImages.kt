package dev.orbit.companion

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.Drawable
import android.util.Base64
import java.io.ByteArrayOutputStream

/**
 * Shared image reduction for the two plugins that put pictures on the wire: notification
 * app icons and media album art.
 *
 * Both have the same problem and therefore the same solution. The wire is
 * newline-delimited JSON with base64 payloads, so an image costs 33% more than its bytes
 * and lands in a single line that the peer must buffer whole. An un-resized album art
 * bitmap from Spotify is routinely 1200×1200; PNG-encoded and base64'd that is several
 * megabytes on one line, which on a 2.5 GiB phone with an aggressive low-memory killer
 * (RECON) is a way to get the service reaped mid-send.
 *
 * PROTOCOL.md fixes the budgets — ≤ 48 dp for icons, ≤ 64 KiB for art — and this file is
 * the only place they are enforced.
 */
object OrbitImages {

    /**
     * Rasterise a drawable at `sizePx` square.
     *
     * Handles the `BitmapDrawable` fast path but must not *only* handle it: modern app
     * icons are `AdaptiveIconDrawable` or vectors, which have no backing bitmap at all
     * and would come back null from a naive cast. Those are drawn through a `Canvas`
     * instead, which is also how the launcher does it.
     */
    fun drawableToBitmap(d: Drawable, sizePx: Int): Bitmap? = try {
        if (d is BitmapDrawable && d.bitmap != null) {
            Bitmap.createScaledBitmap(d.bitmap, sizePx, sizePx, true)
        } else {
            val bmp = Bitmap.createBitmap(sizePx, sizePx, Bitmap.Config.ARGB_8888)
            val c = Canvas(bmp)
            // setBounds is mandatory: a drawable that has never been laid out has zero
            // intrinsic bounds and draws nothing at all, producing a silently blank icon.
            d.setBounds(0, 0, sizePx, sizePx)
            d.draw(c)
            bmp
        }
    } catch (e: Exception) {
        null
    }

    /**
     * PNG-encode as base64, shrinking until the result fits `maxBytes`.
     *
     * The loop exists because PNG is lossless and PROTOCOL.md asks for PNG specifically,
     * so the only lever on size is pixel count. Album art is photographic and compresses
     * badly, so a 256×256 PNG can exceed 64 KiB on its own; guessing a single dimension
     * that "usually fits" would mean occasionally shipping a 200 KiB line.
     *
     * Returns null rather than an over-budget string when even the smallest step fits
     * nowhere — an absent `art_png_b64` is a correct message, an oversized one is not.
     */
    fun toBase64Png(source: Bitmap, maxDimen: Int, maxBytes: Int): String? {
        var dimen = maxDimen
        while (dimen >= 48) {
            val scaled = try {
                if (source.width <= dimen && source.height <= dimen) source
                else {
                    // Keep the aspect ratio: a squashed album cover looks like a bug in
                    // the laptop UI, and the UI cannot tell that it was our fault.
                    val ratio = source.width.toFloat() / source.height.toFloat()
                    val w = if (ratio >= 1f) dimen else (dimen * ratio).toInt().coerceAtLeast(1)
                    val h = if (ratio >= 1f) (dimen / ratio).toInt().coerceAtLeast(1) else dimen
                    Bitmap.createScaledBitmap(source, w, h, true)
                }
            } catch (e: Exception) {
                return null
            }
            val out = ByteArrayOutputStream()
            if (!scaled.compress(Bitmap.CompressFormat.PNG, 100, out)) return null
            // NO_WRAP is not cosmetic. The default encoder inserts newlines every 76
            // characters, and the transport is one JSON packet per *line* — a wrapped
            // base64 string would split the packet and desynchronise the reader.
            val b64 = Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP)
            if (b64.length <= maxBytes) return b64
            dimen /= 2
        }
        return null
    }

    /**
     * A photo thumbnail as base64 JPEG, dropping quality until it fits.
     *
     * JPEG rather than PNG, unlike [toBase64Png]: a photograph is continuous-tone, which is the case PNG
     * is worst at — a 320 px photo thumbnail comes out several times larger as PNG than as JPEG at
     * indistinguishable quality. Album art can stay PNG because it is often flat colour and text.
     *
     * Quality is reduced before dimensions, because a slightly soft thumbnail still identifies the shot
     * while a very small one does not.
     */
    fun toBase64Jpeg(source: Bitmap, maxBytes: Int): String? {
        for (quality in intArrayOf(85, 70, 55, 40)) {
            val out = ByteArrayOutputStream()
            if (!source.compress(Bitmap.CompressFormat.JPEG, quality, out)) return null
            // NO_WRAP for the same reason as the PNG path: the transport is one JSON packet per line,
            // and the default encoder's newlines would split the packet.
            val b64 = Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP)
            if (b64.length <= maxBytes) return b64
        }
        // Still too big at the lowest quality: halve the dimensions and try once more, rather than
        // shipping something over budget.
        val half = try {
            Bitmap.createScaledBitmap(
                source,
                (source.width / 2).coerceAtLeast(1),
                (source.height / 2).coerceAtLeast(1),
                true,
            )
        } catch (e: Exception) {
            return null
        }
        val out = ByteArrayOutputStream()
        if (!half.compress(Bitmap.CompressFormat.JPEG, 60, out)) return null
        val b64 = Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP)
        return b64.takeIf { it.length <= maxBytes }
    }
}
