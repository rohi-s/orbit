package dev.orbit.companion

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings

/**
 * What each Phase 3 feature needs from the user, and exactly where to go to give it.
 *
 * This exists as its own type because "not working" and "not permitted yet" are the same
 * observation from the outside, and §3.2 requires the difference to be visible: a feature
 * that cannot run must say why. The `fix` strings are deliberately literal navigation
 * paths rather than encouragement — the whole cost of a special-access grant is finding
 * the screen, and Android buries notification access four levels deep.
 *
 * `TASKS.md` §0 collects taps that need a human so they can be batched; this is the phone
 * side of that list, generated from the live state rather than written down and left to
 * rot.
 */
object OrbitGrants {

    data class Row(
        val feature: String,
        val granted: Boolean,
        /** Empty when [granted]. Otherwise the literal path to fix it. */
        val fix: String,
        /** An intent that lands on the right screen, when one exists. */
        val intent: Intent? = null,
        /** True when this can never be granted on this device — a fact, not a to-do. */
        val impossible: Boolean = false,
    )

    /**
     * The Android 13 trap, spelled out because it costs an hour if you do not know it.
     *
     * A sideloaded app's entry in the notification-access list is greyed out and cannot be
     * toggled at all until "Allow restricted settings" is enabled from the app's own info
     * page. Nothing on the notification-access screen says so; the switch simply does not
     * respond, which reads as a broken app rather than a policy.
     */
    private const val RESTRICTED_NOTE =
        "Android 13 greys this out for sideloaded apps until you allow it: " +
            "App info > (3-dot menu) > Allow restricted settings. Do that first, " +
            "or the switch will not respond."

    private const val LISTENER_PATH =
        "Settings > Notifications > Special access > Notification access > Orbit"

    fun rows(ctx: Context): List<Row> {
        val listener = OrbitNotificationListener.isGranted(ctx)
        val out = mutableListOf<Row>()

        out += Row(
            feature = "Notification sync",
            granted = listener,
            fix = if (listener) "" else "$LISTENER_PATH\n\n$RESTRICTED_NOTE",
            intent = Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS),
        )

        out += Row(
            feature = "Media control",
            granted = listener,
            // Same grant, and worth saying so: a user who has already granted notification
            // access should not go looking for a separate media permission that does not
            // exist, and one who has not should know they get both from one tap.
            fix = if (listener) "" else
                "Same grant as notification sync - MediaSessionManager.getActiveSessions() " +
                    "is gated on notification-listener access. Granting it above enables both.",
            intent = Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS),
        )

        out += Row(
            feature = "File transfer",
            granted = OrbitFileTransfer.receiveSupported,
            fix = if (OrbitFileTransfer.receiveSupported) "" else
                "Receiving needs MediaStore.Downloads, added in Android 10 (API 29). " +
                    "This device is API ${Build.VERSION.SDK_INT}. Sending still works.",
            impossible = !OrbitFileTransfer.receiveSupported,
        )

        val canPost = Build.VERSION.SDK_INT < 33 ||
            ctx.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED
        out += Row(
            feature = "Foreground service notice",
            granted = canPost,
            fix = if (canPost) "" else
                "Tap Grant below. Without it the ongoing notification is hidden, and a " +
                    "data-sync foreground service with no visible notice is one Android " +
                    "may stop without warning.",
        )

        // No grant of any kind. Listed because it is the one thing a reader of this screen
        // will otherwise assume is missing, and because a stated zero that was actually
        // measured is the point of §4.2.
        out += Row(
            feature = "Cost reporting",
            granted = true,
            fix = "",
        )

        return out
    }

    /** Where to go to stop the system dozing the link. No permission is requested. */
    fun batteryOptimisationIntent(): Intent =
        // The *settings list*, not ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS: the direct
        // request needs the REQUEST_IGNORE_BATTERY_OPTIMIZATIONS permission, and adding a
        // permission to save one tap is not a trade this app makes.
        Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
}
