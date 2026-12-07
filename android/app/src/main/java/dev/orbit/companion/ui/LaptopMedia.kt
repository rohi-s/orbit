package dev.orbit.companion.ui

import android.content.ComponentName
import android.media.MediaMetadata
import android.media.session.MediaController
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.os.SystemClock
import android.util.Log
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import dev.orbit.companion.OrbitNotificationListener

/**
 * What the laptop is playing, and the transport for it.
 *
 * ## Two readers of one packet, and why that is not two truths
 *
 * `deskmedia state` is the only thing the laptop says about its players, and it is read twice.
 * `OrbitDeskMedia` reduces it to the single player it can publish as a `MediaSession` — that is how the
 * remote reaches the notification shade and the lock screen, and Android allows exactly one player per
 * session. [DeskPlayers] parses the same packet into the whole list, because the Media tab was asked to
 * let the user pick between two sources that are both playing and a session cannot express a choice.
 *
 * Neither derives from the other, so neither can drift from the other: both are parses of the same bytes.
 * What they are used for is split by which one is *able* to answer:
 *
 *  * **State** comes from the wire, because it is a superset — per-source capabilities, per-source
 *    playhead, and the source's own name rather than a string composed for a notification.
 *  * **The master output level** comes from the session, because that is the only path it arrives on:
 *    it is the session's `VolumeProvider`, which is also what the phone's own volume panel drives.
 *  * **A fallback now-playing** comes from the session when the wire has said nothing at all. Not
 *    redundancy for its own sake — see [rememberLaptopMedia].
 *
 * Commands prefer the session for the source it already stands for, so a seek from this screen and a
 * seek from the shade take one identical path through `OrbitDeskMedia`'s clamping. See
 * [LaptopMediaControls].
 *
 * ## The grant is no longer load-bearing, and is still worth naming
 *
 * `getActiveSessions` throws `SecurityException` without notification access, and that grant is four
 * levels deep in Settings (§3.2). It used to be the difference between a transport and nothing; now the
 * wire carries the card, and what the missing grant actually costs is the master volume level. So
 * [LaptopMedia.needsNotificationAccess] is still reported, and the volume row is where it is said.
 */
data class LaptopMedia(
    /** Null when nothing is playing on the laptop: there is nothing to show a transport for. */
    val nowPlaying: NowPlaying?,
    /**
     * The laptop's master output level, 0..1 — only when the laptop's volume slider is enabled.
     *
     * Null otherwise, and that is not a gap worth papering over: the level reaches this phone *only*
     * as the `VolumeProvider` of a remote-playback session, and that provider exists only when the user
     * has turned the laptop volume slider on (`orbitctl dm volumekeys on`, persisted in
     * `~/.config/orbit/volumekeys.json`). With it off, the `master_volume` field in the state packet is
     * still sent but nothing on the phone holds it, so a slider drawn here would have to start at a
     * position it invented.
     */
    val masterVolume: Float?,
    /**
     * Whether the laptop's speakers are muted — a *real* mute, not a level of zero.
     *
     * Null when the laptop did not say: an older daemon build, or one whose sink cannot be read. Null
     * is not "not muted" and the volume row does not draw it as such — see [DeskPlayers.masterMuted],
     * which has the argument and the three states.
     *
     * Held separately from [masterVolume] on purpose. The two are independent by design: muting does
     * not move the level and the level does not imply the mute, which is what makes "mute the laptop
     * while it keeps feeding the phone" a thing you can ask for.
     */
    val masterMuted: Boolean?,
    /** True when the session cannot even be looked for. */
    val needsNotificationAccess: Boolean,
    /**
     * Every source the laptop reported, playing first, as [DeskPlayers] parsed it off the wire.
     *
     * Empty until the first `deskmedia state` packet, and empty for ever if the wire tap is not
     * reached — which is why [nowPlaying] falls back to the session rather than depending on this.
     * The UI shows the list only at two or more, so a single source stays a card rather than becoming
     * a list of one.
     */
    val sources: List<DeskPlayers.Player>,
    /** Which source the card is pointed at, or null for the laptop's own playing-first choice. */
    val focusedId: String?,
    /**
     * Whether the `MediaSession` could be read at all.
     *
     * Separate from [needsNotificationAccess] because they are different facts with different fixes:
     * the grant can be present and there still be no session (nothing playing). The volume row needs
     * this one — a missing session is why the master level is unknown, and blaming `volumekeys` for it
     * would send the user to the wrong switch.
     */
    val sessionAvailable: Boolean,
) {
    data class NowPlaying(
        val title: String,
        /**
         * The line under the title.
         *
         * On the wire path this is the track's artist, or null. On the session fallback it is whatever
         * `OrbitDeskMedia` composed into the artist field — which already ends in the app's name, because
         * One UI labels that card "This phone" and the session has no other place to say otherwise.
         */
        val source: String?,
        /**
         * The source's own name: "Mozilla Firefox", "VLC media player", and a tab title once the planned
         * WebExtension is publishing per-tab sources. Null on the session fallback, which cannot separate
         * it back out of [source].
         */
        val appName: String?,
        /**
         * Cover art as an `http(s)` URL, or null.
         *
         * Null on the session fallback: an Android media session carries a bitmap, not a URL, and there is
         * no path from one to the other that does not involve inventing a file to serve it from.
         */
        val art: String? = null,
        /**
         * The id a command must name. Null when only the session is known, which is the one case where a
         * command has to be addressed as "whatever the laptop thinks is most relevant".
         */
        val playerId: String?,
        val positionMs: Long,
        /** 0 when the player reports no duration — the bar and the times are hidden, not faked. */
        val durationMs: Long,
        val playing: Boolean,
        /**
         * What this source says it can do, never what the phone hopes.
         *
         * `deskmedia.rs` reports `CanPause`, `CanGoNext`, `CanGoPrevious` and `CanSeek` as the player
         * states them; the session fallback recovers the same four out of the `PlaybackState` action
         * bitmask `OrbitDeskMedia` built from them, so both paths carry the player's own answer. Measured
         * on this laptop: Firefox playing a YouTube video reports `can: pause seek` and nothing else, so
         * next and previous are genuinely unavailable and the UI must say so rather than offer a button
         * whose only effect is a warning in the daemon's log.
         */
        val canPause: Boolean,
        val canNext: Boolean,
        val canPrev: Boolean,
        val canSeek: Boolean,
    )
}

/** How far ±5s moves the playhead. The design's number, and the daemon's `seek` op takes any value. */
private const val SKIP_MS = 5_000L

/**
 * Watch the laptop's players and offer the transport for the one in focus.
 *
 * ## Two readers, one truth, and which one wins
 *
 * The wire is the truth. `deskmedia state` carries every source with its own capabilities, and
 * [DeskPlayers] parses it; `OrbitDeskMedia` parses the *same packet* down to one player because a
 * `MediaSession` can only be one. So the wire is a strict superset of the session, and this function
 * prefers it.
 *
 * The session is still read, for two things it is the only source of: the laptop's master output level
 * (it arrives as the session's `VolumeProvider`, which is also what the phone's own volume panel drives —
 * see [LaptopMedia.masterVolume]), and a fallback now-playing for the case where the wire tap has told us
 * nothing. The fallback is not redundancy for its own sake: `OrbitService.dispatch` feeds [DeskPlayers]
 * from the `deskmedia` branch, and if that call is ever lost in a refactor the screen degrades to what it
 * did before this existed instead of going blank.
 *
 * Recomposes on four things: the session appearing or disappearing, its state changing, a new wire
 * packet, and a 1 s tick while something is playing. The tick exists because a playhead advances without
 * anyone announcing it — the position is extrapolated from the moment it was known to be true rather than
 * polled off the laptop, and one second is the granularity the design displays.
 */
@Composable
fun rememberLaptopMedia(): Pair<LaptopMedia, LaptopMediaControls> {
    val ctx = LocalContext.current
    var controller by remember { mutableStateOf<MediaController?>(null) }
    var denied by remember { mutableStateOf(false) }
    // Bumped by every callback and by the tick. Cheaper than mirroring five fields into snapshot state,
    // and the controller is the source of truth for all of them.
    var nonce by remember { mutableIntStateOf(0) }

    val sources by DeskPlayers.players.collectAsState()
    val focusedId by DeskPlayers.focused.collectAsState()
    // The laptop's own level, which exists whether or not anything is playing — see
    // [DeskPlayers.masterVolume] for why the session's VolumeProvider is no longer what the slider reads.
    val wireVolume by DeskPlayers.masterVolume.collectAsState()
    // The mute is its own quantity, not a level of zero — BACKLOG #62. There is no session-side
    // fallback for it: a `VolumeProvider` has no mute bit, which is the entire reason the op exists.
    val wireMuted by DeskPlayers.masterMuted.collectAsState()
    val linkUp by dev.orbit.companion.OrbitBus.linkUp.collectAsState()

    // Asked for on every fresh link. `OrbitService` already requests it on connect, so this is the case
    // that one misses: a link that was already up when this composition started — an app cold-started
    // while the laptop was playing — where the laptop has no reason to send anything until something
    // changes, and "nothing changes" could be the whole track.
    LaunchedEffect(linkUp) { if (linkUp) DeskPlayers.requestState() }

    DisposableEffect(ctx) {
        val msm = ctx.getSystemService(MediaSessionManager::class.java)
        val listenerComponent = ComponentName(ctx, OrbitNotificationListener::class.java)

        fun ours(list: List<MediaController>?): MediaController? =
            list?.firstOrNull { it.packageName == ctx.packageName }

        val onSessions = MediaSessionManager.OnActiveSessionsChangedListener { list ->
            controller = ours(list)
            nonce++
        }

        var registered = false
        if (msm == null) {
            denied = true
        } else {
            // Both calls can throw the same SecurityException, and the listener registration throwing
            // after a successful getActiveSessions would leave a screen that is correct once and then
            // never updates — so they share one catch.
            runCatching {
                controller = ours(msm.getActiveSessions(listenerComponent))
                msm.addOnActiveSessionsChangedListener(onSessions, listenerComponent)
                registered = true
            }.onFailure {
                denied = true
                Log.i("OrbitUi", "laptop media unavailable: ${it.message}")
            }
        }

        onDispose {
            if (registered) {
                runCatching { msm?.removeOnActiveSessionsChangedListener(onSessions) }
            }
        }
    }

    // Its own effect, keyed on the controller: a callback must be unregistered from the controller it
    // was registered on, and the controller is replaced whenever the laptop's player changes.
    DisposableEffect(controller) {
        val c = controller
        val cb = object : MediaController.Callback() {
            override fun onPlaybackStateChanged(state: PlaybackState?) { nonce++ }
            override fun onMetadataChanged(metadata: MediaMetadata?) { nonce++ }
            override fun onAudioInfoChanged(info: MediaController.PlaybackInfo) { nonce++ }
            override fun onSessionDestroyed() { controller = null; nonce++ }
        }
        if (c != null) runCatching { c.registerCallback(cb) }
        onDispose { if (c != null) runCatching { c.unregisterCallback(cb) } }
    }

    val snapshot = remember(nonce, controller, denied, sources, focusedId, wireVolume, wireMuted) {
        read(controller, denied, sources, focusedId, wireVolume, wireMuted)
    }

    val ticking = snapshot.nowPlaying?.playing == true
    LaunchedEffect(ticking) {
        // Only while playing. A paused playhead does not move, so ticking on it would be a wake-up per
        // second for a number that cannot have changed.
        while (ticking) {
            kotlinx.coroutines.delay(1_000)
            nonce++
        }
    }

    // Keyed on the *id*, not on the player value. [LaptopMediaControls] looks the player up live on
    // every call for the reason its own note records — a captured snapshot went stale and made ±5s
    // compound its own error.
    val targetId = DeskPlayers.pick(sources, focusedId)?.id
    val controls = remember(controller, targetId) { LaptopMediaControls(controller, targetId) }
    return snapshot to controls
}

private fun read(
    c: MediaController?,
    denied: Boolean,
    sources: List<DeskPlayers.Player>,
    focusedId: String?,
    wireVolume: Float?,
    wireMuted: Boolean?,
): LaptopMedia {
    val info = if (c == null) null else runCatching { c.playbackInfo }.getOrNull()
    // The wire first, the session's provider only as a fallback.
    //
    // Both describe the laptop's master level, but they are not the same number and they do not have the
    // same lifetime. The provider exists only while a media session does, and reports
    // `currentVolume/maxVolume` in whole steps; the wire value is continuous and arrives whenever the
    // laptop's level changes, playing or not. Preferring the provider meant the slider disappeared with
    // nothing playing and silently changed quantity when a player appeared — reported as the volume bar
    // "acting up, only when media is playing".
    //
    // The fallback is kept rather than deleted so that a laptop which somehow puts a level on the session
    // but not in the packet still shows something.
    val provided = if (info != null &&
        info.playbackType == MediaController.PlaybackInfo.PLAYBACK_TYPE_REMOTE &&
        info.maxVolume > 0
    ) {
        info.currentVolume.toFloat() / info.maxVolume
    } else {
        null
    }
    val volume = wireVolume ?: provided

    val picked = DeskPlayers.pick(sources, focusedId)
    val now = if (picked != null) fromWire(picked) else fromSession(c)

    return LaptopMedia(
        nowPlaying = now,
        masterVolume = volume,
        // Straight through. Nothing to reconcile: unlike the level there is no second source to prefer
        // one of, so the wire is the only authority and a missing flag stays missing.
        masterMuted = wireMuted,
        // Only claimed when the session could not be *looked for*. With the wire feeding the card the
        // grant is no longer what stands between the user and a transport, so this stops being the
        // headline it used to be — but it is still the reason the volume row has no level.
        needsNotificationAccess = denied,
        sources = sources,
        focusedId = focusedId,
        sessionAvailable = c != null,
    )
}

/** The wire path: every field is the laptop's own answer about that one source. */
private fun fromWire(p: DeskPlayers.Player): LaptopMedia.NowPlaying? {
    // A stopped source is not a now-playing. `DeskPlayers.pick` already refuses to choose one, so this
    // only fires for a pin the user set on a source that then stopped.
    if (p.stopped) return null
    val title = p.title?.takeIf { it.isNotBlank() } ?: p.identity
    return LaptopMedia.NowPlaying(
        title = title,
        source = p.artist,
        appName = p.identity,
        art = p.art,
        playerId = p.id,
        // The optimistic position outranks the laptop's for the length of one seek round trip; see
        // [DeskPlayers.optimisticPositionMs] for why the bar snapping back is worse than it being 200 ms
        // ahead of the truth.
        positionMs = DeskPlayers.optimisticPositionMs(p.id) ?: p.livePositionMs(),
        durationMs = p.durationMs,
        playing = p.playing,
        canPause = p.canPause,
        canNext = p.canNext,
        canPrev = p.canPrev,
        // A source can claim it seeks and still have nothing to seek *within*. `deskmedia.rs` refuses a
        // seek with no track id, and a bar with no length has no position to express, so both halves are
        // required before ±5s and the playhead are offered.
        canSeek = p.canSeek && p.durationMs > 0,
    )
}

/**
 * The session fallback, for when the wire has said nothing.
 *
 * The capability flags are recovered from the `PlaybackState` action bitmask rather than assumed, because
 * `OrbitDeskMedia` built that bitmask out of the very same `can_*` fields — so this is the player's own
 * answer taking a longer route, not a guess standing in for one.
 */
private fun fromSession(c: MediaController?): LaptopMedia.NowPlaying? {
    if (c == null) return null
    val md = c.metadata ?: return null
    val state = c.playbackState
    val title = md.getString(MediaMetadata.METADATA_KEY_TITLE)?.takeIf { it.isNotBlank() } ?: return null
    val duration = md.getLong(MediaMetadata.METADATA_KEY_DURATION).coerceAtLeast(0)
    val actions = state?.actions ?: 0L
    return LaptopMedia.NowPlaying(
        title = title,
        source = md.getString(MediaMetadata.METADATA_KEY_ARTIST)?.takeIf { it.isNotBlank() },
        appName = null,
        playerId = null,
        // Extrapolated from the timestamp the position was true at, and clamped to the duration: a
        // player that stops sending updates would otherwise have its bar walk off the end.
        positionMs = livePosition(state, duration),
        durationMs = duration,
        playing = state?.state == PlaybackState.STATE_PLAYING,
        canPause = actions and PlaybackState.ACTION_PAUSE != 0L,
        canNext = actions and PlaybackState.ACTION_SKIP_TO_NEXT != 0L,
        canPrev = actions and PlaybackState.ACTION_SKIP_TO_PREVIOUS != 0L,
        canSeek = actions and PlaybackState.ACTION_SEEK_TO != 0L && duration > 0,
    )
}

private fun livePosition(state: PlaybackState?, durationMs: Long): Long {
    if (state == null) return 0
    val base = state.position.coerceAtLeast(0)
    if (state.state != PlaybackState.STATE_PLAYING) return base
    val since = SystemClock.elapsedRealtime() - state.lastPositionUpdateTime
    val advanced = base + (since * state.playbackSpeed.coerceAtLeast(0f)).toLong()
    return if (durationMs > 0) advanced.coerceIn(0, durationMs) else advanced.coerceAtLeast(0)
}

/**
 * Everything the card can do, each one a real op on the laptop.
 *
 * ## Two paths, and the rule that picks between them
 *
 * When the source the card is showing is the same one the `MediaSession` is publishing, commands go
 * through the session's transport controls: they land in `OrbitDeskMedia`'s callback and get that
 * object's clamping, its optimistic position and its volume echo guard for free, and the seek made here
 * and the seek made in the notification shade take one identical path. That is the case whenever a
 * single source is playing, which is almost always.
 *
 * When the user has pointed the card at a *different* source — a paused VLC while Firefox plays — the
 * session is publishing the wrong one, and its transport controls would obediently pause Firefox. So
 * those commands are addressed `deskmedia` packets naming the source's own id. The two paths agree on
 * everything except which player they name, which is the only thing they are allowed to differ on.
 *
 * `OrbitDeskMedia.currentPlayerId()` is what tells them apart. It is that object's own answer about which
 * player its session stands for, so the comparison cannot go stale independently of the session.
 */
class LaptopMediaControls(
    private val controller: MediaController?,
    /** The id of the source the card is showing. Null when only the session is known. */
    private val targetId: String?,
) {
    /**
     * The source's current state, looked up on every call rather than captured.
     *
     * This used to be a `DeskPlayers.Player` held in the constructor, and holding it was a bug with a
     * measured signature. The object was remembered on `(controller, id, playing)`, so a new state packet
     * — which changes only the position and its anchor — did not replace it, and every ±5s tap did its
     * arithmetic against an anchor that had never heard about the previous tap. Measured against
     * `orbitctl dm` with three taps (+5, +5, −5) on a source at 1:55: the laptop went 1:55 → 2:02 → 2:04
     * → 1:56 where it should have gone 1:55 → 2:00 → 2:05 → 2:00, and the player's own log showed the
     * phone asking for 120.465s, then 122.663s, then 114.853s — each one exactly 5s away from a playhead
     * that was itself 5s behind the truth, so the error compounded once per seek.
     *
     * Reading it out of the `StateFlow` cannot go stale by construction, and costs one list scan over a
     * list that has never had more than three entries on this laptop.
     */
    private fun target(): DeskPlayers.Player? =
        targetId?.let { id -> DeskPlayers.players.value.firstOrNull { it.id == id } }

    val available: Boolean get() = controller != null || targetId != null

    /** True when the session already stands for the target, so the proven path applies. */
    private fun viaSession(): Boolean =
        controller != null &&
            (targetId == null || targetId == dev.orbit.companion.OrbitDeskMedia.currentPlayerId())

    fun playPause() {
        val t = target()
        if (viaSession()) {
            val c = controller ?: return
            // The session's own state, not the wire's: on this path they are the same player, and the
            // controller is the thing whose state the shade is also showing.
            if (c.playbackState?.state == PlaybackState.STATE_PLAYING) c.transportControls.pause()
            else c.transportControls.play()
        } else if (t != null) {
            // Explicit play/pause rather than `toggle`. The user pressed the button that matched what
            // they could see; handing the laptop a toggle would let a state change that arrived in
            // between invert their intent silently.
            DeskPlayers.command(t.id, if (t.playing) "pause" else "play")
        }
    }

    /** Next track. Only meaningful when the source said `CanGoNext`; the UI disables it otherwise. */
    fun next() {
        if (viaSession()) controller?.transportControls?.skipToNext()
        else targetId?.let { DeskPlayers.command(it, "next") }
    }

    fun previous() {
        if (viaSession()) controller?.transportControls?.skipToPrevious()
        else targetId?.let { DeskPlayers.command(it, "previous") }
    }

    /**
     * Skip by [SKIP_MS], as an absolute seek.
     *
     * The wire op is absolute — `deskmedia.rs`'s `seek_to` calls MPRIS `SetPosition`, which needs an
     * absolute microsecond position and the current track id — so the arithmetic has to happen on one
     * side or the other. Doing it here against the extrapolated playhead is what makes ±5s land where the
     * user expects when the bar has been ticking for a while.
     */
    fun skip(forward: Boolean) {
        val from = positionMs()
        val duration = durationMs()
        val to = (from + if (forward) SKIP_MS else -SKIP_MS).coerceAtLeast(0)
        seekTo(if (duration > 0) to.coerceAtMost(duration) else to)
    }

    /** Absolute seek, for dragging the bar. */
    fun seekTo(ms: Long) {
        val t = target()
        if (viaSession()) {
            // `OrbitDeskMedia` clamps this again on its way out, because MPRIS players react badly to a
            // negative position, and applies it optimistically so the bar does not snap back.
            controller?.transportControls?.seekTo(ms.coerceAtLeast(0))
        } else if (t != null) {
            DeskPlayers.seekTo(t.id, ms, t.durationMs)
        }
    }

    private fun positionMs(): Long {
        val t = target()
        // The optimistic value first, so two ±5s taps inside one round trip add up to 10s rather than
        // both being measured from the same pre-seek playhead.
        if (t != null) return DeskPlayers.optimisticPositionMs(t.id) ?: t.livePositionMs()
        return livePosition(controller?.playbackState, durationMs())
    }

    private fun durationMs(): Long =
        target()?.durationMs
            ?: controller?.metadata?.getLong(MediaMetadata.METADATA_KEY_DURATION)
            ?: 0

    /**
     * Set the laptop's master output.
     *
     * Delegated to [DeskPlayers.setMasterVolume], which is also where the level this slider *reads* comes
     * from — so the value shown and the value sent are one quantity held in one place, which is what
     * stops the thumb snapping back on release. That method's note has why this no longer goes through the
     * media session's `VolumeProvider`: the provider's step count now belongs to the hardware keys, and
     * quantising this drag to it would cost the slider its resolution for nothing.
     *
     * The master output is the machine's, not a source's, so there is nothing to address.
     */
    fun setMasterVolume(fraction: Float) {
        DeskPlayers.setMasterVolume(fraction)
    }

    /**
     * Mute or unmute the laptop's speakers, leaving the level where it is.
     *
     * BACKLOG #62. Delegated to [DeskPlayers.setMasterMute] for the same reason the slider is: the
     * value shown and the value sent are one quantity held in one place, so the glyph cannot flicker
     * back through a stale state while the round trip is in flight.
     *
     * Not routed through the media session, and it could not be — `MediaController.setVolumeTo` is the
     * only write a `VolumeProvider` offers and it takes a level. That absence is what #62 was about.
     *
     * Absolute rather than a toggle: the caller passes the state it decided from what the user could
     * see, so a change arriving in between cannot invert their intent.
     */
    fun setMasterMute(muted: Boolean) {
        DeskPlayers.setMasterMute(muted)
    }
}
