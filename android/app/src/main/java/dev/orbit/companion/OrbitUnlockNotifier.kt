package dev.orbit.companion

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.util.Log
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Raising the "unlock the laptop?" card, and sending the answer back.
 *
 * ## Why a notification and not a window
 *
 * Orbit cannot draw over whatever you are looking at, and should not be able to. Measured on this
 * device (SM-A176B, Android 16): `SYSTEM_ALERT_WINDOW` is **rejected**, and `USE_FULL_SCREEN_INTENT` —
 * although declared — was restricted by Android 14 to apps whose core purpose is calling or alarms.
 *
 * So the card is a **high-priority notification**, which the system presents as a floating heads-up
 * card: the same physical shape as the Samsung device-pairing popup this was modelled on, with *Deny*
 * and *Unlock* on it. *Unlock* opens [OrbitUnlockPrompt], themed as a bottom sheet, which raises the
 * fingerprint prompt at once.
 *
 * The cost is one extra tap versus a system dialog. That is worth stating plainly rather than hiding,
 * because the alternative is worse: an app that could throw a modal window over your screen whenever a
 * *network peer* asked it to would be a bad thing to have installed. If the user grants "Display over
 * other apps" the sheet can be raised directly — [overlayHint] exists so the choice is offered rather
 * than made for them.
 *
 * ## The channel is deliberately loud
 *
 * `IMPORTANCE_HIGH`, unlike the laptop-playback channel next door. An unlock request has a 45-second
 * life and is worth nothing if it is noticed a minute later, so it needs to interrupt. The other side
 * of that bargain is that Orbit must not raise these when nobody asked — which is why the daemon rate
 * limits them, and why *Deny* is the first button.
 */
object OrbitUnlockNotifier {
    private const val TAG = "OrbitUnlock"
    private const val CHANNEL = "orbit-unlock"
    private const val NOTIFICATION_ID = 0x0B17

    /** The plugin id both ends agree on. Matches `daemon/src/plugin/unlock.rs`. */
    const val PLUGIN = "unlock"

    private fun ensureChannel(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        if (nm.getNotificationChannel(CHANNEL) != null) return
        nm.createNotificationChannel(
            NotificationChannel(
                CHANNEL,
                "Unlock requests",
                // High, and the class note says why: a request that expires in 45 seconds is worth
                // nothing if it is seen a minute later.
                NotificationManager.IMPORTANCE_HIGH,
            ).apply {
                description = "Asks whether to unlock your laptop with your fingerprint"
                setShowBadge(false)
            },
        )
    }

    /**
     * Show the card for one request.
     *
     * `host` is display only. It arrives from the laptop and is never trusted for anything — but it is
     * shown, because a prompt that does not say *what* is being unlocked cannot be judged. On a LAN
     * bound rather than a physical one, the user reading this line is a real part of the security
     * story; see `docs/UNLOCK_DESIGN.md`.
     */
    fun ask(ctx: Context, request: Long, nonceHex: String, host: String?) {
        ensureChannel(ctx)
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return

        val open = Intent(ctx, OrbitUnlockPrompt::class.java).apply {
            putExtra(OrbitUnlockPrompt.EXTRA_REQUEST, request)
            putExtra(OrbitUnlockPrompt.EXTRA_NONCE, nonceHex)
            putExtra(OrbitUnlockPrompt.EXTRA_HOST, host)
            // A fresh task each time: the sheet is a one-shot answer to one challenge, and reusing a
            // stale instance could answer the wrong request.
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK
        }
        // The request id is in the PendingIntent's request code as well as the extras, so two
        // overlapping requests cannot collapse into one PendingIntent and answer each other's
        // challenge. `FLAG_UPDATE_CURRENT` alone would do exactly that.
        val code = (request and 0xFFFF).toInt()
        val unlock = PendingIntent.getActivity(
            ctx, code, open,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val denyIntent = Intent(ctx, OrbitUnlockDenyReceiver::class.java).apply {
            putExtra(OrbitUnlockPrompt.EXTRA_REQUEST, request)
        }
        val deny = PendingIntent.getBroadcast(
            ctx, code or 0x10000, denyIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val who = host?.takeIf { it.isNotBlank() } ?: "Your laptop"
        nm.notify(
            NOTIFICATION_ID,
            Notification.Builder(ctx, CHANNEL)
                .setSmallIcon(android.R.drawable.ic_lock_idle_lock)
                .setContentTitle("Unlock $who?")
                .setContentText("A request to unlock arrived over your network")
                // **Tapping the card itself opens the sheet.** Without this, only the action button
                // worked — and the action buttons are hidden until the notification is expanded, so the
                // whole thing looked inert: tap, nothing, expand, then press Unlock. Reported exactly
                // that way. A card that asks a question has to answer to being tapped.
                .setContentIntent(unlock)
                // Asks the system to put this in front rather than in the shade. Android 14 restricts
                // full-screen intents to calling and alarm apps, so this is **best effort**: where it
                // is not permitted it degrades to an ordinary heads-up banner rather than failing, and
                // where it is, the sheet arrives without a tap at all.
                .setFullScreenIntent(unlock, true)
                // CALL, not MESSAGE. It is the category One UI treats as most interruptive, and this is
                // a time-boxed question rather than something to read later — the same reason the
                // channel is IMPORTANCE_HIGH.
                .setCategory(Notification.CATEGORY_CALL)
                // **No action buttons, deliberately.** They are what forced the card to render
                // expanded, and they became redundant the moment tapping the card itself worked: the
                // Unlock button did the same thing as the tap, and Deny did the same thing as swiping
                // it away. Two ways to say each thing, at the cost of a card twice the height.
                //
                // So the gestures carry it. Tap to unlock (`setContentIntent`), swipe to refuse
                // (`setDeleteIntent`) — which is what a person does to a notification they did not want
                // anyway, and it now tells the laptop at once instead of leaving it to time out.
                //
                // `setDeleteIntent` fires only on a *user* dismissal, not when the app cancels the
                // notification itself, so answering does not also send a refusal.
                .setDeleteIntent(deny)
                .setAutoCancel(true)
                // **Its own group, so Android does not bundle it away.** Observed on the real phone:
                // with no group set, this landed inside `g:Aggregate_NormalNotificationSection` —
                // Android auto-groups an app's notifications once there are several, and Orbit already
                // posts a foreground-service one — so instead of a floating card it was collapsed
                // inside a summary that had even inherited `ONGOING_EVENT` from its neighbour. The card
                // existed and was simply not in front of anyone. A notification with an explicit group
                // is exempt from auto-grouping.
                .setGroup("orbit-unlock-request")
                // Not part of a summary, and not ongoing: this is a question with a 45-second life, not
                // a status. Ongoing would also stop it being swipeable, which is the wrong bargain for
                // something the user should be able to dismiss without answering.
                .setGroupSummary(false)
                .setOngoing(false)
                // Heads-up needs a priority as well as a high-importance channel on some OEM builds,
                // and One UI is one of them. Deprecated on modern Android, harmless where ignored.
                .setPriority(Notification.PRIORITY_MAX)
                // Times out on its own at roughly the challenge's life, so a card cannot outlive the
                // thing it is asking about and invite a tap that can only fail.
                .setTimeoutAfter(45_000)
                .build(),
        )
    }

    fun dismiss(ctx: Context) {
        ctx.getSystemService(NotificationManager::class.java)?.cancel(NOTIFICATION_ID)
    }

    /**
     * Send the outcome to the laptop.
     *
     * `offer`, not `send`: every caller is on the main thread inside an activity callback, and
     * suspending the main thread to wait for buffer space would be the wrong trade for one small
     * message. A dropped offer is logged — the laptop's own timeout is the backstop, which is why it
     * has one.
     */
    fun deliver(ctx: Context, request: Long, ok: Boolean, why: String?, signature: String?) {
        dismiss(ctx)
        // The daemon's vocabulary, not one of our own: `signed` with a `signature`, or `denied` with a
        // `reason`. It matches on `op` and ignores anything it does not recognise, so an invented
        // envelope is silently dropped — which is precisely how the first three attempts at this
        // boundary failed today. `OrbitUnlockWireTest` pins these names against the Rust side.
        val body: JsonObject = buildJsonObject {
            put("id", request)
            if (ok && signature != null) {
                put("op", "signed")
                put("signature", signature)
            } else {
                put("op", "denied")
                put("reason", why ?: OrbitUnlockPrompt.WHY_DENIED)
            }
            // Told separately as well as in the reason, because the laptop reads it off either a reply
            // or a standalone packet — the phone only discovers an invalidated key when it tries to
            // sign, so it cannot be reported in advance.
            if (why == OrbitUnlockPrompt.WHY_NO_KEY) put("invalidated", true)
        }
        if (!OrbitBus.offer(PLUGIN, body)) {
            Log.w(TAG, "could not queue the unlock result; the laptop will time out")
        }
    }

    /**
     * Whether the sheet could be raised without a tap, and what it would take.
     *
     * Reported rather than acted on. Asking for "Display over other apps" is a large permission for a
     * small convenience, and it is the user's call whether one extra tap is worse than granting an app
     * the ability to cover their screen.
     */
    fun overlayHint(ctx: Context): String? =
        if (android.provider.Settings.canDrawOverlays(ctx)) null
        else "Grant \"Display over other apps\" to skip the notification tap and go straight to the fingerprint."
}
