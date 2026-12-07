package dev.orbit.companion

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.util.Log
import android.widget.Toast

/**
 * The one-tap "send this text to the laptop" entry point.
 *
 * Two routes into the same send, because only the source of the text differs:
 *
 *  * **`ACTION_PROCESS_TEXT`** — the selection toolbar in every app that has selectable
 *    text. The selection arrives in the intent, so this path never touches the clipboard
 *    and `ClipboardService` has nothing to refuse. It is the only phone→laptop route with
 *    no failure mode of its own.
 *  * **[ACTION_SEND_CLIP]** — the "Send clipboard" action on Orbit's ongoing notification,
 *    for text already copied somewhere it cannot be reselected. This one does read the
 *    clipboard, so it has to wait for input focus; see below.
 *
 * ## Why the clipboard read is in onWindowFocusChanged and not onCreate
 *
 * [ShareActivity] finishes inside `onCreate`, and copying that shape here is precisely the
 * bug that was measured on 2026-08-21: a read issued before the window has input focus is
 * refused, because `ClipboardService` gates on WindowManager's focused uid and focus is
 * granted after both `onCreate` and `onResume`. `onWindowFocusChanged(true)` is the first
 * callback where the read is permitted. [OrbitClipboard] has the measurement.
 *
 * That is also why a notification action can work at all from inside another app: tapping
 * it launches an activity, the activity takes focus, and the read becomes legal for the
 * moment it is on screen. A service could not do this at any price.
 *
 * ## Translucent, and gone again
 *
 * There is no layout and no content view. The window exists only to be the focused one for
 * the few milliseconds the read takes, so a theme with any visible chrome would flash a
 * blank screen over whatever the user was reading. `noHistory` and `excludeFromRecents`
 * are in the manifest for the same reason they are on [ShareActivity].
 *
 * ## exported=true, and what that does and does not allow
 *
 * `ACTION_PROCESS_TEXT` is launched by the platform's selection toolbar on behalf of
 * another app, so this activity has to be exported — a non-exported one simply never
 * appears in the toolbar. That does mean another app on the phone could raise
 * [ACTION_SEND_CLIP] and cause a clipboard send it did not initiate. The blast radius is
 * that the text reaches the user's own paired laptop and nowhere else, and the app doing
 * it would have to be installed already; weighed against losing the toolbar entry, which
 * is the best route of the three, that is the right trade.
 */
class ClipSendActivity : Activity() {

    companion object {
        private const val TAG = "OrbitClipSend"

        /** Read the clipboard and send it. Raised by the ongoing notification's action. */
        const val ACTION_SEND_CLIP = "dev.orbit.companion.SEND_CLIP"
    }

    /**
     * Set the moment we act.
     *
     * `onWindowFocusChanged` fires again with `false` as we finish, and on a rotation or a
     * shade re-open it can fire with `true` more than once. Without this the same clip
     * would be offered twice — the second offer is caught by `lastSeen` and reported as
     * `Unchanged`, so the visible symptom is a toast contradicting the first one rather
     * than a duplicate on the laptop.
     */
    private var acted = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // The PROCESS_TEXT route carries its text in the intent, needs no focus, and so can
        // finish before a window is ever shown.
        val selected = intent?.takeIf { it.action == Intent.ACTION_PROCESS_TEXT }
            ?.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT)
            ?.toString()
            ?.takeIf { it.isNotBlank() }
        if (selected != null) {
            acted = true
            forwardSelection(selected)
            finish()
            return
        }

        if (intent?.action != ACTION_SEND_CLIP) {
            // Includes a PROCESS_TEXT intent with an empty selection, which some apps send for
            // a zero-length selection rather than not offering the toolbar at all.
            Log.w(TAG, "nothing to send: action=${intent?.action}")
            finish()
            return
        }

        // Behind a lock screen there is no focus to wait for, and waiting is worse than
        // refusing. Measured 2026-08-21 on this phone: launched with the screen off, this
        // activity was created, never resumed, and sat in the task list as
        // `mLastPausedActivity` holding its intent — so the read would have fired whenever the
        // phone was next unlocked and sent a clip the user asked for minutes or hours earlier.
        // A send that arrives long after the tap, for whatever happens to be on the clipboard
        // by then, is the wrong thing to do with someone's clipboard.
        //
        // This does not break the tap-from-the-lock-screen flow: a secure keyguard makes the
        // user authenticate *before* it delivers a notification's PendingIntent, so by the time
        // this runs for a real tap the keyguard is already gone.
        val keyguard = getSystemService(android.app.KeyguardManager::class.java)
        if (keyguard?.isKeyguardLocked == true) {
            Log.i(TAG, "not reading the clipboard: the lock screen is up, so we can never hold focus")
            finish()
            return
        }
        // Otherwise fall through and wait for focus. Reading here would be refused.
    }

    /**
     * Give up rather than linger, if we were stopped without ever holding focus.
     *
     * The keyguard check in `onCreate` covers the case that was actually measured, but any
     * other route to "created, never focused" — a launch straight into a split-screen slot the
     * user never touched, an OEM launcher that pauses us immediately — would leave the same
     * stale send armed. `noHistory` in the manifest only finishes an activity that *became*
     * visible, so it is not the guard it looks like.
     */
    override fun onStop() {
        super.onStop()
        if (!acted) {
            Log.d(TAG, "stopped before ever holding focus; nothing sent")
            finish()
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (acted || !hasFocus) return
        acted = true

        val outcome = OrbitClipboard.capture(applicationContext, haveWindowFocus = true)
        if (outcome == OrbitClipboard.Capture.Refused) {
            // Should be unreachable: we are in the focus callback, so the platform's own
            // condition is met. Logged loudly rather than folded into "empty" so that if some
            // OEM build refuses anyway, there is a line saying which of the two it was.
            Log.w(TAG, "refused even with window focus")
        }
        toast(OrbitClipboard.message(outcome))
        finish()
    }

    /**
     * Hand a toolbar selection to [OrbitService].
     *
     * Deliberately the same `ACTION_SEND_TEXT` that [ShareActivity] uses rather than a
     * direct [OrbitBus] offer: that path already decides whether text is a link for the
     * links plugin or clipboard text, and a second copy of that rule would be one to keep
     * in step. It also means this works from a cold process, where the bus has no
     * collector yet and an offer would be dropped on the floor.
     */
    private fun forwardSelection(text: String) {
        val forward = Intent(this, OrbitService::class.java).apply {
            action = OrbitService.ACTION_SEND_TEXT
            putExtra(OrbitService.EXTRA_TEXT, text)
        }
        try {
            // startForegroundService for the reason ShareActivity gives: the process is very
            // likely cold, and a background start is blocked outright on API 26+.
            startForegroundService(forward)
        } catch (e: Exception) {
            Log.w(TAG, "could not hand the selection to OrbitService: ${e.message}")
            toast("Orbit could not start: ${e.message}")
        }
    }

    private fun toast(text: String) =
        Toast.makeText(applicationContext, text, Toast.LENGTH_SHORT).show()
}
