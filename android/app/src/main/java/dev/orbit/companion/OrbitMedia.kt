package dev.orbit.companion

import android.content.Context
import android.graphics.Bitmap
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaController
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.add
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * `media` - T6, PROJECT_PLAN section 6.
 *
 * State flows phone to laptop, commands flow laptop to phone, over `MediaSessionManager`.
 * No audio is captured: section 6 cuts audio-capture-based handoff from scope entirely,
 * and this plugin works on metadata alone, which is why it works with every player rather
 * than only the ones that have not opted out.
 *
 * ## One permission, two features
 *
 * `MediaSessionManager.getActiveSessions()` requires a `ComponentName` of an *enabled
 * notification listener* and throws `SecurityException` otherwise. There is no separate
 * media permission and no way to ask for one. So this class is gated on the same grant as
 * [OrbitNotificationListener], passes that listener's component name, and - when the grant
 * is missing - reports [unavailableReason] rather than registering anything. Section 3.2's
 * rule: a feature that cannot run says why, instead of failing mysteriously.
 *
 * ## The decision that keeps this cheap
 *
 * Position is sent as a `(position_ms, position_at)` **pair**, never as a value that gets
 * refreshed. A progress bar moves ~30 times a second; a phone pushing its position that
 * often would spend ~100 KB/minute drawing a line, which is exactly the kind of cost
 * section 4 exists to catch. Instead the position goes out once per real change and the
 * laptop extrapolates from the timestamp. Idle cost for a moving progress bar is zero.
 */
class OrbitMedia(private val ctx: Context) {

    companion object {
        private const val TAG = "OrbitMedia"
        const val PLUGIN = "media"

        /**
         * Minimum gap between two `state` emissions.
         *
         * `MediaController.Callback` is chatty: a single track change fires metadata,
         * playback-state and sometimes audio-info callbacks, and a seek gesture in the
         * player app fires a state callback per frame of the drag. PROTOCOL.md's budget
         * is ~2/sec, and the cost of exceeding it is paid on the phone's radio.
         */
        private const val DEBOUNCE_MS = 500L

        /** PROTOCOL.md: album art is a downscaled PNG of at most 64 KiB. */
        private const val ART_MAX_BYTES = 64 * 1024
        private const val ART_MAX_DIMEN = 320

        /**
         * The `mute` op — BACKLOG #62, and the same body in both directions.
         *
         * `daemon/src/protocol/mute.rs` is the definition and its module note is the argument; this
         * is the phone's end of it. Kept spelled the same way on purpose: the laptop sends exactly
         * what this phone sends when it mutes the laptop, because "mute the source" is one request
         * pointed either way.
         */
        const val OP_MUTE = "mute"

        /**
         * Spellings of `scope` that mean the machine's own output.
         *
         * The same three the Rust parser takes, and for the same reason it gives — `deskmedia`'s
         * older `volume` op already accepted all three, and an op that took a narrower set than its
         * neighbour is a trap for whoever writes the next client.
         */
        private val MASTER_ALIASES = setOf("master", "system", "output")

        /**
         * Read a `mute` body, or say why it cannot be honoured.
         *
         * A mirror of `mute::parse` in the daemon, refusals included, and it is a separate pure
         * function so it can be tested without a phone — see `OrbitMediaMuteTest`.
         *
         * The one place it is deliberately *stricter* than [bool]: `booleanOrNull` in
         * kotlinx-serialization reads the **string** `"true"` as true, because it only looks at the
         * content. The Rust side refuses a quoted boolean, so this does too. Otherwise a peer with a
         * stringly-typed serialiser would be silently accepted here and rejected there, which is the
         * worst kind of protocol divergence: it works on one link and not the next.
         */
        fun parseMute(body: JsonObject): Result<Boolean> {
            val op = body.str("op").orEmpty()
            if (op != OP_MUTE) return refuse("not a mute op ('$op')")
            // Absent means master: that is the only thing this op has ever done, so an older client
            // omitting the field is asking for exactly it.
            val scope = body.str("scope") ?: "master"
            if (scope !in MASTER_ALIASES) {
                return refuse(
                    "scope '$scope' has no real mute — only 'master' does. A player's mute would " +
                        "have to be faked from its level, which is what this op exists to replace."
                )
            }
            val muted = (body["muted"] as? JsonPrimitive)
                ?.takeIf { !it.isString }
                ?.booleanOrNull
                // Not defaulted. Either default is a guess that makes noise or silence unasked, and
                // this op is absolute rather than a toggle for the same reason the relays are.
                ?: return refuse(
                    "a mute needs an explicit `muted` boolean; this op is absolute, not a toggle"
                )
            return Result.success(muted)
        }

        private fun refuse(why: String): Result<Boolean> =
            Result.failure(IllegalArgumentException(why))
    }

    /** Null when media state is available; a human-readable reason otherwise. */
    @Volatile
    var unavailableReason: String? = "not started"
        private set

    private var msm: MediaSessionManager? = null
    private var thread: HandlerThread? = null
    private var handler: Handler? = null

    /**
     * Coalescing wake-up for the emitter.
     *
     * `CONFLATED` is the whole debounce mechanism: a burst of twenty callbacks leaves one
     * token, the emitter takes it, emits, then sleeps [DEBOUNCE_MS]. Between bursts the
     * emitter is suspended on an empty channel, so an idle phone with a paused player
     * costs nothing - which a 500 ms polling loop would not.
     */
    private val wake = Channel<Unit>(Channel.CONFLATED)

    private val controllers = mutableListOf<MediaController>()
    private val callbacks = HashMap<MediaController, MediaController.Callback>()

    /**
     * Stable wire key per session, in PROTOCOL.md's `package/index` shape.
     *
     * Keyed on the session token rather than on position in `getActiveSessions()`, whose
     * order changes as players come and go. A key that shifted under the laptop would
     * make every command address the wrong player and would re-send album art on each
     * reorder.
     */
    private val keys = HashMap<android.media.session.MediaSession.Token, String>()
    private val perPackageSeq = HashMap<String, Int>()

    /**
     * Which `(key, track)` pair the laptop already has art for.
     *
     * PROTOCOL.md says art goes "once per `key` change". Taken literally that would mean
     * once per *session*, which freezes the first track's cover for the rest of the
     * album - so the trigger here is a change of key **or** of the track identity within
     * it. The daemon caches by key and re-injects when we omit the field, so omitting is
     * cheap and re-sending on a real track change is correct.
     */
    private val artSentFor = HashMap<String, String>()

    /**
     * Why the last mute did not take, or null.
     *
     * Carried on the next `state` packet as `music_mute_error` and cleared by the next mute that
     * works. It exists because the one plausible failure here is not a bug the laptop can fix: some
     * builds refuse a stream mute with a `SecurityException`, and a mute button that does nothing
     * with no reason given is indistinguishable from a dead link. `PhoneAudio::error` on the daemon
     * side is the other end of this field, and `orbitctl media` prints it.
     */
    @Volatile
    private var muteError: String? = null

    private val sessionsListener =
        MediaSessionManager.OnActiveSessionsChangedListener { list ->
            runCatching { rebind(list ?: emptyList()) }
                .onFailure { Log.w(TAG, "rebind failed: ${it.message}") }
        }

    // -----------------------------------------------------------------------
    // Lifecycle
    // -----------------------------------------------------------------------

    /** Returns true if media state is live. On false, read [unavailableReason]. */
    fun start(outer: CoroutineScope): Boolean {
        if (!OrbitNotificationListener.isGranted(ctx)) {
            unavailableReason = "notification access is not granted - " +
                "MediaSessionManager.getActiveSessions() is gated on the same grant. " +
                "Settings > Notifications > Special access > Notification access > Orbit"
            Log.i(TAG, unavailableReason!!)
            return false
        }

        val manager = ctx.getSystemService(Context.MEDIA_SESSION_SERVICE) as? MediaSessionManager
        if (manager == null) {
            unavailableReason = "this device has no MediaSessionManager"
            return false
        }
        msm = manager

        // A dedicated Looper thread, not the main one. MediaController callbacks arrive on
        // whatever Looper is handed over, and album-art PNG encoding on the main thread of
        // a foreground service is how a 2.5 GiB phone earns a visible stall.
        val t = HandlerThread("orbit-media").also { it.start() }
        thread = t
        val h = Handler(t.looper)
        handler = h

        val component = OrbitNotificationListener.component(ctx)
        return try {
            manager.addOnActiveSessionsChangedListener(sessionsListener, component, h)
            rebind(manager.getActiveSessions(component))
            unavailableReason = null
            outer.launch { emitLoop() }
            Log.i(TAG, "media watcher started with ${controllers.size} session(s)")
            true
        } catch (e: SecurityException) {
            // Reachable even after isGranted(): the user can revoke the grant between the
            // check and the call, and the enabled-listener list can lag the real state.
            unavailableReason = "MediaSessionManager refused: ${e.message}"
            Log.w(TAG, unavailableReason!!)
            false
        } catch (e: Exception) {
            unavailableReason = "media watcher failed to start: ${e.message}"
            false
        }
    }

    fun stop() {
        runCatching { msm?.removeOnActiveSessionsChangedListener(sessionsListener) }
        synchronized(controllers) {
            for (c in controllers) callbacks[c]?.let { runCatching { c.unregisterCallback(it) } }
            controllers.clear()
            callbacks.clear()
        }
        runCatching { thread?.quitSafely() }
        thread = null
        handler = null
        msm = null
        unavailableReason = "stopped"
    }

    /**
     * Attach to the current session set, detaching from the ones that went away.
     *
     * The per-controller callback is what makes the position pair correct: without it we
     * would only learn about a pause when something else happened to poke us, and the
     * laptop would keep extrapolating a paused track forward.
     */
    private fun rebind(list: List<MediaController>) {
        val h = handler ?: return
        synchronized(controllers) {
            for (old in controllers) {
                if (list.none { it.sessionToken == old.sessionToken }) {
                    callbacks.remove(old)?.let { runCatching { old.unregisterCallback(it) } }
                }
            }
            val kept = controllers.filter { old ->
                list.any { it.sessionToken == old.sessionToken }
            }
            controllers.clear()
            controllers.addAll(kept)

            for (c in list) {
                if (controllers.any { it.sessionToken == c.sessionToken }) continue
                val cb = object : MediaController.Callback() {
                    override fun onMetadataChanged(metadata: MediaMetadata?) = tickle()
                    override fun onPlaybackStateChanged(state: PlaybackState?) = tickle()
                    override fun onAudioInfoChanged(info: MediaController.PlaybackInfo) = tickle()
                    override fun onSessionDestroyed() {
                        // The session is gone. The manager listener fires too, but not
                        // always promptly, and a destroyed controller throws on every read.
                        synchronized(controllers) {
                            controllers.removeAll { it.sessionToken == c.sessionToken }
                            callbacks.remove(c)
                        }
                        tickle()
                    }
                }
                runCatching {
                    c.registerCallback(cb, h)
                    controllers.add(c)
                    callbacks[c] = cb
                }.onFailure { Log.d(TAG, "could not attach to ${c.packageName}: ${it.message}") }
            }
        }
        tickle()
    }

    private fun tickle() {
        wake.trySend(Unit)
    }

    private suspend fun emitLoop() {
        while (true) {
            // Suspends here until something actually changed. A polling loop would wake
            // the CPU twice a second forever to discover that a paused player is still
            // paused, which is the cost this plugin is supposed to be measuring.
            wake.receive()
            runCatching { emitState() }.onFailure { Log.w(TAG, "emit failed: ${it.message}") }
            // The rate cap. Anything arriving during this window collapses into the single
            // token the conflated channel holds, so a seek drag becomes two packets.
            delay(DEBOUNCE_MS)
        }
    }

    // -----------------------------------------------------------------------
    // Phone to laptop
    // -----------------------------------------------------------------------

    private fun emitState() {
        val snapshot = synchronized(controllers) { controllers.toList() }
        val body = buildJsonObject {
            put("op", "state")
            put("sessions", buildJsonArray {
                for (c in snapshot) sessionObject(c)?.let { add(it) }
            })
            // ── This phone's own music output, riding along (BACKLOG #62) ────────────
            //
            // On the state packet rather than in a plugin of its own, because it is three numbers
            // that change when the media state changes and the debounce above is already the right
            // rate for them. A second plugin would have needed its own emitter, its own cost entry
            // and its own note about why it was not this one.
            //
            // Deliberately *not* the session's `PlaybackInfo` volume: that is the player's idea of
            // its own level and has no mute bit, which is the whole reason this item exists. This is
            // the device's STREAM_MUSIC — the thing the phone's own volume keys drive, and the thing
            // that decides whether sound leaves the speaker.
            //
            // Fields are omitted rather than faked when AudioManager cannot be reached; the daemon
            // leaves an absent flag absent instead of turning it into `false`.
            val am = audio()
            if (am != null) {
                runCatching {
                    put("music_muted", am.isStreamMute(AudioManager.STREAM_MUSIC))
                    put("music_volume", am.getStreamVolume(AudioManager.STREAM_MUSIC))
                    put("music_volume_max", am.getStreamMaxVolume(AudioManager.STREAM_MUSIC))
                }.onFailure { Log.d(TAG, "could not read the music stream: ${it.message}") }
            }
            // Always present, empty when there is nothing wrong: the daemon clears its copy from the
            // field's absence, so sending it only on failure would leave a stale error on screen.
            put("music_mute_error", muteError.orEmpty())
        }
        // Lossy on purpose: a state snapshot is a complete replacement for the previous
        // one, so if the socket is congested, dropping this and sending the next is
        // strictly better than queueing a stale one behind it.
        OrbitBus.offer(PLUGIN, body)
    }

    private fun sessionObject(c: MediaController): JsonObject? = try {
        val md = c.metadata
        val ps = c.playbackState
        val key = keyFor(c)

        buildJsonObject {
            put("key", key)
            put("package", c.packageName)
            put("app_name", appName(c.packageName))
            md?.getString(MediaMetadata.METADATA_KEY_TITLE)?.let { put("title", it) }
            md?.getString(MediaMetadata.METADATA_KEY_ARTIST)?.let { put("artist", it) }
            md?.getString(MediaMetadata.METADATA_KEY_ALBUM)?.let { put("album", it) }

            // A live stream reports -1 or 0 for duration. Sending that would give the
            // laptop a progress bar of length zero rather than no progress bar at all.
            md?.getLong(MediaMetadata.METADATA_KEY_DURATION)
                ?.takeIf { it > 0 }?.let { put("duration_ms", it) }

            if (ps != null) {
                put("position_ms", ps.position)
                put("position_at", positionAtUnixMs(ps))
            }
            put("playing", ps?.state == PlaybackState.STATE_PLAYING)
            put("can_seek", ps != null && (ps.actions and PlaybackState.ACTION_SEEK_TO) != 0L)

            val info = try { c.playbackInfo } catch (e: Exception) { null }
            if (info != null && info.maxVolume > 0) {
                put("volume", info.currentVolume)
                put("volume_max", info.maxVolume)
            }

            // Track identity, not track title: two tracks can share a title, and a
            // MEDIA_ID is what the player itself uses to mean "a different thing".
            val trackId = md?.getString(MediaMetadata.METADATA_KEY_MEDIA_ID)
                ?: listOfNotNull(
                    md?.getString(MediaMetadata.METADATA_KEY_TITLE),
                    md?.getString(MediaMetadata.METADATA_KEY_ARTIST),
                    md?.getString(MediaMetadata.METADATA_KEY_ALBUM),
                ).joinToString(" ")
            if (trackId.isNotEmpty() && artSentFor[key] != trackId) {
                art(md)?.let {
                    put("art_png_b64", it)
                    // Recorded only on success, so a failed encode retries next time
                    // rather than permanently marking this track as "art already sent".
                    artSentFor[key] = trackId
                }
            }
        }
    } catch (e: Exception) {
        // A controller whose session died between the snapshot and the read throws on
        // every getter. Dropping it from this state packet is correct; the next
        // OnActiveSessionsChanged removes it for good.
        Log.d(TAG, "skipping ${c.packageName}: ${e.message}")
        null
    }

    /**
     * Convert `PlaybackState.getLastPositionUpdateTime()` into Unix milliseconds.
     *
     * This is the trap in the whole plugin. `lastPositionUpdateTime` is on the
     * `SystemClock.elapsedRealtime()` timebase - milliseconds since boot - while
     * PROTOCOL.md's `position_at` is Unix milliseconds. Sending the raw value would give
     * the laptop a timestamp somewhere in January 1970, and its extrapolation would
     * immediately clamp the progress bar to the end of the track.
     */
    private fun positionAtUnixMs(ps: PlaybackState): Long {
        val stamp = ps.lastPositionUpdateTime
        if (stamp <= 0L) return System.currentTimeMillis()
        val ageMs = (SystemClock.elapsedRealtime() - stamp).coerceAtLeast(0L)
        return System.currentTimeMillis() - ageMs
    }

    private fun art(md: MediaMetadata?): String? {
        val bmp: Bitmap = md?.getBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART)
            ?: md?.getBitmap(MediaMetadata.METADATA_KEY_ART)
            ?: md?.getBitmap(MediaMetadata.METADATA_KEY_DISPLAY_ICON)
            ?: return null
        return OrbitImages.toBase64Png(bmp, ART_MAX_DIMEN, ART_MAX_BYTES)
    }

    private val appNames = HashMap<String, String>()

    private fun appName(pkg: String): String = appNames.getOrPut(pkg) {
        try {
            val pm = ctx.packageManager
            pm.getApplicationLabel(pm.getApplicationInfo(pkg, 0)).toString()
        } catch (e: Exception) {
            pkg
        }
    }

    private fun keyFor(c: MediaController): String = keys.getOrPut(c.sessionToken) {
        val n = perPackageSeq[c.packageName] ?: 0
        perPackageSeq[c.packageName] = n + 1
        "${c.packageName}/$n"
    }

    // -----------------------------------------------------------------------
    // Laptop to phone
    // -----------------------------------------------------------------------

    /**
     * `{ "op": "command", ... }` or `{ "op": "mute", "scope": "master", "muted": bool }`.
     *
     * Two ops rather than one because they address different things: a command drives a *player*
     * through its `MediaController`, a mute drives the *device's* music stream. Sending a mute as
     * `command volume 0` was the obvious cheap alternative and is exactly what #62 exists to stop —
     * see [OP_MUTE].
     */
    fun handleInbound(body: JsonObject) {
        when (val op = body.str("op")) {
            "command" -> command(body)
            OP_MUTE -> mute(body)
            else -> Log.d(TAG, "ignoring unrecognised op '$op'")
        }
    }

    /**
     * Mute or unmute this phone's music stream, leaving its level alone.
     *
     * ## Read before write, and why that is not just tidiness
     *
     * `adjustStreamVolume(…, ADJUST_MUTE, 0)` is **reference counted per client**, not absolute:
     * two mutes and one unmute from the same app leave the stream muted, and the count is not
     * readable. Since the op is absolute by design, a repeat has to be a no-op — so the current
     * state is read first and the adjust is only issued when it actually differs. Without that, a
     * laptop that sends `mute true` twice (two surfaces, or one retry after a reconnect) would need
     * two unmutes to come back, and the second surface's single unmute would look ignored.
     *
     * ## What the caller is not told, and cannot be
     *
     * Android releases this app's mute when its process dies, so a mute does not outlive
     * `OrbitService`. That is Android's contract and not something worth fighting; the next `state`
     * packet reports `music_muted: false` honestly, and the laptop's glyph follows it.
     *
     * A mute made from the phone's own volume keys is likewise not *announced* — there is no public
     * callback for a stream mute — so the laptop learns about it on the next media event rather than
     * at once. Polling for it would cost a wake-up every half second to discover that nothing
     * changed, which is the cost this plugin's whole design is about not paying.
     */
    private fun mute(body: JsonObject) {
        val want = parseMute(body).getOrElse { e ->
            // §3.2: a body that cannot be honoured says why. Silently dropping it is how "the button
            // does nothing" becomes unexplainable from either end.
            Log.w(TAG, "refusing a mute: ${e.message}")
            return
        }
        val am = audio()
        if (am == null) {
            muteError = "this device has no AudioManager"
            tickle()
            return
        }
        try {
            val already = am.isStreamMute(AudioManager.STREAM_MUSIC)
            if (already != want) {
                am.adjustStreamVolume(
                    AudioManager.STREAM_MUSIC,
                    if (want) AudioManager.ADJUST_MUTE else AudioManager.ADJUST_UNMUTE,
                    // No flags: FLAG_SHOW_UI would put the system's volume panel on screen for
                    // something the user did on the laptop, over whatever they were looking at.
                    0,
                )
            }
            muteError = null
            Log.i(TAG, "the laptop asked to ${if (want) "mute" else "unmute"} this phone's music")
        } catch (e: SecurityException) {
            // Reachable: on some builds a stream mute needs notification-policy access. Reported
            // rather than swallowed — this is the string the laptop shows.
            muteError = "Android refused the mute: ${e.message}"
            Log.w(TAG, muteError!!)
        } catch (e: Exception) {
            muteError = "the mute failed: ${e.message}"
            Log.w(TAG, muteError!!)
        }
        // Either way: the laptop's glyph is drawn from `music_muted`, so it has to hear what actually
        // happened rather than assume the request took.
        tickle()
    }

    private fun audio(): AudioManager? =
        runCatching { ctx.getSystemService(AudioManager::class.java) }.getOrNull()

    /** `{ "op": "command", "key": ..., "action": ..., "value": ... }`. */
    private fun command(body: JsonObject) {
        val action = body.str("action") ?: return
        val value = body.long("value")
        val c = resolve(body.str("key")) ?: run {
            Log.w(TAG, "command '$action': no session matches key=${body.str("key")}")
            return
        }

        try {
            val tc = c.transportControls
            when (action) {
                "play" -> tc.play()
                "pause" -> tc.pause()
                "toggle" ->
                    if (c.playbackState?.state == PlaybackState.STATE_PLAYING) tc.pause()
                    else tc.play()
                "next" -> tc.skipToNext()
                "previous" -> tc.skipToPrevious()
                "stop" -> tc.stop()
                "seek" ->
                    if (value != null) tc.seekTo(value)
                    else Log.w(TAG, "seek without a value is not a seek")
                // setVolumeTo, not adjustVolume: PROTOCOL.md defines `value` as an
                // absolute index, and a relative adjust would drift out of step with the
                // laptop's slider the first time a packet was dropped.
                "volume" ->
                    if (value != null) c.setVolumeTo(value.toInt(), 0)
                    else Log.w(TAG, "volume without a value is not a volume change")
                else -> Log.d(TAG, "ignoring unrecognised action '$action'")
            }
            // Report the result rather than waiting for the callback to happen to fire:
            // some players update their PlaybackState lazily, and the laptop's button
            // should not appear stuck.
            tickle()
        } catch (e: Exception) {
            Log.w(TAG, "command '$action' on ${c.packageName} failed: ${e.message}")
        }
    }

    /**
     * Find the controller a command addresses.
     *
     * PROTOCOL.md allows `key` to be omitted to mean "whichever session is currently
     * playing". Preferring the playing session over simply the first one is what makes a
     * laptop pause button pause the podcast instead of the music app that has held a
     * dormant session since this morning.
     */
    private fun resolve(key: String?): MediaController? {
        val snapshot = synchronized(controllers) { controllers.toList() }
        if (key != null) return snapshot.firstOrNull { keyFor(it) == key }
        return snapshot.firstOrNull { it.playbackState?.state == PlaybackState.STATE_PLAYING }
            ?: snapshot.firstOrNull()
    }
}
