package dev.orbit.companion

import android.app.Notification
import android.app.RemoteInput
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.add
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import java.util.Collections

/**
 * `notification` — T7, PROJECT_PLAN §6.
 *
 * Phone → laptop posts and removals, laptop → phone dismissals, activations, action
 * invocations and inline replies. Bodies are exactly the shapes in PROTOCOL.md.
 *
 * ## Why this service does not own a socket
 *
 * The system binds and unbinds a `NotificationListenerService` on its own schedule. It is
 * a different `Service` instance from [OrbitService], sharing only a process, and there is
 * no supported way for one service to reach the other's socket. Everything therefore goes
 * through [OrbitBus] — see that file for why the two obvious alternatives (a second TLS
 * session, or `bindService` between our own services) are both worse. The consequence
 * visible here is that this class contains no networking of any kind.
 *
 * ## What this class deliberately does not do
 *
 * It does not filter, rank, or classify. §6's rule for T8 is **collect and label first,
 * demote only, never hide**, and the split that makes that rule enforceable is that the
 * phone reports facts (`android_category`, `android_importance`, `ongoing`, `clearable`)
 * and the daemon assigns meaning. A phone-side filter would be invisible from the laptop
 * and therefore undebuggable — the exact failure the rule is written against.
 *
 * The single exception is our own package, and that is not policy but a loop: posting our
 * foreground-service notification would emit a `post`, which the daemon would show, and
 * every status update we make to that notification would emit another.
 */
class OrbitNotificationListener : NotificationListenerService() {

    companion object {
        /**
         * How often the watchdog checks that [OrbitService] is still up.
         *
         * A field read and, at worst, one `startForegroundService` — cheap enough that the interval is
         * set by how long a dead link is acceptable rather than by cost. Half a minute means a service
         * the system stops is back before the next heartbeat would have run.
         */
        private const val WATCHDOG_INTERVAL_MS = 30_000L

        private const val TAG = "OrbitNotif"
        const val PLUGIN = "notification"

        /** 48 dp, as PROTOCOL.md's icon budget. Converted with the display density. */
        private const val ICON_DP = 48

        fun component(ctx: Context) = ComponentName(ctx, OrbitNotificationListener::class.java)

        /**
         * Whether the user has granted notification access.
         *
         * Checked by package rather than by component: `getEnabledListenerPackages` is
         * the only cheap public read, and a stale component name left over from a rename
         * would make a component-level check say "denied" while the grant is really live.
         */
        fun isGranted(ctx: Context): Boolean = try {
            androidx.core.app.NotificationManagerCompat
                .getEnabledListenerPackages(ctx)
                .contains(ctx.packageName)
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Scope for the inbound collector, torn down on disconnect.
     *
     * Recreated in `onListenerConnected` rather than `onCreate` because the system may
     * connect and disconnect us repeatedly without destroying the service, and a
     * collector left running against a disconnected listener would call
     * `getActiveNotifications()` and throw.
     */
    private var scope: CoroutineScope? = null

    /**
     * package → base64 PNG, and the set of packages the laptop has already been told
     * about. Two maps rather than one because they answer different questions: the first
     * caches the *expensive* part (rasterise, scale, PNG-encode, base64), the second
     * enforces PROTOCOL.md's "once per package, not once per notification".
     *
     * In-memory only. After a kill the laptop gets each icon once more, which is
     * self-healing in the right direction: the laptop's own cache may equally have been
     * lost, and an icon re-sent costs a few KiB while an icon never sent is a blank row
     * forever.
     */
    private val iconCache = Collections.synchronizedMap(HashMap<String, String>())
    private val iconSent = Collections.synchronizedSet(HashSet<String>())
    private val appNameCache = Collections.synchronizedMap(HashMap<String, String>())

    override fun onListenerConnected() {
        super.onListenerConnected()
        val s = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        scope = s
        Log.i(TAG, "listener connected")
        s.launch {
            OrbitBus.inbound.collect { pkt ->
                if (pkt.plugin != PLUGIN) return@collect
                val body = pkt.body as? JsonObject ?: return@collect
                runCatching { handleInbound(body) }
                    .onFailure { Log.w(TAG, "inbound ${body.str("op")} failed: ${it.message}") }
            }
        }
        // Post everything already in the shade. The listener having just connected means
        // either we were installed, granted, or restarted after a kill — in all three
        // cases the laptop's view is stale and nobody asked it to be.
        s.launch { runCatching { syncAll() } }

        // Watchdog for OrbitService.
        //
        // This lives here because of what survives. A notification listener is bound by the system
        // and rebound after a kill, which is exactly why it was still running when `OrbitService` was
        // found stopped — same process, alive for over an hour, no link, no error, nothing to look
        // at. The listener is therefore the one component in a position to notice, and being a
        // listener it is also an exempt caller for starting a foreground service from the background.
        //
        // A poll rather than a callback because there is nothing to subscribe to: a service that has
        // been stopped by the system does not get to tell anyone.
        s.launch {
            while (isActive) {
                OrbitService.ensureRunning(applicationContext, "watchdog")
                delay(WATCHDOG_INTERVAL_MS)
            }
        }
    }

    override fun onListenerDisconnected() {
        scope?.cancel()
        scope = null
        super.onListenerDisconnected()
    }

    override fun onDestroy() {
        scope?.cancel()
        scope = null
        super.onDestroy()
    }

    override fun onNotificationPosted(sbn: StatusBarNotification?, rankingMap: RankingMap?) {
        val n = sbn ?: return
        if (n.packageName == packageName) return   // see the class note: feedback loop
        if (isGroupSummary(n)) {
            // Dropped, as Android itself drops it when the children are visible.
            //
            // A summary is a *duplicate* of the notifications it summarises. WhatsApp posts one
            // InboxStyle summary — "5 messages from 4 chats", with all five in `textLines` — alongside
            // one MessagingStyle notification per chat. Forwarding both meant every new message
            // re-posted the accumulated list, whose first line is an *older* message, so the popup kept
            // showing something already read while the notification centre looked correct.
            Log.d(TAG, "skipping the group summary from ${n.packageName}")
            return
        }
        // Rasterising an icon and PNG-encoding it is tens of milliseconds. This callback
        // runs on the main thread, and blocking it is how a listener service earns an ANR
        // and gets its grant revoked by the user who saw the ANR.
        scope?.launch {
            runCatching { OrbitBus.send(PLUGIN, postBody(n, rankingMap)) }
                .onFailure { Log.w(TAG, "post failed: ${it.message}") }
        }
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification?) {
        val n = sbn ?: return
        if (n.packageName == packageName) return
        // Never forwarded, so never withdrawn: a removal for a key the laptop does not hold would make
        // it hunt for something that was never there.
        if (isGroupSummary(n)) return
        // Removals are tiny and must not be lost — a stale entry the laptop can never
        // clear is worse than a missed post, because the user cannot tell it is stale.
        scope?.launch {
            OrbitBus.send(PLUGIN, buildJsonObject {
                put("op", "removed")
                put("key", n.key)
            })
        }
    }

    // -----------------------------------------------------------------------
    // Phone → laptop
    // -----------------------------------------------------------------------

    /** Is this the umbrella notification for a group rather than a real one? */
    private fun isGroupSummary(sbn: StatusBarNotification): Boolean =
        (sbn.notification.flags and Notification.FLAG_GROUP_SUMMARY) != 0

    private fun postBody(sbn: StatusBarNotification, rankingMap: RankingMap?): JsonObject {
        val n = sbn.notification
        val extras: Bundle = n.extras ?: Bundle()
        val pkg = sbn.packageName

        return buildJsonObject {
            put("op", "post")
            put("key", sbn.key)
            put("package", pkg)
            put("app_name", appName(pkg))

            // EXTRA_TITLE_BIG first: an expanded notification carries the untruncated
            // title there and leaves an ellipsised one in EXTRA_TITLE.
            (charSeq(extras, Notification.EXTRA_TITLE_BIG)
                ?: charSeq(extras, Notification.EXTRA_TITLE))
                ?.let { put("title", it) }

            bestText(extras)?.let { put("text", it) }
            charSeq(extras, Notification.EXTRA_SUB_TEXT)?.let { put("sub_text", it) }

            // `when` is 0 on notifications that never set it. Zero here would render as
            // 1 Jan 1970 on the laptop, so it is omitted: absent means unknown.
            if (n.`when` > 0L) put("when", n.`when`)
            put("ongoing", sbn.isOngoing)
            put("clearable", sbn.isClearable)
            n.category?.let { put("android_category", it) }
            importance(sbn, rankingMap)?.let { put("android_importance", it) }
            n.group?.let { put("group", it) }

            // The chat's own picture when there is one, else the app icon.
            //
            // Cached per *conversation*, not per package: the previous key meant the first chat to
            // arrive supplied the icon for every chat in that app, which is how every WhatsApp
            // notification ended up wearing the WhatsApp logo. The title is the conversation's identity
            // here — the notification key is not, because it changes as a thread is updated.
            val convKey = pkg + "/" + (charSeq(extras, Notification.EXTRA_TITLE) ?: "")
            if (iconSent.add(convKey)) {
                (conversationIcon(extras) ?: icon(pkg))?.let { put("icon_png_b64", it) }
            }

            put("actions", buildJsonArray {
                n.actions?.forEachIndexed { i, a ->
                    add(buildJsonObject {
                        put("index", i)
                        put("title", a.title?.toString() ?: "")
                        // The presence of a RemoteInput is the only reliable signal that
                        // an action accepts typed text; the title ("Reply", "Antworten",
                        // "回复") is not something to pattern-match on.
                        put("is_reply", !a.remoteInputs.isNullOrEmpty())
                    })
                }
            })
        }
    }

    /**
     * The richest available body text.
     *
     * `EXTRA_TEXT` alone loses the actual content for the apps that matter most.
     * A messaging app collapses a conversation into `EXTRA_TEXT_LINES` and puts the one
     * message you want in the last entry; a long-form notification puts its real body in
     * `EXTRA_BIG_TEXT` and leaves a truncated teaser in `EXTRA_TEXT`. Richest first,
     * therefore, rather than "whichever is set".
     */
    private fun bestText(extras: Bundle): String? {
        // MessagingStyle first, and the *last* entry of it.
        //
        // This is what a chat app actually uses. `android.messages` holds the conversation's recent
        // history, newest last, and each entry is a Bundle with `text` and `sender`. Reading anything
        // else for these leaves the laptop showing a message from earlier in the thread — which is
        // exactly the reported symptom. In a group chat the sender is prefixed, because "ok" with no
        // idea who said it is not information.
        latestMessagingStyleText(extras)?.let { return it }

        val lines = try { extras.getCharSequenceArray(Notification.EXTRA_TEXT_LINES) }
                    catch (e: Exception) { null }
        if (lines != null && lines.isNotEmpty()) {
            val joined = lines.mapNotNull { it?.toString() }
                .filter { it.isNotBlank() }
                .joinToString("\n")
            if (joined.isNotBlank()) return joined
        }
        charSeq(extras, Notification.EXTRA_BIG_TEXT)?.let { return it }
        return charSeq(extras, Notification.EXTRA_TEXT)
    }

    /** The newest message of a MessagingStyle notification, with its sender when it is a group. */
    private fun latestMessagingStyleText(extras: Bundle): String? {
        val raw = try {
            @Suppress("DEPRECATION")
            extras.getParcelableArray(Notification.EXTRA_MESSAGES)
        } catch (e: Exception) {
            null
        } ?: return null
        if (raw.isEmpty()) return null

        // Newest last. Taking the last non-blank rather than simply the last, because some apps append
        // an empty placeholder for an image or voice note.
        val bundles = raw.filterIsInstance<Bundle>()
        val isGroup = extras.getBoolean(Notification.EXTRA_IS_GROUP_CONVERSATION, false)
        for (b in bundles.asReversed()) {
            val text = b.getCharSequence("text")?.toString()?.takeIf { it.isNotBlank() } ?: continue
            val sender = b.getCharSequence("sender")?.toString()
                ?: (b.getParcelable("sender_person") as? android.app.Person)?.name?.toString()
            return if (isGroup && !sender.isNullOrBlank()) "$sender: $text" else text
        }
        return null
    }

    /**
     * The conversation's own avatar as a PNG, or null to fall back to the app icon.
     *
     * WhatsApp leaves `EXTRA_LARGE_ICON` null and puts pictures on the `Person` objects instead, which is
     * why Orbit once showed the WhatsApp logo for every chat.
     *
     * **`EXTRA_MESSAGING_PERSON` is not the sender — it is *you*.** Android defines it as the Person
     * displayed for messages sent *by the user*, i.e. the one passed to `MessagingStyle.setUser()`. It
     * happens to be a `Person` with a picture, so reading it first looked right and compiled, and the
     * result was that every conversation showed the device owner's own avatar. Two different contacts
     * rendered with the same face, which is the symptom that gives it away — a per-conversation cache
     * cannot help when every conversation is handed the same image.
     *
     * The sender's picture lives on the individual messages, so that is where this looks: the newest
     * message that has a sender with an icon. Walked newest-first because a conversation's last message is
     * the one the notification is about, and in a group that is who should be shown.
     *
     * `EXTRA_MESSAGING_PERSON` is deliberately never consulted. There is no case where the user's own
     * avatar is the right picture for a message someone else sent.
     */
    private fun conversationIcon(extras: Bundle): String? {
        senderIconFromMessages(extras)?.let { return it }

        // The people list is a reasonable second: for a one-to-one chat it names the other party. It is
        // second rather than first because in a group it is whoever the app listed, not whoever just spoke.
        extras.getParcelableArrayList<android.app.Person>(Notification.EXTRA_PEOPLE_LIST)
            ?.firstNotNullOfOrNull { it.icon }
            ?.let { icon -> renderIcon(icon)?.let { return it } }

        (extras.getParcelable(Notification.EXTRA_LARGE_ICON) as? android.graphics.drawable.Icon)
            ?.let { icon -> renderIcon(icon)?.let { return it } }
        return null
    }

    /**
     * The picture of whoever sent the newest message that carries one.
     *
     * Reads the same `EXTRA_MESSAGES` array [latestMessagingStyleText] reads, and by hand rather than
     * through `MessagingStyle.Message.getMessagesFromBundleArray`: that helper needs the whole style
     * rebuilt from the notification, and the bundle key is stable across the versions this app supports.
     */
    private fun senderIconFromMessages(extras: Bundle): String? {
        val raw = try {
            @Suppress("DEPRECATION")
            extras.getParcelableArray(Notification.EXTRA_MESSAGES)
        } catch (e: Exception) {
            null
        } ?: return null

        for (b in raw.filterIsInstance<Bundle>().asReversed()) {
            val sender = b.getParcelable("sender_person") as? android.app.Person ?: continue
            val icon = sender.icon ?: continue
            renderIcon(icon)?.let { return it }
        }
        return null
    }

    /**
     * Read a `CharSequence` extra as a plain string.
     *
     * `getCharSequence` rather than `getString`: apps commonly pass a `SpannableString`
     * for bold sender names, and `getString` returns null for those rather than the text,
     * which silently blanks exactly the notifications that are formatted nicely.
     */
    private fun charSeq(extras: Bundle, key: String): String? = try {
        extras.getCharSequence(key)?.toString()?.takeIf { it.isNotBlank() }
    } catch (e: Exception) {
        null
    }

    /**
     * Channel importance, from the ranking map.
     *
     * Wrapped: `Ranking` has moved around across releases and a `NoSuchMethodError` here
     * would kill the callback for every notification. An absent importance costs the
     * daemon's classifier one input; a dead callback costs it everything.
     */
    private fun importance(sbn: StatusBarNotification, map: RankingMap?): Int? = try {
        val rm = map ?: currentRanking
        val r = Ranking()
        if (rm != null && rm.getRanking(sbn.key, r)) r.importance else null
    } catch (e: Throwable) {
        null
    }

    private fun appName(pkg: String): String = appNameCache.getOrPut(pkg) {
        try {
            val pm = packageManager
            pm.getApplicationLabel(pm.getApplicationInfo(pkg, 0)).toString()
        } catch (e: Exception) {
            pkg   // a package name is a worse label than the app's, but it is still true
        }
    }

    /**
     * Rasterise an `Icon` to a base64 PNG at the same budget as an app icon.
     *
     * Not cached: a conversation avatar is fetched once per conversation by the `iconSent` guard above,
     * so caching by nothing-in-particular would only hold bitmaps alive on a phone that is already short
     * of memory.
     */
    private fun renderIcon(icon: android.graphics.drawable.Icon): String? {
        val px = (ICON_DP * resources.displayMetrics.density).toInt().coerceAtLeast(24)
        return runCatching {
            val drawable = icon.loadDrawable(this) ?: return null
            val bmp = OrbitImages.drawableToBitmap(drawable, px) ?: return null
            OrbitImages.toBase64Png(bmp, px, 16 * 1024)
        }.getOrNull()?.takeIf { it.isNotEmpty() }
    }

    private fun icon(pkg: String): String? = iconCache.getOrPut(pkg) {
        val px = (ICON_DP * resources.displayMetrics.density).toInt().coerceAtLeast(24)
        val drawable = try { packageManager.getApplicationIcon(pkg) } catch (e: Exception) { null }
        val bmp = drawable?.let { OrbitImages.drawableToBitmap(it, px) }
        // 16 KiB ceiling: a 48 dp icon that will not fit in that has gone wrong somewhere,
        // and shipping it would put a large line in front of the notification it belongs to.
        bmp?.let { OrbitImages.toBase64Png(it, px, 16 * 1024) } ?: ""
    }.takeIf { it.isNotEmpty() }

    /** Re-post the whole shade. Answers `sync_request`, and runs on every connect. */
    private fun syncAll() {
        // The laptop asked for everything, which means its own state is suspect — so drop
        // the "already sent this icon" memory too, or a resync would come back with rows
        // that have no icon and no way to ever get one.
        iconSent.clear()
        val active = try { activeNotifications } catch (e: Exception) { null } ?: return
        val ranking = try { currentRanking } catch (e: Exception) { null }
        var sent = 0
        var summaries = 0
        for (sbn in active) {
            if (sbn == null || sbn.packageName == packageName) continue
            // The same filter as the live path, and this is the one that mattered: a resync runs on
            // every reconnect, so forwarding summaries here re-delivered the accumulated "5 messages
            // from 4 chats" list each time the link came back, on top of the individual chats.
            if (isGroupSummary(sbn)) {
                summaries++
                continue
            }
            runCatching {
                OrbitBus.offer(PLUGIN, postBody(sbn, ranking))
                sent++
            }.onFailure { Log.w(TAG, "sync of ${sbn.key} failed: ${it.message}") }
        }
        Log.i(TAG, "sync_request answered with $sent notifications ($summaries group summaries skipped)")
    }

    // -----------------------------------------------------------------------
    // Laptop → phone
    // -----------------------------------------------------------------------

    private fun handleInbound(body: JsonObject) {
        val op = body.str("op") ?: return
        val key = body.str("key")
        when (op) {
            // cancelNotification(key) is the string-key form. The three-argument
            // (pkg, tag, id) overload is deprecated and does not work for notifications
            // posted by other users' profiles.
            "dismiss" -> key?.let { cancelNotification(it) }
            "activate" -> key?.let { activate(it) }
            "action" -> key?.let { fire(it, body.int("index") ?: 0, null) }
            "reply" -> key?.let { fire(it, body.int("index") ?: 0, body.str("text") ?: "") }
            "sync_request" -> syncAll()
            // PROTOCOL.md: an unrecognised op is a log line, never an error. That is what
            // lets the daemon ship a new op before the phone learns it.
            else -> Log.d(TAG, "ignoring unrecognised op '$op'")
        }
    }

    private fun find(key: String): StatusBarNotification? = try {
        // The single-key query rather than a scan of activeNotifications: on a phone with
        // 60 notifications in the shade the scan rebuilds every one of them.
        activeNotifications?.firstOrNull { it?.key == key }
    } catch (e: Exception) {
        null
    }

    private fun activate(key: String) {
        val n = find(key) ?: run { Log.d(TAG, "activate: $key is gone"); return }
        val pi = n.notification?.contentIntent ?: run {
            Log.d(TAG, "activate: $key has no contentIntent")
            return
        }
        try {
            pi.send()
            // Matching what tapping the notification does: a tap dismisses it if the app
            // asked for that. Skipping this leaves a notification the laptop just opened
            // sitting in the shade, which reads as the tap having failed.
            if (n.notification.flags and Notification.FLAG_AUTO_CANCEL != 0) {
                cancelNotification(key)
            }
        } catch (e: Exception) {
            Log.w(TAG, "activate: $key intent is cancelled: ${e.message}")
        }
    }

    /**
     * Fire action `index`, optionally with reply text.
     *
     * `replyText == null` is a plain action, `replyText != null` is an inline reply. They
     * share this method because they are the same `PendingIntent.send`; the only
     * difference is whether a `RemoteInput` results bundle rides along.
     */
    private fun fire(key: String, index: Int, replyText: String?) {
        val sbn = find(key) ?: run { Log.d(TAG, "action: $key is gone"); return }
        val actions = sbn.notification?.actions
        if (actions == null || index !in actions.indices) {
            Log.w(TAG, "action: $key has no action at index $index")
            return
        }
        val action = actions[index]
        val pi = action.actionIntent ?: run {
            Log.w(TAG, "action: $key index $index has no intent")
            return
        }

        try {
            if (replyText == null) {
                pi.send()
                return
            }

            val inputs = action.remoteInputs
            if (inputs.isNullOrEmpty()) {
                // Firing a non-reply action with reply text would send the *action*
                // (often "Mark as read") and drop the message the user typed, which looks
                // like a delivered reply that never arrived.
                Log.w(TAG, "reply: $key index $index takes no text input")
                return
            }

            // The results bundle is keyed by the app's own resultKey. Every RemoteInput
            // in the set must get an entry or some apps treat the reply as empty.
            val results = Bundle()
            for (ri in inputs) results.putCharSequence(ri.resultKey, replyText)
            val fill = Intent()
            RemoteInput.addResultsToIntent(inputs, fill, results)
            if (Build.VERSION.SDK_INT >= 28) {
                // Without a source, apps built against the messaging APIs treat the reply
                // as a choice from a list rather than typed text and can discard it.
                RemoteInput.setResultsSource(fill, RemoteInput.SOURCE_FREE_FORM_INPUT)
            }
            pi.send(this, 0, fill)
        } catch (e: Exception) {
            Log.w(TAG, "action on $key failed: ${e.message}")
        }
    }
}
