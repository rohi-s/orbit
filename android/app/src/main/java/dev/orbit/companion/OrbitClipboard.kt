package dev.orbit.companion

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/**
 * Clipboard, phone side.
 *
 * ## Laptop to phone is unrestricted; phone to laptop needs *window* focus
 *
 * Writing has no restriction, so [onPacket] always works.
 *
 * Reading is gated. AOSP's `ClipboardService.clipboardAccessAllowed` lets
 * `getPrimaryClip()` through only for a uid WindowManager reports as focused, the default
 * IME, the content-capture service or the augmented-autofill service. Anything else gets a
 * `null` clip and one line in logcat: `Denying clipboard access to <pkg>, application is
 * not in focus nor is it a system service`. There is no permission to ask for —
 * `READ_CLIPBOARD_IN_BACKGROUND` is signature-level.
 *
 * ### The bug this class had, measured
 *
 * The capture used to run from `MainActivity`'s `ON_RESUME`, and it never once succeeded.
 * Measured on this phone (SM-A035F, API 33) on 2026-08-21: three consecutive
 * home-then-reopen cycles, and every one logged `Denying clipboard access to
 * dev.orbit.companion` — at 05:17:30.360, 05:17:48.145 and 05:17:54.544 — while
 * `dumpsys window` in the same breath reported `mCurrentFocus=dev.orbit.companion/
 * .MainActivity`. The activity *was* the focused one; it just was not yet, at `onResume`.
 * Input focus is handed over after resume, so `isUidFocused` is still false when a read
 * fired from that callback lands.
 *
 * `onWindowFocusChanged(true)` is the moment that is actually permitted. That is why
 * [capture] takes the caller's focus state as a parameter instead of inferring it: the
 * whole failure was a caller believing it had focus when it did not.
 *
 * ### What is genuinely impossible, not merely unimplemented
 *
 * A background listener. `addPrimaryClipChangedListener` does still fire, but the read
 * inside it is refused, so it would deliver nothing but empty strings — which is worse
 * than not having it. The only two ways to read without being on screen are to *be* the
 * keyboard, or to hold `SYSTEM_ALERT_WINDOW` and put up a focusable overlay that steals
 * input focus from whatever the user is in. A copy is almost always followed by a paste,
 * so the overlay would interrupt the very action that produced the clip, and neither
 * route works at all with the screen off. Both were rejected deliberately.
 *
 * So phone to laptop is **one tap**, never automatic, by three routes:
 *
 *  * [ClipSendActivity] via `ACTION_PROCESS_TEXT` — select text in any app, tap
 *    "Send to laptop" in the selection toolbar. The text rides in the intent, so no
 *    clipboard read happens and there is nothing for `ClipboardService` to refuse. The
 *    best of the three, and the only one that cannot fail for permission reasons.
 *  * The **Send clipboard** action on Orbit's ongoing notification, which starts that same
 *    activity: a notification's `PendingIntent` is an explicit exemption from the
 *    background-activity-launch rules, so it works from inside any other app.
 *  * Opening Orbit, which now captures on window focus rather than on resume.
 */
object OrbitClipboard {

    private const val TAG = "OrbitClip"
    const val PLUGIN = "clipboard"

    /** Guard against echoing back exactly what the laptop just sent us. */
    @Volatile private var lastSeen: String? = null

    /**
     * What one read attempt did, so a caller can tell the user the truth rather than a
     * cheerful guess.
     *
     * [Refused] and [Empty] are told apart by the caller's window-focus state and nothing
     * else. A refused read and a genuinely empty clipboard both come back as a `null`
     * clip, and `hasPrimaryClip()` and `getPrimaryClipDescription()` are behind the same
     * check, so no API distinguishes them.
     */
    sealed interface Capture {
        data class Sent(val chars: Int) : Capture
        /** The platform refused: we did not hold input focus. */
        data object Refused : Capture
        data object Empty : Capture
        /** Already sent once, or it is exactly what the laptop just sent us. */
        data object Unchanged : Capture
        /** Read fine, but the outbound buffer was full. */
        data object NotQueued : Capture
        /**
         * Read fine, but there was no link to send it over, so it was deliberately not
         * remembered and the next attempt will send it.
         */
        data object NoLink : Capture
    }

    /**
     * Why phone-to-laptop capture is one tap and not automatic, in words the laptop can
     * show verbatim.
     *
     * Sent over the link by [announceLimits] rather than being duplicated on the laptop:
     * the version number and the routes that exist are both facts the phone knows and the
     * daemon would only be guessing at.
     *
     * Returns null on API < 29, where background reads genuinely did work.
     */
    fun captureLimitation(): String? =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            "Android " + Build.VERSION.RELEASE + " only lets the app holding input focus " +
                "or the keyboard read the clipboard, so Orbit cannot capture copies made " +
                "in other apps by itself. One tap sends them: select the text and tap " +
                "\"Send to laptop\" in the selection toolbar, or tap \"Send clipboard\" on " +
                "Orbit's notification. Copies made on the laptop still reach the phone " +
                "with no tap at all."
        } else {
            null
        }

    /**
     * Tell the laptop the above, once per session.
     *
     * Called from [OrbitService] on connect. Suspending and using [OrbitBus.send] rather
     * than `offer`: this is one small packet per session and it is the only thing that
     * stops the laptop presenting a half-working feature with no explanation.
     */
    suspend fun announceLimits() {
        val note = captureLimitation() ?: return
        OrbitBus.send(PLUGIN, buildJsonObject {
            put("op", "limits")
            put("note", note)
            put("sdk", Build.VERSION.SDK_INT)
        })
    }

    /**
     * One line a user can read, for each outcome of [capture].
     *
     * Lives here rather than at each call site so the two buttons that send the clipboard —
     * the notification action and the one in Orbit's own screen — cannot drift into saying
     * different things about the same result.
     *
     * [Capture.Sent] can say "sent" flatly because [capture] resolves the link question
     * itself and returns [Capture.NoLink] instead. Reporting "sent" for text that went
     * nowhere is the kind of lie that made this feature look broken to begin with.
     */
    fun message(outcome: Capture): String = when (outcome) {
        is Capture.Sent -> "Clipboard sent to the laptop"
        Capture.NoLink -> "Laptop not connected — nothing sent"
        Capture.Unchanged -> "Already sent that"
        Capture.Empty -> "The clipboard is empty"
        Capture.NotQueued -> "Orbit is busy — try that again"
        Capture.Refused -> "Android would not let Orbit read the clipboard"
    }

    /** Inbound `op:"text"` from the laptop. Runs on the reader thread. */
    fun onPacket(ctx: Context, body: JsonObject) {
        val op = body["op"]?.jsonPrimitive?.contentOrNullSafe() ?: "text"
        if (op != "text") {
            Log.d(TAG, "ignoring op '$op'")
            return
        }
        val text = body["text"]?.jsonPrimitive?.contentOrNullSafe() ?: return
        if (text.isEmpty()) return
        // Optional, and absent from an older laptop. Android carries HTML natively on a ClipData item, so
        // unlike Wayland there is nothing to work around here.
        val html = body["html"]?.jsonPrimitive?.contentOrNullSafe()?.takeIf { it.isNotBlank() }

        // ClipboardManager must be touched from the main thread: setPrimaryClip from a
        // background thread throws on some OEM builds rather than failing quietly, and this
        // arrives on OrbitLink's reader thread.
        Handler(Looper.getMainLooper()).post {
            try {
                val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                lastSeen = text
                // `newHtmlText` carries both flavours on one item, so a rich target pastes formatting and
                // a plain one pastes the text. `newPlainText` when there is no HTML, rather than passing an
                // empty string — an item claiming to be HTML with none is worse than a plain item.
                cm.setPrimaryClip(
                    if (html != null) ClipData.newHtmlText("Orbit", text, html)
                    else ClipData.newPlainText("Orbit", text)
                )
                Log.i(
                    TAG,
                    "clipboard set from laptop (${text.length} chars" +
                        (if (html != null) ", ${html.length} of html" else "") + ")",
                )
            } catch (e: Exception) {
                Log.w(TAG, "could not set the clipboard: ${e.message}")
            }
        }
    }

    /**
     * Read the clipboard and send it, if it is new.
     *
     * [haveWindowFocus] must come from `onWindowFocusChanged` or `hasWindowFocus()`, not
     * from a lifecycle callback. Passing `true` from `onResume` is exactly the bug
     * described in this class's note: the read is refused and the only trace is a logcat
     * line from `ClipboardService`, so it looks like an empty clipboard rather than a
     * denial. The flag is not used to skip the read — it is used to *name* a refusal
     * correctly when it happens, because nothing in the API will.
     */
    fun capture(ctx: Context, haveWindowFocus: Boolean): Capture {
        val clip = try {
            val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
            cm.primaryClip
        } catch (e: Exception) {
            Log.d(TAG, "clipboard read threw: ${e.message}")
            null
        }
        val item = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)
        val text = item?.coerceToText(ctx)?.toString()
        if (text.isNullOrEmpty()) {
            return if (haveWindowFocus) {
                Log.d(TAG, "nothing on the clipboard")
                Capture.Empty
            } else {
                Log.i(TAG, "clipboard read refused: no input focus")
                Capture.Refused
            }
        }
        if (text == lastSeen) return Capture.Unchanged
        // The HTML flavour, when the app that copied provided one. Read from the same item as the
        // text so the two cannot come from different clips.
        val html = item.htmlText?.takeIf { it.isNotBlank() }

        // `offer`, not `send`: every caller is on the main thread inside a window callback, which
        // is not a coroutine, and suspending the main thread to wait for buffer space would be the
        // wrong trade for one clipboard entry. A dropped offer is reported back rather than
        // swallowed, so the caller can say so.
        val queued = OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "text")
            put("text", text)
            if (html != null) put("html", html)
            put("at", System.currentTimeMillis())
        })
        if (!queued) {
            Log.d(TAG, "clipboard capture dropped: outbound buffer full")
            return Capture.NotQueued
        }
        // A successful `offer` is not a successful send. OrbitService always collects the bus, so
        // `tryEmit` returns true even with the link down — and its collector then drops the
        // message, by design and with a comment saying so. Remembering the text here would
        // therefore mark as sent something that never left the phone, and every later attempt
        // would answer "already sent that". So `lastSeen` is set only once there is a link to
        // have sent it over, which is also what makes retrying worth offering.
        if (!OrbitBus.linkUp.value) {
            Log.i(TAG, "read ${text.length} chars but the link is down; not remembered, so a retry still works")
            return Capture.NoLink
        }
        // Only now. Setting it any earlier would make a drop permanent: the retry on the next tap
        // would see `lastSeen` and report Unchanged for text that never left.
        lastSeen = text
        Log.i(TAG, "captured ${text.length} chars with window focus")
        return Capture.Sent(text.length)
    }
}

/**
 * `JsonPrimitive.content` throws for JSON null rather than returning null, which is the
 * opposite of what every call site here wants.
 */
private fun kotlinx.serialization.json.JsonPrimitive.contentOrNullSafe(): String? =
    runCatching { if (this is kotlinx.serialization.json.JsonNull) null else content }.getOrNull()
