package dev.orbit.companion

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.util.Log
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * URLs, in both directions.
 *
 * Not to be confused with [OrbitLink], which is the transport. This is the user-facing "open this on the
 * other device" feature.
 *
 * ## Why an arriving link becomes a notification rather than opening straight away
 *
 * Since Android 10 a background process may not start an activity, and this handler runs inside a
 * foreground *service* with no activity of its own — `startActivity` from here is dropped by the system
 * with nothing but a logcat line to show for it. Testing it while the app happens to be in the foreground
 * hides the problem completely, which is exactly how a feature ships broken.
 *
 * So the link arrives as a notification whose tap opens it. That is one extra gesture, and in exchange it
 * works from a locked screen, from another app, and from a cold process. It also means a link sent by
 * accident does not hijack whatever the user was looking at.
 *
 * The `Copy` action is there because some URLs are not for a browser — a `magnet:` or an internal host
 * with no app to handle it — and a link that cannot be opened should still be recoverable.
 */
object OrbitLinks {

    const val PLUGIN = "links"
    private const val TAG = "OrbitLinks"
    private const val CHANNEL = "orbit-links"

    /** Distinct per link so several can sit in the shade at once. */
    private var nextId = 5100

    /**
     * Schemes allowed to become a tappable notification.
     *
     * The laptop screens what it sends, but this side must not depend on that: the check exists so that a
     * compromised or buggy peer cannot get an `intent:` or `file:` URL in front of the user's thumb, where
     * one tap could reach a local file or a chooser for an app-specific deep link. Everything else is
     * shown as text with only the copy action.
     */
    private val TAPPABLE = setOf("http", "https", "mailto", "tel", "geo", "magnet")

    suspend fun onPacket(ctx: Context, body: JsonObject) {
        when (val op = body.str("op")) {
            "open" -> {
                val url = body.str("url")?.trim().orEmpty()
                if (url.isEmpty()) {
                    Log.w(TAG, "an open with no url")
                    return
                }
                val title = body.str("title")?.takeIf { it.isNotBlank() }
                // Counted, not printed: a URL is content. The scheme is safe to log and is the thing
                // worth knowing when a link does not open.
                Log.i(TAG, "link from the laptop: scheme=${schemeOf(url)}, ${url.length} chars")
                show(ctx, url, title)
            }

            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    /** Send a URL to the laptop. */
    suspend fun send(url: String, title: String?) {
        OrbitBus.send(PLUGIN, buildJsonObject {
            put("op", "open")
            put("url", url)
            if (title != null) put("title", title)
        })
    }

    /**
     * Queue a URL for the laptop without suspending.
     *
     * Used from the share sheet, which runs on an activity's main thread. Returns false when the outbound
     * buffer is full, so the caller can say so rather than pretending it went.
     */
    fun offer(url: String, title: String?): Boolean =
        OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "open")
            put("url", url)
            if (title != null) put("title", title)
        })

    /** The first thing in a block of shared text that looks like a URL, or null. */
    fun urlIn(text: String): String? {
        val candidate = text.trim().split(Regex("\\s+")).firstOrNull { looksLikeUrl(it) } ?: return null
        return candidate.trimEnd('.', ',', ')', '"', '\'')
    }

    private fun looksLikeUrl(token: String): Boolean {
        val lower = token.lowercase()
        if (lower.startsWith("http://") || lower.startsWith("https://")) return true
        // A bare `example.com/x` is what most apps put in EXTRA_TEXT alongside a title.
        return !lower.contains(' ') &&
            lower.contains('.') &&
            !lower.contains('@') &&
            lower.substringAfterLast('.').isNotEmpty() &&
            Regex("^[a-z0-9.-]+\\.[a-z]{2,}(/.*)?$").matches(lower)
    }

    private fun schemeOf(url: String): String =
        runCatching { Uri.parse(url).scheme?.lowercase() }.getOrNull() ?: "none"

    private fun show(ctx: Context, url: String, title: String?) {
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        runCatching {
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL, "Links from your laptop", NotificationManager.IMPORTANCE_HIGH)
                    .apply { description = "A link sent from your laptop, ready to open here." }
            )
        }

        val id = nextId++
        val tappable = schemeOf(url) in TAPPABLE
        val builder = Notification.Builder(ctx, CHANNEL)
            .setContentTitle(title ?: "Link from your laptop")
            .setContentText(url)
            // The whole URL, because the interesting part of a long one is usually the end and a single
            // line elides exactly that.
            .setStyle(Notification.BigTextStyle().bigText(url))
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setAutoCancel(true)

        if (tappable) {
            val view = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            builder.setContentIntent(
                PendingIntent.getActivity(
                    ctx, id, view,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
                )
            )
        } else {
            Log.w(TAG, "scheme '${schemeOf(url)}' is not opened from a notification; copy only")
        }

        val copy = Intent(ctx, OrbitService::class.java)
            .setAction(OrbitService.ACTION_COPY_TEXT)
            .putExtra(OrbitService.EXTRA_TEXT, url)
        builder.addAction(
            Notification.Action.Builder(
                android.graphics.drawable.Icon.createWithResource(ctx, android.R.drawable.ic_menu_save),
                "Copy",
                PendingIntent.getForegroundService(
                    ctx, id, copy,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
                ),
            ).build()
        )

        runCatching { nm.notify(id, builder.build()) }
            .onFailure { Log.w(TAG, "could not show the link: ${it.message}") }
    }

    /** Put text on the phone's clipboard. Backs the `Copy` action above. */
    fun copyToClipboard(ctx: Context, text: String) {
        runCatching {
            android.os.Handler(android.os.Looper.getMainLooper()).post {
                ctx.getSystemService(ClipboardManager::class.java)
                    ?.setPrimaryClip(ClipData.newPlainText("Orbit", text))
                android.widget.Toast
                    .makeText(ctx, "Copied", android.widget.Toast.LENGTH_SHORT)
                    .show()
            }
        }.onFailure { Log.w(TAG, "could not copy: ${it.message}") }
    }
}
