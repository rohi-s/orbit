package dev.orbit.companion

import android.app.Notification
import android.app.NotificationManager
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.Uri
import android.os.BatteryManager
import android.os.Build
import android.os.IBinder
import android.util.Log
import kotlinx.coroutines.*
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Foreground service holding the Orbit connection.
 *
 * Built around §3.4's rule: **being killed is the normal case, not an error.** The phone
 * has ~2.5 GiB RAM with an aggressive low-memory killer, so this service assumes it will
 * be reaped and restarted. Consequences visible in the code below:
 *
 *  * No unsaved state is held in memory — battery is re-read from the system on every
 *    send rather than cached across a restart.
 *  * `onStartCommand` returns START_STICKY so Android brings it back.
 *  * Connect is idempotent and cheap; a dropped session just reconnects on the next tick.
 *  * Every wait is bounded, so a kill mid-wait costs nothing.
 *
 * ## Phase 3: it is now a router, not just a battery reporter
 *
 * The service owns the socket and nothing else does. Inbound plugin messages arrive on
 * [OrbitLink]'s reader thread and are dispatched from [dispatch]; outbound messages from
 * every plugin arrive over [OrbitBus] and are written by one collector. That single
 * ownership is what makes [OrbitNotificationListener] — a separate `Service` the system
 * binds on its own schedule — able to participate without a socket of its own.
 */
class OrbitService : Service() {

    companion object {
        private const val TAG = "OrbitService"
        // The channel and the notification's shape now live in [OrbitShade]; only the id is needed
        // here, because `startForeground` and every status update address the same notification.
        private const val NOTIF_ID = OrbitShade.NOTIF_ID
        /** Heartbeat. Long enough to be cheap, short enough that the pill is not stale. */
        private const val HEARTBEAT_MS = 5 * 60 * 1000L
        /** First retry after a failed connect. Short, because the usual cause is transient. */
        private const val FIRST_BACKOFF_MS = 2_000L
        /** Ceiling on the retry interval — a laptop that is switched off must not cost battery. */
        private const val MAX_BACKOFF_MS = 60_000L

        /**
         * How often the reconnect backoff checks whether the network changed.
         *
         * 250ms: short enough that a USB-to-Wi-Fi switch is picked up in well under a second, which is
         * the point of the exercise, and long enough that waiting out a full minute costs 240 cheap
         * channel polls rather than a busy loop.
         */
        private const val RETRY_SLICE_MS = 250L
        /** How often to check the link while otherwise idle between heartbeats. */
        private const val LIVENESS_SLICE_MS = 3_000L

        /**
         * How often to ask the laptop to prove it is still there, while connected.
         *
         * A Ping and its Pong are a few dozen bytes, so at this interval the cost is negligible next
         * to a single notification — and the service is already awake every [LIVENESS_SLICE_MS], so
         * it buys no extra wakeups either.
         */
        private const val PROBE_INTERVAL_MS = 15_000L

        /**
         * How long the laptop may stay completely silent before the link is declared dead.
         *
         * Comfortably longer than [PROBE_INTERVAL_MS] so one lost packet or a busy moment does not
         * tear down a working link, but short enough that a genuinely dead link is noticed in well
         * under a minute instead of never.
         */
        private const val SILENCE_LIMIT_MS = 40_000L

        /** [ShareActivity] hands files over with this action. */
        /**
         * Whether the service is up, so something else can notice that it is not.
         *
         * This exists because of a silent failure that is worse than a crash. Found on the office
         * network: the app's process was alive and had been for over an hour, the notification
         * listener was bound and working, and `OrbitService` — the thing that owns the link — was
         * simply **not running**. No session on the laptop, no error anywhere, and nothing on the
         * phone to look at, because a service that is not running posts no notification. Everything
         * sent in that state goes nowhere, which is exactly how three document scans disappeared.
         *
         * A plain flag in the companion is enough: both services live in the same process, so the
         * watchdog only ever reads it from the same memory that writes it.
         */
        @Volatile
        var isRunning: Boolean = false
            private set

        /**
         * Start the service if it is not already up. Safe to call often.
         *
         * `startForegroundService` on an already-running service just delivers another
         * `onStartCommand`, which is harmless — but checking first keeps the log honest about when a
         * restart actually happened.
         */
        fun ensureRunning(ctx: Context, why: String) {
            if (isRunning) return
            // Recorded rather than guessed at. The service was found stopped with the process alive
            // and the reason long since rotated out of logcat, and the tempting explanation — Samsung
            // battery management — is only a guess. Counting the restarts and how long the gap was
            // turns the next occurrence into evidence: a regular interval points at the system
            // reclaiming the service, a gap that always follows some particular action points
            // somewhere else entirely. Until then, the watchdog handles it either way.
            val prefs = ctx.getSharedPreferences("orbit-health", Context.MODE_PRIVATE)
            val n = prefs.getInt("service_restarts", 0) + 1
            val stoppedAt = prefs.getLong("service_stopped_at", 0L)
            val gap = if (stoppedAt > 0) (System.currentTimeMillis() - stoppedAt) / 1000 else -1
            prefs.edit().putInt("service_restarts", n).apply()
            Log.w(TAG, "OrbitService was not running; starting it ($why). " +
                "restart #$n" + if (gap >= 0) ", down for ${gap}s" else ", first start this install")
            try {
                ctx.startForegroundService(Intent(ctx, OrbitService::class.java))
            } catch (e: Exception) {
                // Starting a foreground service from the background is restricted on newer Android.
                // A notification listener is an exempt caller, which is why it is the watchdog, but
                // this must not take the caller down if the exemption does not apply.
                Log.w(TAG, "could not start OrbitService: ${e.message}")
            }
        }

        const val ACTION_SEND_FILES = "dev.orbit.companion.SEND_FILES"
        const val EXTRA_URIS = "dev.orbit.companion.URIS"
        /** `"scan"` marks a photo the laptop should run through the document scanner. */
        const val EXTRA_PURPOSE = "dev.orbit.companion.PURPOSE"

        /** Which multi-page document a scanned page belongs to. Empty for a lone photo. */
        const val EXTRA_DOC_ID = "dev.orbit.companion.DOC_ID"

        /** Tell the laptop a capture session is complete and it may build the PDF. */
        const val ACTION_DOC_FINISH = "dev.orbit.companion.DOC_FINISH"

        /** Optional human name for the finished document. */
        const val EXTRA_DOC_NAME = "dev.orbit.companion.DOC_NAME"

        /** Silence find-my-phone from the phone itself, via the notification's Stop button. */
        const val ACTION_STOP_RINGING = "dev.orbit.companion.STOP_RINGING"

        /** Run one of the laptop's commands, from the launcher notification. */
        const val ACTION_RUN_COMMAND = "dev.orbit.companion.RUN_COMMAND"
        const val EXTRA_COMMAND_ID = "dev.orbit.companion.COMMAND_ID"

        /** A note was typed in a notification's reply field. */
        const val ACTION_NOTE_REPLY = "dev.orbit.companion.NOTE_REPLY"
        /** Delete a note, from its notification. */
        const val ACTION_NOTE_DELETE = "dev.orbit.companion.NOTE_DELETE"

        /** Share a URL or a block of text with the laptop. See [ShareActivity]. */
        const val ACTION_SEND_TEXT = "dev.orbit.companion.SEND_TEXT"

        /** Put text on this phone's clipboard, from a notification action. */
        const val ACTION_COPY_TEXT = "dev.orbit.companion.COPY_TEXT"

        /** Stop a screen capture from the announcement's Stop button. */
        const val ACTION_STOP_SCREEN_CAPTURE = "dev.orbit.companion.STOP_SCREEN_CAPTURE"

        const val EXTRA_TEXT = "text"
        const val EXTRA_TITLE = "title"
        /** Which note; absent on the "new note" reply. */
        const val EXTRA_NOTE_ID = "dev.orbit.companion.NOTE_ID"

        /**
         * What we advertise in our identity.
         *
         * `battery-phone`, not `battery`: the id here must match the plugin id the daemon
         * registers (`daemon/src/plugin/battery_phone.rs`) and the one [sendBattery]
         * actually sends to. The list is only logged by the peer today, but a name that
         * disagrees with the traffic is a trap for whoever next uses it to gate a feature.
         */
        val PLUGIN_IDS = listOf(
            "ping",
            "battery-phone",
            OrbitClipboard.PLUGIN,
            OrbitNotificationListener.PLUGIN,
            OrbitMedia.PLUGIN,
            OrbitFileTransfer.PLUGIN,
            OrbitCost.PLUGIN,
            OrbitSms.PLUGIN,
            OrbitFindMe.PLUGIN,
            OrbitPhotos.PLUGIN,
            OrbitCommands.PLUGIN,
            OrbitNotes.PLUGIN,
            OrbitCallAudio.PLUGIN,
            OrbitBeacon.PLUGIN,
        )
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    /// Signalled when the network changes, to cut short an idle wait.
    ///
    /// Capacity 1 with the newest value kept: several callbacks can fire for one Wi-Fi change
    /// (losing the old network, validating the new one), and they all mean the same thing — look
    /// again now. Queueing them would just cause repeated wake-ups.
    private val linkCheck = kotlinx.coroutines.channels.Channel<Unit>(
        capacity = kotlinx.coroutines.channels.Channel.CONFLATED,
    )
    private var networkCallback: android.net.ConnectivityManager.NetworkCallback? = null
    private lateinit var client: OrbitClient
    private var link: OrbitLink? = null
    private var batteryReceiver: BroadcastReceiver? = null
    private lateinit var media: OrbitMedia
    private lateinit var files: OrbitFileTransfer

    override fun onCreate() {
        super.onCreate()
        isRunning = true
        client = OrbitClient(applicationContext)
        OrbitShade.channel(this)
        // Cleared before the first post, so an in-place upgrade does not leave the ongoing "New note"
        // and "Laptop commands" rows behind with nothing left to update them. See [OrbitShade].
        OrbitShade.retireOldNotifications(this)
        startForeground(NOTIF_ID, notification("Looking for laptop…", OrbitShade.LinkLight.DOWN))

        // Cost accounting is attached first so that every byte the rest of this method
        // goes on to send is attributed. §4.4: a plugin that cannot report its cost is a
        // bug, and instrumentation added after the fact never catches up.
        OrbitCost.attach(applicationContext, scope)

        // Publish a default set of shortcuts if none exist yet, so Samsung Routines has something to
        // offer before the laptop has ever configured anything — and so a fresh install is not a blank
        // picker with no clue that the feature exists. Only when empty: a list the user has chosen on
        // the laptop must survive a service restart, and this runs on every one of them.
        if (OrbitShortcuts.published(applicationContext).isEmpty()) {
            OrbitShortcuts.publish(applicationContext, OrbitShortcuts.DEFAULTS)
        }

        media = OrbitMedia(applicationContext)
        files = OrbitFileTransfer(applicationContext, scope)

        // Started here rather than when a call arrives, because there is nothing to start it *at*: the
        // audio-mode listener is how a call is noticed in the first place.
        OrbitCallAudio.start(applicationContext)

        // Battery changes are pushed by the system, so no polling is needed for the
        // event case; the heartbeat only covers "nothing changed for a while".
        batteryReceiver = object : BroadcastReceiver() {
            override fun onReceive(c: Context?, i: Intent?) {
                scope.launch { sendBattery() }
            }
        }
        // Three actions, not one, and the two extra ones are the point.
        //
        // `ACTION_BATTERY_CHANGED` alone was the whole subscription, and it is the wrong signal for the
        // fact the user actually watches. Android batches it — it is driven by the battery service's own
        // sampling, so a *level* change arrives whenever the level is next sampled, and plugging the cable
        // in was reaching the laptop tens of seconds late. Reported as "the time it takes for the fedora to
        // know if my phone is charging or not is a bit high".
        //
        // `ACTION_POWER_CONNECTED` and `ACTION_POWER_DISCONNECTED` are the immediate ones: the system
        // sends them on the plug event itself rather than on the next battery sample. They carry no extras
        // worth reading — `sendBattery` re-reads the sticky `ACTION_BATTERY_CHANGED` for the real values —
        // so they serve purely as "look now".
        //
        // Both are exempt from the Android 8 manifest-broadcast ban only for *runtime*-registered
        // receivers, which is what this is. Registering them in the manifest would silently never fire.
        registerReceiver(
            batteryReceiver,
            IntentFilter(Intent.ACTION_BATTERY_CHANGED).apply {
                addAction(Intent.ACTION_POWER_CONNECTED)
                addAction(Intent.ACTION_POWER_DISCONNECTED)
            },
        )

        // Let Android tell us when the network changes instead of discovering it on a timer.
        //
        // Costs nothing: ACCESS_NETWORK_STATE is already declared and these callbacks are cheap.
        // Without it, a Wi-Fi change is only noticed at the next liveness slice — which is fine —
        // but with it the reconnect starts about as fast as the network settles.
        runCatching {
            val cm = getSystemService(android.net.ConnectivityManager::class.java)
            val cb = object : android.net.ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: android.net.Network) {
                    Log.i(TAG, "network available; checking the link")
                    linkCheck.trySend(Unit)
                }
                override fun onLost(network: android.net.Network) {
                    Log.i(TAG, "network lost; the link is presumed dead")
                    // Closed rather than merely flagged: a socket on a vanished network can sit in
                    // a half-open state for minutes, and every send would queue instead of failing.
                    runCatching { link?.close() }
                    linkCheck.trySend(Unit)
                }
            }
            cm.registerDefaultNetworkCallback(cb)
            networkCallback = cb
        }.onFailure { Log.w(TAG, "could not watch network changes: ${it.message}") }

        // One writer for the socket. Every plugin produces through OrbitBus and this is
        // the only thing that touches the link, which is what keeps the ownership claim
        // in the class note true rather than aspirational.
        scope.launch {
            OrbitBus.outbound.collect { out ->
                val l = link
                if (l != null && l.isAlive) {
                    l.send(Packet.PluginMessage(out.plugin, out.body))
                } else {
                    // Nowhere to send it. Dropping is correct: `notification/sync_request`
                    // on the next session open is how the laptop recovers a complete view,
                    // and a queue held across a dead link would just replay stale state.
                    Log.d(TAG, "no link; dropped a ${out.plugin} message")
                }
            }
        }

        if (!media.start(scope)) {
            // Not an error, and not silent. §3.2: a feature that cannot run says why.
            Log.i(TAG, "media unavailable: ${media.unavailableReason}")
        }

        // Undo a ring the previous process death left behind, before anything else runs.
        runCatching { OrbitFindMe.recoverFromCrash(applicationContext) }
            .onFailure { Log.w(TAG, "ring recovery failed: ${it.message}") }

        // Watching for new photos is cheap when idle: a ContentObserver costs nothing until the gallery
        // changes, and it does nothing at all without the media permission.
        runCatching { OrbitPhotos.startWatching(applicationContext) }
            .onFailure { Log.w(TAG, "could not watch for photos: ${it.message}") }

        scope.launch { loop() }
        scope.launch { costTimer() }
    }

    /** Brief feedback for an action the user started from outside the app. */
    private fun toast(text: String) {
        runCatching {
            android.os.Handler(android.os.Looper.getMainLooper()).post {
                android.widget.Toast
                    .makeText(applicationContext, text, android.widget.Toast.LENGTH_SHORT)
                    .show()
            }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // START_STICKY redelivers a *null* intent, so this must tolerate one. A share that
        // was in flight when the process died is recovered from OrbitFileTransfer's
        // persisted queue instead, which survives the kill that the intent does not.
        if (intent?.action == ACTION_SEND_FILES) {
            @Suppress("DEPRECATION")
            val uris = intent.getParcelableArrayListExtra<Uri>(EXTRA_URIS)?.filterNotNull()
            if (uris.isNullOrEmpty()) {
                Log.w(TAG, "$ACTION_SEND_FILES with no URIs")
            } else {
                val purpose = intent.getStringExtra(EXTRA_PURPOSE) ?: ""
                val docId = intent.getStringExtra(EXTRA_DOC_ID) ?: ""
                Log.i(
                    TAG,
                    "queueing ${uris.size} file(s)" +
                        (if (purpose.isEmpty()) "" else " as $purpose") +
                        (if (docId.isEmpty()) "" else " for document $docId"),
                )
                files.enqueueOutgoing(uris, purpose, docId)
            }
        }

        if (intent?.action == ACTION_NOTE_REPLY) {
            // The typed text arrives in the intent's RemoteInput results, not as an extra we set.
            val typed = android.app.RemoteInput.getResultsFromIntent(intent)
                ?.getCharSequence(OrbitNotes.KEY_REPLY)
                ?.toString()
                .orEmpty()
            val noteId = intent.getStringExtra(EXTRA_NOTE_ID)
            if (typed.isBlank()) {
                Log.d(TAG, "empty note reply ignored")
            } else {
                scope.launch {
                    runCatching { OrbitNotes.onReply(applicationContext, noteId, typed) }
                        .onFailure { Log.w(TAG, "note reply failed: ${it.message}") }
                }
            }
        }

        if (intent?.action == ACTION_NOTE_DELETE) {
            val noteId = intent.getStringExtra(EXTRA_NOTE_ID).orEmpty()
            if (noteId.isNotEmpty()) {
                scope.launch {
                    runCatching { OrbitNotes.onDeleteRequest(applicationContext, noteId) }
                        .onFailure { Log.w(TAG, "note delete failed: ${it.message}") }
                }
            }
        }

        if (intent?.action == ACTION_RUN_COMMAND) {
            val id = intent.getStringExtra(EXTRA_COMMAND_ID).orEmpty()
            if (id.isEmpty()) {
                Log.w(TAG, "$ACTION_RUN_COMMAND with no id")
            } else {
                scope.launch {
                    runCatching { OrbitCommands.run(applicationContext, id) }
                        .onFailure { Log.w(TAG, "could not ask for '$id': ${it.message}") }
                }
            }
        }

        if (intent?.action == ACTION_SEND_TEXT) {
            val text = intent.getStringExtra(EXTRA_TEXT).orEmpty()
            val title = intent.getStringExtra(EXTRA_TITLE)
            if (text.isBlank()) {
                Log.w(TAG, "$ACTION_SEND_TEXT with no text")
            } else {
                scope.launch {
                    val url = OrbitLinks.urlIn(text)
                    if (url != null) {
                        // A URL goes to the links plugin, so the laptop can open it in a browser. Sending
                        // it as clipboard text would have meant pasting it by hand at the other end.
                        runCatching { OrbitLinks.send(url, title) }
                            .onFailure { Log.w(TAG, "could not send the link: ${it.message}") }
                        toast(if (OrbitBus.linkUp.value) "Sent to laptop" else "Queued for the laptop")
                    } else {
                        // Not a URL: the laptop's clipboard is the useful destination for shared text, and
                        // the alternative — refusing it — makes "share to Orbit" fail for the commonest
                        // thing after a link.
                        runCatching {
                            OrbitBus.send(OrbitClipboard.PLUGIN, buildJsonObject {
                                put("op", "text")
                                put("text", text)
                                put("at", System.currentTimeMillis())
                            })
                        }.onFailure { Log.w(TAG, "could not send the text: ${it.message}") }
                        toast("Sent to the laptop clipboard")
                    }
                }
            }
        }

        if (intent?.action == ACTION_STOP_SCREEN_CAPTURE) {
            // The Stop on the capture announcement. Stops the capture but keeps the projection, so the
            // laptop can be allowed to start again without another consent dialog — stopping is not the
            // same as revoking, and conflating them would make Stop expensive to use.
            OrbitMirrorService.stopCapture()
            OrbitScreenMirror.announce(applicationContext, false)
            scope.launch {
                runCatching {
                    OrbitBus.send(OrbitScreenMirror.PLUGIN, buildJsonObject { put("op", "stop") })
                }
            }
        }

        if (intent?.action == ACTION_COPY_TEXT) {
            val text = intent.getStringExtra(EXTRA_TEXT).orEmpty()
            if (text.isNotEmpty()) OrbitLinks.copyToClipboard(applicationContext, text)
        }

        if (intent?.action == ACTION_STOP_RINGING) {
            scope.launch {
                runCatching { OrbitFindMe.stopFromDevice(applicationContext) }
                    .onFailure { Log.w(TAG, "could not stop ringing: ${it.message}") }
            }
        }

        if (intent?.action == ACTION_DOC_FINISH) {
            val docId = intent.getStringExtra(EXTRA_DOC_ID) ?: ""
            val name = intent.getStringExtra(EXTRA_DOC_NAME) ?: ""
            if (docId.isEmpty()) {
                Log.w(TAG, "$ACTION_DOC_FINISH with no document id")
            } else {
                // Through OrbitBus like everything else, so it queues behind the pages rather than
                // overtaking them. Finishing before the last page has landed would build a PDF that
                // is short by a page — and the ordering guarantee that prevents it already exists.
                Log.i(TAG, "asking the laptop to finish document $docId")
                scope.launch {
                    runCatching {
                        OrbitBus.send(
                            OrbitFileTransfer.PLUGIN,
                            buildJsonObject {
                                put("op", "doc_finish")
                                put("doc_id", docId)
                                if (name.isNotEmpty()) put("name", name)
                            },
                        )
                    }.onFailure { Log.w(TAG, "doc_finish failed: ${it.message}") }
                }
            }
        }
        return START_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        // Unregistered explicitly: the listener holds an application Context, and this service is killed
        // and restarted often enough that a leaked one per restart adds up.
        runCatching { OrbitCallAudio.stop(applicationContext) }

        // Recorded before anything else, and logged at warning level. The service going away is not a
        // routine event — it means the link is gone — and previously it left no trace at all.
        isRunning = false
        runCatching { OrbitPhotos.stopWatching(applicationContext) }
        // The beacon transmits every ~100 ms at high power, so it must never outlive the service that
        // was asked to run it. Its own self-stop timer is the backstop for a laptop that goes away
        // mid-hunt; this is the ordinary path.
        runCatching { OrbitBeacon.stopForShutdown() }
        getSharedPreferences("orbit-health", Context.MODE_PRIVATE)
            .edit()
            .putLong("service_stopped_at", System.currentTimeMillis())
            .apply()
        Log.w(TAG, "OrbitService is stopping; the link is down until something starts it again")
        networkCallback?.let { cb ->
            runCatching {
                getSystemService(android.net.ConnectivityManager::class.java)
                    .unregisterNetworkCallback(cb)
            }
        }
        networkCallback = null
        batteryReceiver?.let { runCatching { unregisterReceiver(it) } }
        runCatching { media.stop() }
        // Flush the cost counters while we still can. Best-effort by nature: a kill -9
        // from the low-memory killer never reaches onDestroy, which is why the counters
        // are written on every report rather than only here.
        OrbitCost.detach()
        link?.close()
        scope.cancel()
        super.onDestroy()
    }

    /** Reconnect-and-heartbeat loop. Bounded waits throughout. */

    /**
     * Sleep for `ms`, but wake early if the network changed.
     *
     * The connected path was already sliced like this, and its comment records why: a single long sleep
     * meant "the phone does not come back after changing networks", because the link dies while the
     * service is asleep and nothing checks until it wakes. The **reconnect backoff** kept the same bug in
     * the disconnected half — a bare `delay(backoffMs)` that the connectivity callback could not
     * interrupt. So after a few failures the wait reaches [MAX_BACKOFF_MS] and moving from USB tethering
     * to Wi-Fi, or back, was noticed up to a minute later even though `onAvailable` had fired instantly.
     *
     * That is the worse failure of the two, because it is exactly when the phone looks broken: the user
     * has just plugged in or just walked into Wi-Fi, and nothing happens.
     *
     * A short slice rather than a `select` on the channel: the loop already polls `linkCheck` this way
     * where it is connected, and one polling idiom in one file beats two mechanisms that must agree.
     */
    /**
     * Every address `peer` might be reachable at, best guess first.
     *
     * The address an announcement arrived *from* is not necessarily the one to connect *to*, and on a
     * network switch it is usually the wrong one. Measured with the tether path dying: the phone heard the
     * laptop from `192.168.15.198`, which advertised `[192.168.15.198, 192.168.1.101]`, and had a working
     * Wi-Fi route to `.101` the entire time — but spent every cycle re-dialling the dead `.198`, because
     * that is where the packet came from. The laptop publishes its address list precisely so this need not
     * be guessed, and nothing was reading it.
     *
     * `from` leads because when it works it is both the cheapest answer and the one proven to carry
     * traffic in at least one direction. Deduped, because the two overlap in the common case and each
     * extra entry costs a connect timeout when it is wrong.
     */
    private fun connectCandidates(
        from: java.net.InetAddress,
        peer: Identity,
    ): List<java.net.InetAddress> {
        val advertised = peer.addresses.mapNotNull {
            runCatching { java.net.InetAddress.getByName(it) }.getOrNull()
        }
        // A loopback address in the advertised list means the laptop has a USB tunnel open to this
        // phone: `adb reverse` maps its port onto our own 127.0.0.1, so dialling loopback reaches it
        // through the cable with no network involved.
        //
        // **Loopback goes first, ahead of `from`, and it is the one candidate that can do so for free.**
        // Every other address costs `lanConnectMs` when it is wrong, which is why `from` leads them: it
        // is proven to carry traffic. Loopback cannot hang — the kernel either accepts or refuses in
        // microseconds, because there is no network between here and the answer. So trying it first
        // risks nothing and skips a Wi-Fi link measured at 2.4 GHz, 72 Mbps, -73 dBm.
        val (cable, lan) = advertised.partition { it.isLoopbackAddress }
        return (cable + listOf(from) + lan).distinct()
    }

    private suspend fun backoffOrNetworkChange(ms: Long) {
        val until = System.currentTimeMillis() + ms
        while (scope.isActive && System.currentTimeMillis() < until) {
            if (linkCheck.tryReceive().isSuccess) {
                Log.i(TAG, "the network changed; retrying now instead of waiting out the backoff")
                return
            }
            delay(RETRY_SLICE_MS)
        }
    }

    private suspend fun loop() {
        var backoffMs = FIRST_BACKOFF_MS
        while (scope.isActive) {
            try {
                if (link?.isAlive != true) {
                    OrbitBus.setLinkUp(false)
                    // The laptop's media remote is a MediaSession on THIS phone. If it outlives the
                    // link it goes on eating the volume keys. See OrbitDeskMedia.onLinkLost.
                    OrbitDeskMedia.onLinkLost(applicationContext)

                    // Try the remembered address before listening for a broadcast.
                    //
                    // Waiting for an announcement first made reconnection take up to a full
                    // announce interval — measured at ~60 s after an app restart, which for a
                    // service that Android kills routinely (§3.4) is most of the time. The paired
                    // laptop's address is already known and is stable (ethernet, fixed lease), so
                    // the announcement is only needed when it has genuinely moved.
                    //
                    // Safe because `lastKnownPeer` only returns a peer whose certificate is
                    // pinned, and the TLS handshake still verifies that pin — a stale or
                    // hijacked address fails the handshake rather than connecting to a stranger.
                    val remembered = client.lastKnownPeer()
                    val found = if (remembered != null) {
                        updateNotification("Reconnecting to ${remembered.first.deviceName}…", OrbitShade.LinkLight.WORKING)
                        remembered
                    } else {
                        updateNotification("Looking for laptop…", OrbitShade.LinkLight.DOWN)
                        run {
                            // Drained first, then watched. `linkCheck` is a buffered channel and by this
                            // point it usually holds signals from the very events that got us here — the
                            // network dropping, the link dying. Polling it directly as the abandon
                            // condition made the wait return on its FIRST check every time, so the phone
                            // never heard the answer to its own solicit. Only a signal that arrives
                            // *during* the wait means the socket underneath it has gone stale.
                            while (linkCheck.tryReceive().isSuccess) { /* discard the backlog */ }
                            client.awaitAnnouncement(timeoutMs = 60_000) {
                                linkCheck.tryReceive().isSuccess
                            }
                        }
                    }
                    if (found == null) {
                        continue   // no laptop shouting; try again
                    }
                    val (peer, addr) = found
                    updateNotification("Connecting to ${peer.deviceName}…", OrbitShade.LinkLight.WORKING)
                    // Every address this peer might answer on, not just the one we heard it from — see
                    // the note on the second call below for the measurement that forced this.
                    for (cand in connectCandidates(addr, peer)) {
                        link = client.openLink(peer, cand) { dispatch(it) }
                        if (link?.isAlive == true) break
                        Log.i(TAG, "no link via $cand; trying the next advertised address")
                    }
                    if (link?.isAlive != true && remembered != null) {
                        // The remembered address did not work — the laptop moved, is off, or is
                        // on another network. Listen for an announcement now rather than spending
                        // the next pass on the same dead address.
                        Log.i(TAG, "remembered address failed; waiting for an announcement")
                        updateNotification("Looking for laptop…", OrbitShade.LinkLight.DOWN)
                        val heard = run {
                            // Drained first, then watched. `linkCheck` is a buffered channel and by this
                            // point it usually holds signals from the very events that got us here — the
                            // network dropping, the link dying. Polling it directly as the abandon
                            // condition made the wait return on its FIRST check every time, so the phone
                            // never heard the answer to its own solicit. Only a signal that arrives
                            // *during* the wait means the socket underneath it has gone stale.
                            while (linkCheck.tryReceive().isSuccess) { /* discard the backlog */ }
                            client.awaitAnnouncement(timeoutMs = 60_000) {
                                linkCheck.tryReceive().isSuccess
                            }
                        }
                        if (heard != null) {
                            for (cand in connectCandidates(heard.second, heard.first)) {
                                link = client.openLink(heard.first, cand) { dispatch(it) }
                                if (link?.isAlive == true) break
                                Log.i(TAG, "no link via $cand; trying the next advertised address")
                            }
                        }
                    }
                    if (link?.isAlive == true) {
                        updateNotification("Connected to ${peer.deviceName}", OrbitShade.LinkLight.UP)
                        OrbitBus.setLinkUp(true)
                        sendBattery()
                        // A cost report on connect rather than only every 15 minutes: the
                        // laptop's performance matrix is otherwise blank for a quarter of
                        // an hour after every reconnect, and on this phone reconnects are
                        // frequent (§3.4).
                        sendCost()
                        // Why phone→laptop clipboard is one tap and not automatic. Sent per
                        // session because the laptop keeps no state across a reconnect, and
                        // without it `orbitctl clip` shows a history full of laptop entries
                        // and nothing at all to explain the asymmetry.
                        runCatching { OrbitClipboard.announceLimits() }
                            .onFailure { Log.w(TAG, "could not send clipboard limits: ${it.message}") }
                        // Any SMS that arrived while the link was down goes out now. There is no
                        // resync path for received messages, so this is the only way they arrive.
                        runCatching { OrbitSms.flushUnsent(applicationContext) }
                            .onFailure { Log.w(TAG, "could not flush stored messages: ${it.message}") }
                        // Re-offer anything shared while the link was down, so the laptop
                        // can answer with an `accept.offset` and resume rather than restart.
                        runCatching { files.resumePersistedOutgoing() }
                            .onFailure { Log.w(TAG, "could not re-offer queued files: ${it.message}") }
                        // Ask what is playing on the laptop. The laptop pushes *changes*, so without
                        // asking once here the remote stays blank until the laptop happens to change
                        // track — which on a paused player never happens.
                        runCatching { OrbitDeskMedia.request() }
                            .onFailure { Log.w(TAG, "could not ask for laptop media: ${it.message}") }
                        // Media may have been ungrantable at boot and granted since; the
                        // grant does not restart the service, so retry on each connect.
                        if (media.unavailableReason != null) media.start(scope)
                    }
                }
                // Sleep for the heartbeat only when actually connected. A failed attempt gets a
                // short, growing backoff instead.
                //
                // This was a flat `delay(HEARTBEAT_MS)` regardless of outcome, which meant a
                // dropped link took up to **five minutes** to recover — and dropping is the normal
                // case (§3.4), so that was the common path, not the rare one. Observed directly:
                // restarting the daemon left the phone idle and disconnected with nothing in the
                // log, because it was sitting in this delay.
                if (link?.isAlive == true) {
                    backoffMs = FIRST_BACKOFF_MS
                    // Sliced, NOT one `delay(HEARTBEAT_MS)`.
                    //
                    // This was a single five-minute sleep, and that was the bug behind "the phone
                    // does not come back after changing networks": the link dies silently while the
                    // service is asleep, and nothing checks until the sleep ends. Moving between
                    // networks therefore cost up to five minutes of being disconnected with a
                    // notification still claiming "Connected".
                    //
                    // Waking on `linkCheck` also lets the connectivity callback below cut the sleep
                    // short, so a Wi-Fi change is noticed in about a second rather than by luck.
                    val until = System.currentTimeMillis() + HEARTBEAT_MS
                    var nextProbe = System.currentTimeMillis() + PROBE_INTERVAL_MS
                    while (scope.isActive && System.currentTimeMillis() < until) {
                        if (link?.isAlive != true) break
                        if (linkCheck.tryReceive().isSuccess) break

                        // Slicing the sleep fixed the case where the link *reports* itself dead.
                        // It does nothing for the worse case: a half-open connection, where the
                        // laptop is gone but no FIN or RST ever arrives. Every write still succeeds
                        // into the kernel's send buffer, `isAlive` stays true forever, and the phone
                        // sits there logging sends that go nowhere. Measured in exactly that state:
                        // the daemon had no socket on 5290 and no session, while the phone was still
                        // reporting `battery sent` every few seconds.
                        //
                        // So liveness is judged on what has been *received*. A Ping is sent
                        // periodically — the daemon already answers it — and if nothing at all has
                        // arrived within the grace period, the link is dead whatever it claims.
                        val now = System.currentTimeMillis()
                        if (now >= nextProbe) {
                            nextProbe = now + PROBE_INTERVAL_MS
                            link?.probe()
                        }
                        val silentFor = now - (link?.lastRxMs ?: now)
                        if (silentFor > SILENCE_LIMIT_MS) {
                            Log.w(TAG, "no reply for ${silentFor}ms despite a live-looking socket; " +
                                "treating the link as dead")
                            link?.close()
                            break
                        }
                        delay(LIVENESS_SLICE_MS)
                    }
                    if (link?.isAlive != true) {
                        // Say so immediately. A stale "Connected" notification is worse than no
                        // notification, because it stops the user looking.
                        updateNotification("Reconnecting…", OrbitShade.LinkLight.WORKING)
                        OrbitBus.setLinkUp(false)
                    // The laptop's media remote is a MediaSession on THIS phone. If it outlives the
                    // link it goes on eating the volume keys. See OrbitDeskMedia.onLinkLost.
                    OrbitDeskMedia.onLinkLost(applicationContext)
                        continue
                    }
                    sendBattery()
                } else {
                    backoffOrNetworkChange(backoffMs)
                    // Doubling, capped. Fast enough that a laptop coming back is picked up almost
                    // at once; bounded so a laptop that is off overnight is not retried every
                    // two seconds until the battery is flat.
                    backoffMs = (backoffMs * 2).coerceAtMost(MAX_BACKOFF_MS)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.d(TAG, "loop iteration failed: ${e.message}")
                backoffOrNetworkChange(backoffMs)
                backoffMs = (backoffMs * 2).coerceAtMost(MAX_BACKOFF_MS)
            }
        }
    }

    /**
     * Route one inbound plugin message.
     *
     * Runs on the reader thread. Only `notification` goes through [OrbitBus] — it is
     * handled by a different `Service` instance — and everything else is a direct call so
     * that ordering is preserved by construction (see [OrbitLink.onPlugin]).
     */
    private fun dispatch(pkt: Packet.PluginMessage) {
        val body = pkt.body as? JsonObject ?: run {
            Log.d(TAG, "plugin ${pkt.plugin}: body is not an object, ignored")
            return
        }
        when (pkt.plugin) {
            OrbitNotificationListener.PLUGIN ->
                if (!OrbitBus.deliver(pkt)) {
                    // Either the listener is not granted, or the bus buffer is full.
                    // Both are recoverable by the daemon re-sending; neither is fatal.
                    Log.d(TAG, "notification message undelivered (listener not bound?)")
                }
            OrbitClipboard.PLUGIN -> OrbitClipboard.onPacket(applicationContext, body)
            // Which actions this phone offers to Samsung Routines (and to the launcher's long-press
            // menu). The list is chosen on the laptop and published here, so changing it never needs
            // the APK reinstalling — see OrbitShortcuts.
            OrbitShortcuts.PLUGIN -> OrbitShortcuts.onPacket(applicationContext, body)
            // The laptop asking to be unlocked. Raises the card and nothing else — the decision is a
            // fingerprint, and this handler cannot approve anything on the user's behalf. An
            // unrecognised op is ignored rather than answered, so a malformed request cannot be turned
            // into a refusal that a real one was waiting for.
            OrbitUnlockNotifier.PLUGIN -> {
                val op = body["op"]?.let { (it as? kotlinx.serialization.json.JsonPrimitive)?.content }
                // Parsed once, for every op. The laptop correlates every reply by this id and drops a
                // reply without one, so it is not specific to any single request type.
                val id = (body["id"] as? kotlinx.serialization.json.JsonPrimitive)?.content
                    ?.toLongOrNull()
                when (op) {
                    // `challenge`, which is what `daemon/src/plugin/unlock.rs` actually sends. This was
                    // `ask` — a name invented on this side — and the symptom was a silent
                    // `unrecognised op challenge, ignored` on the phone while the laptop timed out. The
                    // fifth name mismatch at this boundary in one day, which is why the daemon's
                    // vocabulary was extracted wholesale rather than guessed at field by field.
                    "challenge" -> {
                        val nonce = (body["nonce"] as? kotlinx.serialization.json.JsonPrimitive)?.content
                        val host = (body["host"] as? kotlinx.serialization.json.JsonPrimitive)?.content
                        val user = (body["user"] as? kotlinx.serialization.json.JsonPrimitive)?.content
                        // "rohi-s on this-laptop" reads better on the card than either alone, and the
                        // design doc is explicit that this text is part of the security argument: the
                        // person tapping has to be able to tell whether they expected this.
                        val who = listOfNotNull(user, host).joinToString(" on ").ifBlank { "your laptop" }
                        if (nonce != null && id != null) {
                            OrbitUnlockNotifier.ask(applicationContext, id, nonce, who)
                        } else {
                            Log.w(TAG, "an unlock request arrived without a nonce or an id")
                        }
                    }
                    // Enrolment. Generating the key can touch the keystore and StrongBox, so it is not
                    // done on the reader thread.
                    "enroll" -> scope.launch {
                        val pub = OrbitUnlockKey.enroll()
                        OrbitBus.offer(
                            OrbitUnlockNotifier.PLUGIN,
                            kotlinx.serialization.json.buildJsonObject {
                                put("op", "enrolled")
                                // **Echo the request id.** The laptop correlates every reply by id and
                                // silently drops one without it — which is exactly what happened the
                                // first time: the phone generated the key perfectly and the laptop
                                // reported "the phone did not answer within 20s", with the only trace a
                                // debug line saying "an unlock packet with no request id; ignored".
                                id?.let { put("id", kotlinx.serialization.json.JsonPrimitive(it)) }
                                if (pub != null) {
                                    // `publicKey`, camelCase, because that is what `daemon/src/plugin/unlock.rs`
                                    // reads. Sending `public_key` produced "the phone sent no public
                                    // key" — the fourth silent mismatch at this language boundary in one
                                    // day, after the SPKI encoding, the NUL in the domain separator and
                                    // the missing request id. `OrbitUnlockWireTest` pins the names now.
                                    put("publicKey", kotlinx.serialization.json.JsonPrimitive(pub))
                                } else {
                                    put(
                                        "error",
                                        kotlinx.serialization.json.JsonPrimitive(
                                            "could not create a fingerprint-gated key on this phone",
                                        ),
                                    )
                                }
                            },
                        )
                    }
                    "revoke" -> scope.launch { OrbitUnlockKey.revoke() }
                    // The laptop giving up on a request: take the card away rather than leaving a
                    // prompt that can now only fail.
                    "cancel" -> OrbitUnlockNotifier.dismiss(applicationContext)
                    else -> Log.d(TAG, "unlock: unrecognised op $op, ignored")
                }
            }
            // Cheap and synchronous like the clipboard above: it parses a small object and sets a flow.
            OrbitRoom.PLUGIN -> OrbitRoom.onPacket(body)
            OrbitMedia.PLUGIN -> media.handleInbound(body)
            OrbitFileTransfer.PLUGIN -> files.handleInbound(body)
            // Reading the SMS provider and resolving contact names both touch disk, so this is not
            // done on the reader thread — unlike the handlers above, which are cheap.
            OrbitNotes.PLUGIN -> scope.launch {
                runCatching { OrbitNotes.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "notes handler threw: ${it.message}") }
            }
            OrbitCommands.PLUGIN -> scope.launch {
                runCatching { OrbitCommands.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "commands handler threw: ${it.message}") }
            }
            OrbitPhotos.PLUGIN -> scope.launch {
                runCatching { OrbitPhotos.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "photos handler threw: ${it.message}") }
            }
            OrbitFindMe.PLUGIN -> scope.launch {
                runCatching { OrbitFindMe.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "findme handler threw: ${it.message}") }
            }
            OrbitSms.PLUGIN -> scope.launch {
                runCatching { OrbitSms.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "sms handler threw: ${it.message}") }
            }
            OrbitDeskMedia.PLUGIN -> scope.launch {
                runCatching { OrbitDeskMedia.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "deskmedia handler threw: ${it.message}") }
                // The second consumer of the same packet, and it has to be reached from here: this
                // branch is a direct call rather than an [OrbitBus.inbound] emission, so there is no
                // flow for the interface to subscribe to. [OrbitDeskMedia] reduces the packet to the
                // one player a MediaSession can publish; the Media tab needs the whole list, to offer
                // a choice when two sources are playing at once. Run second, and separately caught, so
                // neither reader can cost the other its update.
                runCatching { dev.orbit.companion.ui.DeskPlayers.onPacket(body) }
                    .onFailure { Log.w(TAG, "deskmedia source list threw: ${it.message}") }
            }
            // Not on the reader thread: starting playback opens a second TLS connection and an
            // AudioTrack, and the reader thread is what every other plugin's ordering depends on.
            OrbitDeskAudio.PLUGIN -> scope.launch {
                runCatching { OrbitDeskAudio.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "deskaudio handler threw: ${it.message}") }
            }
            OrbitScreenMirror.PLUGIN -> scope.launch {
                runCatching { OrbitScreenMirror.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "screenmirror handler threw: ${it.message}") }
            }
            OrbitCallAudio.PLUGIN -> scope.launch {
                runCatching { OrbitCallAudio.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "callaudio handler threw: ${it.message}") }
            }
            OrbitLinks.PLUGIN -> scope.launch {
                runCatching { OrbitLinks.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "links handler threw: ${it.message}") }
            }
            // Not on the reader thread: starting an advertiser goes through a binder call to the
            // Bluetooth stack, and OrbitBeacon reports its result back over the link, which suspends.
            OrbitBeacon.PLUGIN -> scope.launch {
                runCatching { OrbitBeacon.onPacket(applicationContext, body) }
                    .onFailure { Log.w(TAG, "beacon handler threw: ${it.message}") }
            }
            OrbitCost.PLUGIN ->
                if (body.str("op") == "request") sendCost()
                else Log.d(TAG, "plugin-cost: ignoring op '${body.str("op")}'")
            // The two plugins whose only consumer is the interface. Handled on the reader thread like the
            // cheap ones above — both are a parse into a StateFlow with no I/O, and a coroutine hop would
            // add a thread switch to a hundred bytes of JSON. Neither goes through [OrbitBus.inbound]:
            // that flow has replay = 0, so a snapshot would be dropped whenever no screen happened to be
            // composed, and `battery-laptop` only sends on *change* — the next one could be an hour away.
            dev.orbit.companion.ui.LaptopBattery.PLUGIN ->
                dev.orbit.companion.ui.LaptopBattery.onPacket(body)
            dev.orbit.companion.ui.WatchClient.PLUGIN ->
                dev.orbit.companion.ui.WatchClient.onPacket(body)
            // The laptop's Do Not Disturb, for the row on Home. Same shape and reason as the battery.
            dev.orbit.companion.ui.LaptopDnd.PLUGIN ->
                dev.orbit.companion.ui.LaptopDnd.onPacket(body)
            // PROTOCOL.md: an unrecognised plugin is a log line, never an error. That is
            // what lets the daemon ship a plugin before the phone learns it (§1.3).
            else -> Log.i(TAG, "no handler for plugin '${pkt.plugin}'")
        }
    }

    /** PROTOCOL.md: a cost report on request, and on a 15-minute timer. */
    private suspend fun costTimer() {
        while (scope.isActive) {
            delay(OrbitCost.REPORT_INTERVAL_MS)
            if (link?.isAlive == true) sendCost()
        }
    }

    private fun sendCost() {
        runCatching { OrbitBus.offer(OrbitCost.PLUGIN, OrbitCost.report()) }
            .onFailure { Log.w(TAG, "cost report failed: ${it.message}") }
    }

    /** Read battery fresh from the system and send it. Never cached (§3.4). */
    private fun sendBattery() {
        val l = link ?: return
        if (!l.isAlive) return
        val bm = getSystemService(Context.BATTERY_SERVICE) as BatteryManager
        val pct = bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
        val status = registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val charging = status?.getIntExtra(BatteryManager.EXTRA_STATUS, -1)
            ?.let { it == BatteryManager.BATTERY_STATUS_CHARGING ||
                    it == BatteryManager.BATTERY_STATUS_FULL }
        val tempTenths = status?.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, -1) ?: -1

        val body = buildJsonObject {
            put("capacity_pct", pct)
            if (charging != null) put("charging", charging)
            if (tempTenths > 0) put("temperature_c", tempTenths / 10.0)
        }
        l.send(Packet.PluginMessage("battery-phone", body))
        Log.i(TAG, "battery sent: $pct% charging=$charging")
    }

    /**
     * The one notification. Built by [OrbitShade], which also owns its actions — see that file for
     * why three separate ongoing notifications became this one, and why a fourth action cannot join it.
     */
    private fun notification(text: String, light: OrbitShade.LinkLight): Notification =
        OrbitShade.build(this, text, light)

    private fun updateNotification(text: String, light: OrbitShade.LinkLight) {
        getSystemService(NotificationManager::class.java)
            .notify(NOTIF_ID, notification(text, light))
    }
}
