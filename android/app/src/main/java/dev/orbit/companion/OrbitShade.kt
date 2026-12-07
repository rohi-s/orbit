package dev.orbit.companion

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.RemoteInput
import android.content.Context
import android.content.Intent
import android.graphics.drawable.Icon
import android.util.Log

/**
 * Orbit's **one** persistent notification, and everything the app itself puts in the shade.
 *
 * ## Why one
 *
 * *"there are too many elements right now."* Orbit used to post three separate ongoing notifications
 * of its own before a single note existed: the foreground-service status line, a blank "New note"
 * prompt, and a "Laptop commands" launcher. Three from one app is also enough for Android's own
 * ranker to auto-**group** them, so the shade actually showed *four* Orbit rows — the group summary
 * was the fourth, and it carried no information at all. Measured on the real handset with
 * `dumpsys notification`: five records for `dev.orbit.companion`, of which exactly one was a note the
 * user had written.
 *
 * They are all folded into this one. Per-note notifications are deliberately **not** folded in — see
 * [OrbitNotes], where a sticky note *being* a notification is the design.
 *
 * ## The three-action ceiling is luck, and the next button breaks it
 *
 * Android renders at most three actions in the collapsed view, and the brief asked for exactly three:
 * add note, lock laptop (the laptop's first offered command), send clipboard. That is a coincidence,
 * not headroom. **A fourth control cannot be added here** — it would either silently never render or
 * push one of these three off. When that day comes the answer is not a fourth `addAction`; it is
 * either a `RemoteViews` custom layout (which means owning the light/dark theming and One UI's
 * padding by hand) or accepting that the shade is not the surface and putting it in the quick-action
 * grid (backlog #18), which is where the *rest* of the laptop's commands already had to go.
 *
 * ## Why the service owns it
 *
 * [OrbitService] is a foreground service, so Android requires a visible notification for as long as
 * the link is up, and losing it kills the link. That makes the service notification the one that has
 * to survive, so consolidation means moving the others *into* it rather than picking a new host.
 * [refresh] is therefore a no-op when the service is down: posting id 1 with no service behind it
 * would leave a dismissable stray that nothing ever updates.
 */
object OrbitShade {

    private const val TAG = "OrbitShade"

    /** Both fixed by [OrbitService]'s `startForeground`; they are the same notification. */
    const val CHANNEL = "orbit-status"
    const val NOTIF_ID = 1

    /**
     * Ids this used to post separately, cancelled once so a consolidated build does not inherit the
     * clutter it exists to remove.
     *
     * Needed because both were `setOngoing(true)`: an ongoing notification is not dismissable by
     * swipe, so on an in-place upgrade the old rows would simply sit there for ever with no code left
     * to touch them. `4999` was `OrbitNotes`' "New note" prompt, `43` the `OrbitCommands` launcher.
     */
    private val RETIRED_IDS = intArrayOf(4999, 43)

    /**
     * Channels retired with them.
     *
     * A channel outlives the code that created it: `orbit-commands` was still registered after the
     * launcher notification stopped existing, so the app's notification settings listed a "Laptop
     * commands" category with nothing behind it and a switch that did nothing. That is the same
     * clutter complaint one screen further in, so it is deleted rather than left. `orbit-notes` is
     * **not** here — the per-note notifications still use it.
     */
    private val RETIRED_CHANNELS = arrayOf("orbit-commands")

    /**
     * The link, as a traffic light.
     *
     * Colours are copied from `ui/Theme.kt` (`connected`, `warning`, `urgent`) rather than re-picked,
     * for the reason that file states: the phone and the laptop are one product, and a green that
     * means "connected" in one place must be the same green everywhere. Kept as plain ARGB ints
     * because a `Notification` wants an int and this file must not drag Compose into a service.
     *
     * [WORKING] has no counterpart in the home screen's status rings, and that is not an
     * inconsistency: a ring is drawn from a `Boolean` and cannot show a transition, whereas the
     * status line is already saying "Connecting to…" and would otherwise be red while succeeding.
     */
    enum class LinkLight(val argb: Int) {
        /** Green. A session is open. */
        UP(0xFF3FB950.toInt()),

        /** Amber. A connect or reconnect is in flight — not yet a link, not yet a failure. */
        WORKING(0xFFD29922.toInt()),

        /** Red. No link, and nothing in flight. */
        DOWN(0xFFFF7B72.toInt()),
    }

    /**
     * The status colour, faded toward the shade's own dark ground.
     *
     * *"i dont mind them being colored, but its too bright… it should depict the status color, but faded
     * out."* The obvious reading of that is alpha, and alpha does not work here: the system paints a
     * colorized card itself and takes the notification colour as opaque, so an alpha channel is
     * discarded and the card comes back at full strength.
     *
     * Blending does work, and gives the same result by a different route — mixing the hue toward the
     * dark grey the shade already uses produces a muted card of the right colour rather than a
     * translucent one over an unknown background. It is also more predictable: a translucent card would
     * take its final colour from whatever wallpaper or skin sat behind it, which is not a thing this can
     * know.
     *
     * [MUTE] is how much of the dark ground to mix in. 0.62 is the requested "about 60 percent", and it
     * keeps the three lights clearly distinguishable from each other — the point of a traffic light is
     * that you can tell which one it is, and past roughly 0.75 the amber and the red converge.
     */
    private fun muted(argb: Int): Int {
        fun mix(channel: Int, ground: Int) =
            (channel * (1f - MUTE) + ground * MUTE).toInt().coerceIn(0, 255)
        val r = mix((argb shr 16) and 0xFF, (GROUND shr 16) and 0xFF)
        val g = mix((argb shr 8) and 0xFF, (GROUND shr 8) and 0xFF)
        val b = mix(argb and 0xFF, GROUND and 0xFF)
        // Opaque on purpose: see above. The alpha byte is the one part of this the system will not read.
        return (0xFF shl 24) or (r shl 16) or (g shl 8) or b
    }

    /** Fraction of the dark ground mixed into the status colour. */
    private const val MUTE = 0.62f

    /**
     * The colour mixed toward: the shade's own card grey rather than pure black.
     *
     * Black would darken the hue but also flatten it — a card mixed to black at 62% reads as "dark" more
     * than as "green". `#1C1C20` is close to what both the app's own surface and One UI's notification
     * ground use, so the result sits on the shade rather than punching a hole in it.
     */
    private const val GROUND = 0x1C1C20

    @Volatile
    private var status: String = "Looking for laptop…"

    @Volatile
    private var light: LinkLight = LinkLight.DOWN

    fun channel(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        // LOW so it does not buzz: Android requires this notification, the user did not ask for it,
        // and it now carries controls rather than news.
        val ch = NotificationChannel(CHANNEL, "Orbit status", NotificationManager.IMPORTANCE_LOW)
        ch.setShowBadge(false)
        runCatching { nm.createNotificationChannel(ch) }
    }

    /**
     * Build the one notification, remembering the state so [refresh] can rebuild it later.
     *
     * Called by `startForeground` and by every status change.
     */
    fun build(ctx: Context, status: String, light: LinkLight): Notification {
        this.status = status
        this.light = light

        val builder = Notification.Builder(ctx, CHANNEL)
            .setContentTitle("Orbit")
            .setContentText(shadeSummary(status, OrbitNotes.count(ctx)))
            .setSmallIcon(android.R.drawable.stat_sys_data_bluetooth)
            .setOngoing(true)
            // Silent on every rebuild. This notification is now re-posted for a note count changing
            // and for the laptop's command list arriving, not only for a connect, so without this a
            // reconnect storm would be audible.
            .setOnlyAlertOnce(true)
            .setColor(muted(light.argb))
            // Colorized is honoured for foreground-service notifications, which this is. Where a skin
            // ignores it — One UI is entitled to — `setColor` still tints the small icon and the app
            // name, so the traffic light survives in a weaker form rather than disappearing.
            .setColorized(true)
            .setContentIntent(openApp(ctx))

        // Order is the brief's order, and it is also the useful one: the two that work with the laptop
        // asleep sit at the ends.
        builder.addAction(addNoteAction(ctx))
        laptopCommandAction(ctx)?.let { builder.addAction(it) }
        builder.addAction(sendClipboardAction(ctx))

        return builder.build()
    }

    /**
     * Re-post the one notification with whatever state was last built, plus whatever
     * [OrbitNotes]/[OrbitCommands] now say.
     *
     * This is how the other features update a notification they do not own. Safe from any thread and
     * from any component in the process.
     */
    fun refresh(ctx: Context) {
        // Nothing to update if the service is not in the foreground, and posting anyway would create
        // an orphan. The service posts a fresh one the moment it starts.
        if (!OrbitService.isRunning) return
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        runCatching { nm.notify(NOTIF_ID, build(ctx, status, light)) }
            .onFailure { Log.w(TAG, "could not refresh the Orbit notification: ${it.message}") }
    }

    /** Clear the notifications and channels this consolidated. Called once, on service start. */
    fun retireOldNotifications(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        for (id in RETIRED_IDS) runCatching { nm.cancel(id) }
        for (ch in RETIRED_CHANNELS) runCatching { nm.deleteNotificationChannel(ch) }
    }

    // -----------------------------------------------------------------------
    // The three actions
    // -----------------------------------------------------------------------

    /**
     * Add a note, by typing into the shade.
     *
     * This is the whole of the retired "New note" notification: the same `RemoteInput`, the same key,
     * the same handler. A reply with no `EXTRA_NOTE_ID` is what [OrbitNotes.onReply] already reads as
     * "create one", so nothing about notes changed here — only where the field lives.
     */
    private fun addNoteAction(ctx: Context): Notification.Action {
        val reply = RemoteInput.Builder(OrbitNotes.KEY_REPLY).setLabel("Write a note").build()
        val pending = PendingIntent.getForegroundService(
            ctx,
            REQ_ADD_NOTE,
            Intent(ctx, OrbitService::class.java).setAction(OrbitService.ACTION_NOTE_REPLY),
            // Mutable, because RemoteInput writes the typed text into it. Immutable here delivers a
            // silently empty reply — the trap already recorded in OrbitNotes.
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE,
        )
        return Notification.Action.Builder(
            Icon.createWithResource(ctx, android.R.drawable.ic_menu_add),
            "Add note",
            pending,
        ).addRemoteInput(reply).build()
    }

    /**
     * The laptop's **first** offered command — "Lock the screen" as configured today.
     *
     * Only the first, and that is a real loss against the retired launcher, which showed three. It is
     * the right trade at three total slots: the launcher's own comment already noted that the order of
     * `commands.json` decides which commands get buttons, and backlog item 2 already concluded that a
     * one-entry command list belongs in the quick-action grid rather than owning a notification of its
     * own. The label is the laptop's own name for it, so this stays correct if the user reorders the
     * file — nothing here hardcodes "lock".
     *
     * Null when the laptop has offered nothing yet (no link since boot), which is why the action list
     * is assembled conditionally rather than sized in advance.
     */
    private fun laptopCommandAction(ctx: Context): Notification.Action? {
        val (id, name) = OrbitCommands.buttonCommand() ?: return null
        val pending = PendingIntent.getForegroundService(
            ctx,
            // Keyed on the command id, not on a constant: sharing one request code across commands is
            // how every button ends up running whichever was registered last.
            id.hashCode(),
            Intent(ctx, OrbitService::class.java)
                .setAction(OrbitService.ACTION_RUN_COMMAND)
                .putExtra(OrbitService.EXTRA_COMMAND_ID, id),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Action.Builder(
            Icon.createWithResource(ctx, android.R.drawable.ic_lock_lock),
            name,
            pending,
        ).build()
    }

    /**
     * "Send clipboard": the phone→laptop direction, one tap.
     *
     * It has to be an *activity* PendingIntent, not a service one. A clipboard read is refused unless
     * WindowManager reports our uid as focused, and a service never holds focus — so
     * [ClipSendActivity] exists to be the focused window for the few milliseconds the read takes.
     * Tapping a notification action is also an explicit exemption from the background-activity-launch
     * restrictions, which is what makes this work from inside whatever app the user copied from.
     *
     * FLAG_IMMUTABLE because nothing about this intent should be fillable in by the sender, and API 31
     * requires one of the two mutability flags outright.
     */
    private fun sendClipboardAction(ctx: Context): Notification.Action {
        val pending = PendingIntent.getActivity(
            ctx,
            REQ_SEND_CLIP,
            Intent(ctx, ClipSendActivity::class.java)
                .setAction(ClipSendActivity.ACTION_SEND_CLIP)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Action.Builder(
            Icon.createWithResource(ctx, android.R.drawable.ic_menu_upload),
            "Send clipboard",
            pending,
        ).build()
    }

    /**
     * Tapping the body opens the app.
     *
     * New with the consolidation, and it is the compensation for it: with three notifications there
     * were three rows to tap and one of them landed somewhere. Now there is one row, so the body has
     * to be the way to everything the three actions could not fit.
     */
    private fun openApp(ctx: Context): PendingIntent = PendingIntent.getActivity(
        ctx,
        REQ_OPEN,
        Intent(ctx, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )

    // Distinct per action, for the same reason the command action keys on its id.
    private const val REQ_ADD_NOTE = 4101
    private const val REQ_SEND_CLIP = 4102
    private const val REQ_OPEN = 4103
}

/**
 * The one line the collapsed notification shows: the link, then how many notes there are.
 *
 * The note count is here because consolidation took something away. With a "New note" prompt sitting
 * in the shade the notes feature was visible whether or not you had any; folded into an action label
 * it is not, so the count is what is left saying that notes exist at all — and it is the only readout
 * that a swiped-away note notification cannot contradict.
 *
 * Zero notes appends **nothing** rather than "no notes". "Connected to rohi-s · no notes" reads as a
 * fault report about notes, which is the opposite of what an empty list means, and the status of the
 * link is the more important half of a line that Android will truncate.
 */
internal fun shadeSummary(status: String, noteCount: Int): String = when {
    noteCount <= 0 -> status
    noteCount == 1 -> "$status · 1 note"
    else -> "$status · $noteCount notes"
}
