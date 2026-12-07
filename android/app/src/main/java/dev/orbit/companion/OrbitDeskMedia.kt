package dev.orbit.companion

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.media.MediaMetadata
import android.media.VolumeProvider
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Handler
import android.os.Looper
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put
import dev.orbit.companion.ui.DeskPlayers

/**
 * The *laptop's* media players, controlled from the phone.
 *
 * The mirror image of [OrbitMedia], which reads this phone's sessions and sends them the other way. The
 * laptop publishes its MPRIS players — Firefox, VLC, Spotify, anything — and this turns the active one into
 * a remote on the phone.
 *
 * ## Why a MediaSession and not a plain notification
 *
 * The first version was an ordinary notification with three action buttons. It worked, and it was
 * invisible: Orbit posts notes, links and command launchers too, so Android's ranker auto-bundled the lot
 * into one collapsed "Orbit" group and the remote's buttons ended up behind a chevron nobody would think
 * to tap. Verified on the real device — the notification existed, with its three actions, and could not be
 * reached.
 *
 * Publishing a `MediaSession` instead puts the remote in the system's media area, the same strip that
 * shows whatever the phone itself is playing. That is where a person looks for transport controls, it
 * cannot be bundled away, and it arrives with a working seek bar and lock-screen controls for free.
 *
 * ## Volume keys reach the laptop, and reach only its system volume
 *
 * The session declares remote playback with a [VolumeProvider], so while it is the active session the
 * phone's physical volume keys adjust the **laptop's master output** — nothing else. This is how any
 * remote-playback session behaves (a cast target does the same), and it is the difference between a
 * remote you can use without looking and one you cannot.
 *
 * The laptop's *per-player* volume is deliberately not on this path. It is a separate `volume` op with no
 * `scope: master`, kept for the media-controls UI to use next to the transport buttons, on the user's
 * decision: "lets keep the system volume only in the volume bar of android, if we have media player
 * volume control, we will keep that separately in the UI with media controls". One slider labelled with
 * the laptop that sometimes meant the machine and sometimes meant one player was the confusion behind
 * "the volume bar still looks broken".
 */
object OrbitDeskMedia {

    const val PLUGIN = "deskmedia"
    private const val TAG = "OrbitDeskMedia"
    private const val CHANNEL = "orbit-deskmedia"
    private const val NOTIF_ID = 46

    /**
     * Volume is a 0.0–1.0 float on the wire; the session wants integer steps.
     *
     * Twenty, so that one step is 5% — and *one step is exactly what one key press applies*. That
     * equality is the whole point of the number, and it is load-bearing rather than cosmetic.
     *
     * Android's `MediaSessionRecord` does not wait to be told what a key press did. It shows an
     * *optimistic* level of `currentVolume + direction` — where `direction` is ±1, always one step of
     * *this* scale — and keeps showing it until the provider publishes a real level or
     * `OPTIMISTIC_VOLUME_TIMEOUT` (1 s) expires. So the panel's step size is fixed at one, and the only
     * way for the panel to move by what the laptop actually did is for a press to move the laptop by one
     * step too.
     *
     * With 100 steps and a press of five (`VOLUME_STEPS / 20`) they disagreed by a factor of five, which
     * is the reported bug. Measured from 0.50 on this phone, one press of volume-up: the panel drew 51%
     * for 733 ms while the laptop was already at 55%, then animated 52.1 → 53.7 → 54.2 → 54.8% over the
     * next ~270 ms to land on the truth. Twenty steps make the optimistic 51% *be* the answer.
     *
     * The cost is the panel slider's own granularity, which is now 5% rather than 1%. That is a fair
     * trade: it is still finer than the phone's own media slider (15 steps on this device), and the fine
     * control is the in-app slider on the home screen, which sends a full float and is not quantised.
     */
    private const val VOLUME_STEPS = 20

    /**
     * How long a volume the phone set itself outranks the laptop's report of one.
     *
     * The round trip measured on this link is ~180 ms per press, so this covers several presses in a
     * row; it is short enough that a change made *on the laptop* (or by a call ducking it) still shows
     * up on the slider almost at once.
     */
    private const val VOLUME_ECHO_GUARD_MS = 1500L

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val main = Handler(Looper.getMainLooper())

    private const val PREFS = "orbit-deskmedia"
    private const val KEY_VOLUME_KEYS = "volume_keys"

    /**
     * Whether this card offers a volume slider in the phone's volume panel — and therefore takes the
     * hardware volume keys while it is the active session.
     *
     * Off by default, and the default is the whole point. Declaring remote playback is what makes Android
     * show a separate slider for the laptop in the expanded volume panel, which is genuinely wanted; it is
     * also, unavoidably, what routes the physical volume buttons to the laptop. Android offers no way to
     * have the slider without the keys — they are the same declaration.
     *
     * So it is a choice rather than a default. Enabled once from the laptop with `orbitctl dm volumekeys
     * on`, because the laptop is where someone notices they want it.
     */
    fun volumeKeysEnabled(ctx: Context): Boolean =
        ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getBoolean(KEY_VOLUME_KEYS, false)

    fun setVolumeKeys(ctx: Context, on: Boolean) {
        ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .edit().putBoolean(KEY_VOLUME_KEYS, on).commit()
        // Rebuilt immediately, so the change is visible in the panel without waiting for the laptop to
        // send another state update.
        current?.let { p -> main.post { publish(ctx, p) } }
        Log.i(TAG, "laptop volume slider ${if (on) "on" else "off"}")
    }

    private data class Player(
        val id: String,
        val identity: String,
        val status: String,
        val title: String?,
        val artist: String?,
        val album: String?,
        val positionMs: Long,
        val lengthMs: Long,
        val volume: Double?,
        val canPause: Boolean,
        val canNext: Boolean,
        val canPrev: Boolean,
        val canSeek: Boolean,
        /** Cover art as an `http(s)` URL, or null. See `DeskPlayers.Player.art`. */
        val art: String? = null,
        /** The laptop's whole-output volume, so the panel slider can start where the laptop actually is. */
        val masterVolume: Double?,
    )

    private var current: Player? = null
    private var session: MediaSession? = null

    /**
     * The session's one volume provider, installed once and thereafter only updated.
     *
     * It used to be a fresh object handed to `setPlaybackToRemote` on *every* published state, and that
     * is what made the volume keys feel miscalibrated. Installing a provider re-seeds the system volume
     * panel, and the laptop publishes a new state after every volume change it applies — so a run of key
     * presses went: press, laptop applies, laptop publishes, panel re-seeded from that echo, panel
     * reconciles by calling `onSetVolumeTo` with the value it now holds, which is sent to the laptop as
     * another change. Measured on this phone with four rapid presses from 0.35: the four real steps
     * (0.30, 0.25, 0.20, 0.15) were followed by four more `master volume` ops all setting 0.15 again, at
     * ~180 ms intervals. The volume ended up right, and the slider spent the whole run being re-seeded
     * from a value one or more steps behind the sound — which is exactly the reported symptom: the
     * slider barely moves, the sound moves further, and the slider catches up once the presses stop.
     */
    private var volumeProvider: VolumeProvider? = null

    /**
     * When the phone last moved the volume itself.
     *
     * The laptop's echo of an *older* level must not be written back over a newer local one, or the
     * slider walks backwards mid-gesture. Same reasoning as the optimistic seek position below, which
     * had the same problem first.
     */
    private var volumeTouchedAt = 0L

    /**
     * What we know about the current track's timeline, kept across updates.
     *
     * Two separate problems made a scrubber unusable, both caused by trusting a single update:
     *
     * 1. **A length that comes and goes.** Firefox reports `mpris:length` only sometimes. An update
     *    without it used to drop the duration, and Android draws a durationless bar as blank — so the bar
     *    vanished mid-track and only returned when a play/pause happened to republish full metadata.
     *    Caching it per track fixes that: a missing length is treated as "not mentioned this time", not
     *    as "this track has no length".
     *
     * 2. **A length with no position.** Firefox's `Position` is *always* 0. With a duration but no
     *    position the bar sits at 0:00 and creeps, snapping back to the start on every update. That is
     *    worse than no bar, because it invites dragging something that cannot track.
     *
     * So a scrubber is offered only once a real position has been seen for this track. Players that
     * genuinely report one (VLC, mpv, Spotify) qualify immediately; players that do not never do, and get
     * clean transport buttons instead.
     */
    private var trackKey: String? = null
    private var knownDurationMs: Long = 0
    private var seenRealPosition: Boolean = false

    /** The laptop player a command applies to, or "" for whichever the laptop thinks is most relevant. */
    fun currentPlayerId(): String = current?.id.orEmpty()

    suspend fun onPacket(ctx: Context, body: JsonObject) {
        when (val op = body.str("op")) {
            // Turned on or off from the laptop, because that is where someone notices they want it.
            "volume_keys" -> {
                setVolumeKeys(ctx, body.bool("on") ?: false)
            }

            "state" -> {
                val players = runCatching {
                    body["players"]?.jsonArray?.mapNotNull { item ->
                        val o = item.jsonObject
                        val id = o.str("id") ?: return@mapNotNull null
                        Player(
                            id = id,
                            identity = o.str("identity") ?: id,
                            status = o.str("status").orEmpty(),
                            title = o.str("title"),
                            artist = o.str("artist"),
                            album = o.str("album"),
                            // MPRIS reports microseconds; everything on this side is milliseconds.
                            positionMs = (o.long("position_us") ?: 0L) / 1000,
                            lengthMs = (o.long("length_us") ?: 0L) / 1000,
                            volume = o.dbl("volume"),
                            canPause = o.bool("can_pause") ?: true,
                            canNext = o.bool("can_next") ?: false,
                            canPrev = o.bool("can_previous") ?: false,
                            canSeek = o.bool("can_seek") ?: false,
                            art = o.str("art"),
                            masterVolume = body.dbl("master_volume"),
                        )
                    }
                }.getOrNull().orEmpty()

                // The same four rungs as `DeskPlayers.pick`, minus the tap — the shade remote has no
                // picker to tap. Keeping the two identical is what makes this remote and the phone's
                // Media card show the same track; change one and change the other.
                //
                // Rung 3 is the one that is easy to leave out. Without it, pausing a source drops it to
                // the same rank as every other paused source, and the remote jumps to whichever one the
                // laptop's stable sort happens to put first — which is MPRIS enumeration order, and has
                // nothing to do with what you were listening to.
                //
                // `DeskPlayers.lastPlaying` is *read* rather than tracked again here, so the two
                // surfaces cannot disagree. Which handler sees a packet first does not matter: if this
                // one runs first the value is one packet old, and one packet old is still the source
                // that was playing — because `noteWhatIsPlaying` leaves the memory alone when nothing
                // in the new list is playing, which is precisely the pause we are handling.
                val lastPlayed = players.firstOrNull { it.status.equals("Playing", true) }?.id
                    ?: DeskPlayers.lastPlaying.value
                val pick = players.firstOrNull { it.status.equals("Playing", true) }
                    ?: players.firstOrNull {
                        it.id == lastPlayed && it.status.equals("Paused", true)
                    }
                    ?: players.firstOrNull { it.status.equals("Paused", true) }
                current = pick

                // A real Playing player always wins, and it is what un-dismisses the card.
                if (pick != null && pick.status.equals("Playing", true)) {
                    suppressed = false
                }

                if (pick == null) {
                    Log.i(TAG, "laptop has nothing playing; withdrawing the remote")
                    withdraw(ctx)
                } else if (suppressed) {
                    // Dismissed, and this is another paused entry rather than new sound. Stay gone.
                    Log.i(TAG, "dismissed: ignoring ${pick.identity} (${pick.status})")
                    current = null
                    withdraw(ctx)
                } else {
                    // The title is content, so it is not logged — only which player and what state.
                    Log.i(TAG, "laptop media: ${pick.identity} is ${pick.status}")
                    main.post { publish(ctx, pick) }
                }
            }

            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    /** Ask the laptop for its players. */
    suspend fun request() {
        OrbitBus.send(PLUGIN, buildJsonObject { put("op", "get") })
    }

    // -----------------------------------------------------------------------
    // Outbound: what the session's callbacks send
    // -----------------------------------------------------------------------

    private fun command(action: String) {
        scope.launch {
            if (!OrbitBus.linkUp.value) {
                // The media strip outlives the connection, so its controls stay live with the laptop
                // asleep. Saying so beats a button that silently does nothing.
                Log.w(TAG, "cannot '$action': no link")
                return@launch
            }
            runCatching {
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "command")
                    put("action", action)
                    put("player", currentPlayerId())
                })
            }.onFailure { Log.w(TAG, "'$action' failed: ${it.message}") }
        }
    }

    private fun seekTo(positionMs: Long) {
        // Applied locally first. The laptop will confirm with a real position — now that its `Seeked`
        // signal is watched — but that is a round trip away, and a slider that snaps back to its old spot
        // for the duration of it is the thing that feels broken.
        main.post { applyOptimisticPosition(positionMs) }
        scope.launch {
            if (!OrbitBus.linkUp.value) return@launch
            // Clamped: MPRIS players react badly to a negative position, and past the end is a no-op at
            // best. The length is only trusted when the laptop gave one.
            val length = current?.lengthMs ?: 0L
            val target = positionMs.coerceAtLeast(0).let { if (length > 0) it.coerceAtMost(length) else it }
            runCatching {
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "seek")
                    put("position_ms", target)
                    put("player", currentPlayerId())
                })
            }.onFailure { Log.w(TAG, "seek failed: ${it.message}") }
        }
    }

    /** The laptop's whole output, for the panel slider. */
    private fun setMasterVolume(level: Double) {
        scope.launch {
            if (!OrbitBus.linkUp.value) return@launch
            runCatching {
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "volume")
                    put("scope", "master")
                    put("level", level.coerceIn(0.0, 1.0))
                })
            }.onFailure { Log.w(TAG, "master volume failed: ${it.message}") }
        }
    }

    /**
     * One player's own volume, as opposed to the laptop's output.
     *
     * Intentionally not wired to anything yet: the volume keys and the panel slider drive the master
     * output only (see the header), and this is the call the media-controls UI will make when it grows a
     * per-track slider of its own. Kept here so that UI does not have to rediscover the packet shape.
     */
    @Suppress("unused")
    private fun setVolume(level: Double) {
        scope.launch {
            if (!OrbitBus.linkUp.value) return@launch
            runCatching {
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "volume")
                    put("level", level.coerceIn(0.0, 1.0))
                    put("player", currentPlayerId())
                })
            }.onFailure { Log.w(TAG, "volume failed: ${it.message}") }
        }
    }

    // -----------------------------------------------------------------------
    // The session and its notification
    // -----------------------------------------------------------------------

    /** Must run on the main looper: `MediaSession` requires one for its callbacks. */
    private fun publish(ctx: Context, p: Player) {
        val s = session ?: MediaSession(ctx, "orbit-laptop").also { fresh ->
            fresh.setCallback(object : MediaSession.Callback() {
                override fun onPlay() = command("play")
                override fun onPause() = command("pause")
                override fun onSkipToNext() = command("next")
                override fun onSkipToPrevious() = command("prev")
                override fun onStop() = command("stop")
                override fun onSeekTo(pos: Long) = seekTo(pos)
            })
            session = fresh
        }

        val playing = p.status.equals("Playing", true)

        // A player may claim it can seek and still give nothing to seek *within*. See the note on
        // `trackKey` for the two ways that goes wrong and why both a length and a position are required.
        val key = "${p.id}|${p.title.orEmpty()}"
        if (key != trackKey) {
            trackKey = key
            knownDurationMs = 0
            seenRealPosition = false
        }
        if (p.lengthMs > 0) knownDurationMs = p.lengthMs
        if (p.positionMs > 0) seenRealPosition = true

        val durationMs = knownDurationMs
        // A duration is the only requirement now. Requiring a *seen* position as well was briefly
        // correct and is no longer: the laptop tracks the playhead itself, anchoring on the player's
        // `Seeked` signal and advancing it with the clock, so the position it sends is credible even for a
        // player whose `Position` property always reads zero. Keeping the stricter rule would have been a
        // deadlock — the bar only appeared after a seek, and there was no bar to seek with.
        val seekable = p.canSeek && durationMs > 0

        // Remote volume only when asked for. See `volumeKeysEnabled` for why this cannot be "slider yes,
        // keys no" — Android has one declaration for both.
        //
        // It drives the laptop's *master* output rather than the player's own volume. One slider labelled
        // with the laptop should mean "the laptop's volume"; the player's own level is already reachable
        // from the card's controls and from `orbitctl dm volume`, and having a single slider silently mean
        // the narrower of the two would be a surprise every time something else was also playing.
        if (volumeKeysEnabled(ctx)) {
            // Rounded, not truncated: a laptop at 0.105 (a call has ducked it) is 11 steps, not 10, and
            // truncation makes every value the panel shows read one step low.
            val level = Math.round((p.masterVolume ?: 0.5) * VOLUME_STEPS)
                .toInt().coerceIn(0, VOLUME_STEPS)
            val provider = volumeProvider ?: object : VolumeProvider(
                VOLUME_CONTROL_ABSOLUTE, VOLUME_STEPS, level
            ) {
                override fun onSetVolumeTo(volume: Int) {
                    volumeTouchedAt = System.currentTimeMillis()
                    currentVolume = volume.coerceIn(0, VOLUME_STEPS)
                    setMasterVolume(currentVolume.toDouble() / VOLUME_STEPS)
                }

                override fun onAdjustVolume(direction: Int) {
                    // `ADJUST_SAME` (0) means "show the volume panel", not "change the volume". It was
                    // being treated as a change, and since the arithmetic below then sent the level it
                    // already had, every press cost a second `master volume` op on the laptop.
                    // Measured before this line, four rapid presses from 0.15: four real steps followed
                    // by four more ops all setting 0.35 again, ~200 ms apart.
                    if (direction == 0) return
                    // Exactly `direction` — one step of the provider's scale, no multiplier. The panel is
                    // *already* drawing `currentVolume + direction` on its own (see [VOLUME_STEPS]), so
                    // any multiplier here is a guaranteed disagreement between what is shown and what is
                    // applied. A step is a twentieth because [VOLUME_STEPS] is twenty, which is where the
                    // "5% per press" lives now; it is not a coincidence to be re-derived here.
                    volumeTouchedAt = System.currentTimeMillis()
                    currentVolume = (currentVolume + direction).coerceIn(0, VOLUME_STEPS)
                    setMasterVolume(currentVolume.toDouble() / VOLUME_STEPS)
                }
            }.also {
                volumeProvider = it
                // Once. See the field's note for what installing it on every update did.
                s.setPlaybackToRemote(it)
            }
            // The laptop is followed only when it is telling us something we did not just do: a change
            // made on the laptop itself, or a call ducking it, moves the slider; the echo of our own key
            // press does not get to move it back.
            if (provider.currentVolume != level &&
                System.currentTimeMillis() - volumeTouchedAt > VOLUME_ECHO_GUARD_MS
            ) {
                provider.currentVolume = level
            }
        } else {
            // Dropped with the remote playback it belongs to, so turning the keys back on installs a
            // fresh one rather than updating a provider the session no longer has.
            volumeProvider = null
            // Keys stay with the phone. This was the reported bug: the buttons are the phone's most-used
            // physical control, and quietly repurposing them is a bad trade for a convenience nobody asked
            // for. Android routes them to whichever media session is active, so claiming remote volume
            // takes them for everything — not only while the user is looking at the remote.
            s.setPlaybackToLocal(
                android.media.AudioAttributes.Builder()
                    .setUsage(android.media.AudioAttributes.USAGE_MEDIA)
                    .setContentType(android.media.AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
        }

        // The artist line carries the source, because One UI labels this card "This phone" and a plain
        // MediaSession cannot change that — the row is the system's audio *output route*, and as far as the
        // phone is concerned nothing is coming out of it. Saying "This phone" about the laptop's playback
        // is actively wrong, and it matters here because the phone's own media card sits in the same
        // carousel, so the two are otherwise indistinguishable.
        val source = "on your laptop"
        val subtitle = when (val a = p.artist) {
            null, "" -> "$source · ${p.identity}"
            else -> "$a · $source"
        }
        val meta = MediaMetadata.Builder()
            .putString(MediaMetadata.METADATA_KEY_TITLE, p.title ?: p.identity)
            .putString(MediaMetadata.METADATA_KEY_ARTIST, subtitle)
            .putString(MediaMetadata.METADATA_KEY_ALBUM, p.album.orEmpty())
        if (seekable) {
            // Published only alongside a usable position. A duration on its own produced the blank,
            // creeping bar; leaving it out is what makes the card show buttons only.
            meta.putLong(MediaMetadata.METADATA_KEY_DURATION, durationMs)
        }
        s.setMetadata(meta.build())

        var actions = PlaybackState.ACTION_PLAY_PAUSE or PlaybackState.ACTION_PLAY
        if (p.canPause) actions = actions or PlaybackState.ACTION_PAUSE
        if (p.canNext) actions = actions or PlaybackState.ACTION_SKIP_TO_NEXT
        if (p.canPrev) actions = actions or PlaybackState.ACTION_SKIP_TO_PREVIOUS
        // Advertised only when there is a duration to seek within. See `seekable` above.
        if (seekable) actions = actions or PlaybackState.ACTION_SEEK_TO

        s.setPlaybackState(
            PlaybackState.Builder()
                .setState(
                    if (playing) PlaybackState.STATE_PLAYING else PlaybackState.STATE_PAUSED,
                    // Unknown rather than 0 when the player does not report a position. Reporting 0 makes
                    // the bar claim the track is at its start, which for a player like Firefox is a
                    // confident lie repeated on every update.
                    if (seekable) p.positionMs else PlaybackState.PLAYBACK_POSITION_UNKNOWN,
                    // The rate is what lets the seek bar advance on its own between updates. Zero while
                    // paused, or the bar would keep creeping.
                    if (playing) 1.0f else 0.0f,
                )
                .setActions(actions)
                .build()
        )
        s.isActive = true

        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        runCatching {
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL, "Laptop playback", NotificationManager.IMPORTANCE_LOW)
                    .apply {
                        description = "A remote for whatever is playing on your laptop."
                        setShowBadge(false)
                    }
            )
        }

        val notif = Notification.Builder(ctx, CHANNEL)
            .setContentTitle(p.title ?: p.identity)
            .setContentText(p.artist ?: p.identity)
            // Says *which* device, because the phone's own media card sits right next to this one and two
            // unlabelled remotes would be indistinguishable.
            .setSubText("On your laptop · ${p.identity}")
            .setSmallIcon(android.R.drawable.ic_media_play)
            .setOngoing(playing)
            .setOnlyAlertOnce(true)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setStyle(Notification.MediaStyle().setMediaSession(s.sessionToken))
            .build()

        runCatching { nm.notify(NOTIF_ID, notif) }
            .onFailure { Log.w(TAG, "could not show the laptop remote: ${it.message}") }
    }

    /**
     * Move the local playhead to where the user just dropped it, keeping the current play state.
     *
     * Only meaningful when a duration is known — with no duration there is no bar to move, and the seek
     * action is not advertised in the first place. Guarded anyway, because a session that is mid-rebuild
     * has no metadata yet.
     */
    private fun applyOptimisticPosition(positionMs: Long) {
        val s = session ?: return
        val p = current ?: return
        if (knownDurationMs <= 0 || !seenRealPosition) return
        val playing = p.status.equals("Playing", true)
        var actions = PlaybackState.ACTION_PLAY_PAUSE or PlaybackState.ACTION_PLAY or
            PlaybackState.ACTION_SEEK_TO
        if (p.canPause) actions = actions or PlaybackState.ACTION_PAUSE
        if (p.canNext) actions = actions or PlaybackState.ACTION_SKIP_TO_NEXT
        if (p.canPrev) actions = actions or PlaybackState.ACTION_SKIP_TO_PREVIOUS
        val target = positionMs.coerceIn(0, knownDurationMs)
        runCatching {
            s.setPlaybackState(
                PlaybackState.Builder()
                    .setState(
                        if (playing) PlaybackState.STATE_PLAYING else PlaybackState.STATE_PAUSED,
                        target,
                        if (playing) 1.0f else 0.0f,
                    )
                    .setActions(actions)
                    .build()
            )
        }.onFailure { Log.d(TAG, "could not apply the optimistic position: ${it.message}") }
        // Kept so a state published before the laptop answers does not undo the drag.
        current = p.copy(positionMs = target)
    }

    /**
     * The link went away — give the phone its volume keys back.
     *
     * [withdraw] already did the right thing and was only ever reached one way: the laptop publishing
     * a state with no players. A laptop that **suspends** never publishes that state, because it stops
     * publishing at all, so the session outlived the thing it was a remote for. Reported as: the media
     * card stays stuck showing laptop media, and *"the phone's volume key to still drive laptop media
     * volume, instead of phone's even though no real player is being playing."*
     *
     * That is this object's own comment coming true — "an inactive session left registered keeps the
     * phone offering the laptop as a volume target for the keys" — just by a route nothing covered.
     *
     * Safe to call when there is nothing to withdraw: [withdraw] is a no-op on a null session, and a
     * link that flaps calls this more than once.
     */
    fun onLinkLost(ctx: Context) {
        if (session == null) return
        Log.i(TAG, "link lost; withdrawing the laptop remote so the volume keys come back")
        withdraw(ctx)
    }

    /**
     * The user dismissing it by hand, from the card.
     *
     * Asked for alongside the automatic fix, and worth keeping even with it: the automatic path
     * depends on the link being *noticed* as down, and a link that is up while the laptop is
     * nonetheless useless — suspended mid-handshake, or a player the laptop still reports and nobody
     * is listening to — leaves the same stuck card. This is the escape hatch that needs no diagnosis.
     */
    fun dismiss(ctx: Context) {
        Log.i(TAG, "dismissed by the user; releasing the laptop remote")
        current = null
        suppressed = true
        withdraw(ctx)
    }

    /**
     * Set by [dismiss], cleared by the laptop actually playing something.
     *
     * Withdrawing alone does not stick. The laptop republishes its player list every few seconds, and
     * [publish] is reached for a *paused* player too — deliberately, so the card survives a track
     * ending — so a dismissed card came straight back as whatever was paused next. Dismiss therefore
     * has to mean something slightly stronger than "withdraw": **"I am not interested in paused
     * players right now."**
     *
     * A player that is genuinely Playing clears it, so the card returns the moment there is real
     * sound to control and not before. That is also the only signal worth trusting here — a laptop
     * that suspended mid-track goes on reporting nothing at all, and a paused entry left over from
     * before the suspend is exactly the stale value being dismissed.
     */
    private var suppressed = false

    private fun withdraw(ctx: Context) {
        main.post {
            runCatching { ctx.getSystemService(NotificationManager::class.java)?.cancel(NOTIF_ID) }
            // Released, not just deactivated: an inactive session left registered keeps the phone
            // offering the laptop as a volume target for the keys.
            runCatching {
                session?.isActive = false
                session?.release()
            }.onFailure { Log.d(TAG, "could not release the session: ${it.message}") }
            session = null
            // The provider belongs to the released session; keeping it would mean the next session
            // updating an object nothing is listening to, and no slider ever moving again.
            volumeProvider = null
        }
    }
}
