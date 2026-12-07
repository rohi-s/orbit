package dev.orbit.companion.ui

import android.os.SystemClock
import android.util.Log
import dev.orbit.companion.OrbitBus
import dev.orbit.companion.bool
import dev.orbit.companion.dbl
import dev.orbit.companion.long
import dev.orbit.companion.str
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Every MPRIS player on the laptop, and which one the phone's card is pointed at.
 *
 * ## Why this exists next to [dev.orbit.companion.OrbitDeskMedia] rather than inside it
 *
 * `OrbitDeskMedia` consumes the same `deskmedia state` packet and reduces it to **one** player — the
 * head of the laptop's playing-first sort — because that is all a `MediaSession` can be. That reduction
 * is right for the notification shade (Android has one media card per session) and wrong for the Media
 * tab, which was asked to let you pick between two applications that are both playing. The list is
 * therefore parsed a second time, from the same packet, and the two consumers cannot disagree because
 * neither derives from the other: both read the wire.
 *
 * The second parse is fed from `OrbitService.dispatch`'s `deskmedia` branch. It has to be: that packet is
 * routed by a direct call rather than through `OrbitBus.inbound`, so there is no flow to subscribe to.
 *
 * ## A player is an application, not a browser tab
 *
 * Firefox publishes one MPRIS instance per *browser process*, standing for whichever of its media
 * sessions is currently active; Chromium behaves the same way. `docs/WORK_IN_PROGRESS.md` has the
 * measurement — a second YouTube video in a new tab left `orbitctl dm` reporting the same single player —
 * and it is cited rather than repeated here, because it was taken there and not by this file's author.
 * What was seen while building this: Firefox autoplayed through half a dozen videos over one session and
 * never appeared as more than `org.mpris.MediaPlayer2.firefox.instance_1_2777`.
 *
 * So "which source" means "which app" today — Firefox against VLC against Spotify — and nothing here or
 * in the UI above counts tabs, because the count is not on the wire and cannot be inferred. The same doc
 * records that a WebExtension supplying per-tab sources is an existing planned deliverable, which is why
 * this file says *source* throughout and the picker is built to take more rows without changing:
 * per-tab sources would arrive as extra entries in this same list.
 *
 * ## The playhead is anchored on *this* phone's clock
 *
 * The packet carries `(position_us, position_at)` so a bar can be extrapolated rather than polled, and
 * `position_at` is a Unix millisecond stamp **taken on the laptop**. The two machines have no clock
 * relationship — nothing in the protocol synchronises them — so subtracting it from the phone's
 * `System.currentTimeMillis()` would add the whole skew between the two clocks to every position, which
 * on a phone whose time comes from the carrier and a laptop whose time comes from NTP is unbounded and
 * silent. So the anchor recorded here is the phone's own `elapsedRealtime()` at the moment the packet was
 * parsed, and the residual error is one link latency (~5 ms measured on this link) plus the laptop's
 * 400 ms signal debounce, both of which are smaller than the one second the UI displays.
 */
object DeskPlayers {

    /** Matches `PluginInfo.id` in `daemon/src/plugin/deskmedia.rs`. Sent to, never dispatched from. */
    const val PLUGIN = "deskmedia"

    /**
     * One laptop player, exactly the fields `DeskPlayer` serialises that the phone's UI can act on.
     *
     * `volume` and `album` are on the wire and deliberately not held: the per-player volume slider does
     * not exist yet (`OrbitDeskMedia`'s note says why the panel slider is the *master* output instead),
     * and an album name has nowhere to go on a card that already shows a title and an app name.
     */
    data class Player(
        /** The D-Bus name. This is what a command's `player` field must carry. */
        val id: String,
        /** "Mozilla Firefox", "VLC media player". The app, which is the only grain MPRIS offers. */
        val identity: String,
        /** MPRIS `PlaybackStatus`: Playing, Paused or Stopped, verbatim. */
        val status: String,
        val title: String?,
        val artist: String?,
        val positionMs: Long,
        /** `SystemClock.elapsedRealtime()` when [positionMs] arrived. See the file header. */
        val anchorMs: Long,
        /** 0 when the player reports no length. The bar and the times are hidden, never faked. */
        val durationMs: Long,
        val canPause: Boolean,
        val canNext: Boolean,
        val canPrev: Boolean,
        val canSeek: Boolean,
        /**
         * Cover art, as an `http(s)` URL, or null.
         *
         * Added when the browser extension started publishing real artwork. Until then nothing on the wire
         * carried it and `ui/NowPlaying.kt` said so in its own header — it drew a dashed placeholder
         * because there was genuinely nothing to draw. The field existed on the daemon side for a while
         * before anything here read it, which is why the placeholder outlived the data.
         */
        val art: String? = null,
        /** This player's own level, 0..1, or null when it does not report one. */
        val volume: Double? = null,
    ) {
        val playing: Boolean get() = status.equals("Playing", true)
        val stopped: Boolean get() = status.equals("Stopped", true)

        /** Where the playhead is *now*, extrapolated from the anchor rather than polled. */
        fun livePositionMs(): Long {
            // A paused playhead does not move, so extrapolating one would invent progress. Measured
            // symptom of getting this wrong on the desktop side: a paused Firefox whose bar crept.
            if (!playing) return positionMs.coerceAtLeast(0)
            val advanced = positionMs + (SystemClock.elapsedRealtime() - anchorMs)
            return if (durationMs > 0) advanced.coerceIn(0, durationMs) else advanced.coerceAtLeast(0)
        }
    }

    private val _players = MutableStateFlow<List<Player>>(emptyList())

    /** Playing first, as the laptop sorted them. Empty until the first `state` packet. */
    val players: StateFlow<List<Player>> = _players.asStateFlow()

    /**
     * The player the card is pointed at, or null for "whichever the laptop thinks is most relevant".
     *
     * Null is the default and stays the default for the single-player case, which is almost every case:
     * pinning an id would mean that when that app quits and another starts, the card would follow a
     * player that no longer exists. Set only by an explicit tap in the picker, and cleared by
     * [onPacket] the moment the pinned id leaves the list.
     */
    /**
     * The laptop's master output level, 0..1, straight from the wire.
     *
     * **Held here, not only handed to the session's `VolumeProvider`.** It used to be read and deliberately
     * discarded, on the reasoning that the level reaches the UI as the provider — which is also what the
     * phone's hardware volume buttons drive — and that a second copy would drift. The provider is still
     * fed and the buttons still work; what changed is that the *display* no longer depends on a session
     * existing.
     *
     * That dependency was the bug. A `MediaController.PlaybackInfo` exists only while something is
     * playing, so the slider vanished with nothing playing and, worse, silently changed which quantity it
     * showed the moment a player appeared: the provider reports `currentVolume/maxVolume` in whole steps,
     * while the laptop's own level is continuous. The reported symptom was the slider "acting up, only
     * when media is playing", which is exactly that switch.
     *
     * Drift is not a risk in this direction: the laptop republishes its state after every volume
     * operation, so the wire is the authority and the provider is the derived copy — not the reverse.
     */
    private val _masterVolume = MutableStateFlow<Float?>(null)
    val masterVolume: StateFlow<Float?> = _masterVolume.asStateFlow()

    /**
     * Whether the laptop's own speakers are muted — a real mute, not a level of zero.
     *
     * BACKLOG #62. This is the field that made the phone's speaker glyph honest. It used to have no
     * mute bit to read, because the only quantity that reached the phone was the level: the volume
     * arrives as a remote-playback `VolumeProvider`, which carries a level and nothing else. So the
     * glyph did the only thing it could — set the level to zero and remember where it had been — and
     * paid for it every time something else moved the level in between, because the remembered number
     * was then wrong and "unmute" put the volume somewhere nobody had asked for.
     *
     * `master_muted` has been on the wire since the daemon's own popup got a mute glyph; nothing on
     * this side read it until there was an op that could *set* it. Both halves land together, which is
     * why the field and [setMasterMute] are in the same change.
     *
     * **Three states, and the third is not a detail.** `true` and `false` are the laptop's answer;
     * `null` means it did not say — an older daemon build, or a laptop whose sink cannot be read at
     * all (`wpctl` failing takes the level with it). A `null` must not render as "not muted", because
     * a glyph that confidently says "sound is coming out" when it does not know is the failure this
     * whole item is about. The volume row falls back to the old level test in that case and says so.
     */
    private val _masterMuted = MutableStateFlow<Boolean?>(null)
    val masterMuted: StateFlow<Boolean?> = _masterMuted.asStateFlow()

    private val _focused = MutableStateFlow<String?>(null)
    val focused: StateFlow<String?> = _focused.asStateFlow()

    /**
     * The last source that was seen *playing*, so pausing it does not hand the card to something else.
     *
     * *"if multiple player were played, but they are paused, and then if i play another and then pauses
     * it, the player auto switches to some other player. but it should stay with the recently paused
     * media or the one i tap on."*
     *
     * The mechanism: the fallback chain used to end at "the first paused player in the laptop's order",
     * and the laptop's order among *equally* paused players is whatever MPRIS enumeration produced —
     * stable, but unrelated to what you last touched. So the moment a playing source paused, it stopped
     * outranking the others and the card jumped to whichever paused player happened to be first.
     *
     * Remembering the last thing that played fixes it without pinning anything: it is a *tiebreak*
     * among paused players, so a source that starts playing still wins, and a tap still wins over both.
     *
     * Deliberately not persisted and not cleared when the player pauses — being paused is exactly when
     * it matters. It is cleared only by [noteWhatIsPlaying] naming a different source, or by that source
     * leaving the list, which [pick] handles by simply not finding it.
     */
    private val _lastPlaying = MutableStateFlow<String?>(null)
    val lastPlaying: StateFlow<String?> = _lastPlaying.asStateFlow()

    /**
     * Record which source is playing, from a freshly-arrived list.
     *
     * Idempotent, and safe to call from more than one place with the same list: two surfaces read these
     * packets ([OrbitDeskMedia] draws the shade remote) and neither should depend on running first.
     * Called with the list rather than one id so the caller cannot forget the "only when something is
     * actually playing" half — a list with nothing playing must leave the memory alone, which is the
     * whole point.
     */
    fun noteWhatIsPlaying(list: List<Player>) {
        list.firstOrNull { it.playing }?.let { _lastPlaying.value = it.id }
    }

    /** Point the card at one player. Pass null to hand the choice back to the laptop's sort. */
    fun focus(id: String?) {
        _focused.value = id?.takeIf { it.isNotBlank() }
    }

    /**
     * A seek this phone asked for, held over the laptop's answer.
     *
     * Without it the bar snaps back to where it was for the length of the round trip, which is the thing
     * that reads as broken rather than as slow — the same problem `OrbitDeskMedia.applyOptimisticPosition`
     * exists to solve on the session path, restated here because the wire path does not go through it.
     */
    private data class PendingSeek(val playerId: String, val targetMs: Long, val atMs: Long)

    private var pending: PendingSeek? = null

    /**
     * A master volume this phone asked for, held over the laptop's answer.
     *
     * [PendingSeek] for seeks, this for volume — the same problem and deliberately the same shape. The
     * reported symptom was the in-app slider "going back to the previous location and showing a slide
     * animation coming to the slided location": on release the slider stopped showing the dragged value
     * and fell back to [masterVolume], which for one round trip still held the level from *before* the
     * drag. So the thumb snapped back and then animated forward to where it had already been put.
     *
     * Publishing the target into [_masterVolume] at once, and declining to overwrite it with an echo of
     * the older level, means there is no stale value to fall back to.
     */
    private data class PendingVolume(val target: Float, val atMs: Long)

    private var pendingVolume: PendingVolume? = null

    /**
     * How long our own target outranks the laptop's reported level.
     *
     * Same 1300 ms as [SEEK_HOLD_MS] and for the same reason: ~7× the ~180 ms round trip measured on this
     * link, and it only ever matters when the reply is late, because a reply that agrees clears the hold
     * early.
     */
    internal const val VOLUME_HOLD_MS = 1_300L

    /**
     * How close a reported level has to be to the target to count as the answer.
     *
     * 0.015 — just over one step of the laptop's own resolution. `wpctl get-volume` reports two decimals
     * (measured: every level set from 0.00 to 1.00 read back identically to 0.01), so a level we asked for
     * comes back either exactly or one hundredth away, and nothing legitimate lands in between.
     */
    internal const val VOLUME_SETTLED = 0.015f

    /**
     * A mute this phone asked for, held over the laptop's answer.
     *
     * The same hold as [PendingVolume] and for the same reason, but the failure it prevents is worse
     * on a boolean than on a level. A slider that shows a stale number for 180 ms reads as lag; a
     * *mute glyph* that flips back to unmuted for 180 ms and then to muted reads as the tap having
     * failed and then somehow succeeded. There is no in-between value to soften it.
     */
    private data class PendingMute(val target: Boolean, val atMs: Long)

    private var pendingMute: PendingMute? = null

    /** Same window as [VOLUME_HOLD_MS], because it is the same round trip being waited on. */
    internal const val MUTE_HOLD_MS = VOLUME_HOLD_MS

    /** What [settleMute] decided: what to show, and whether the hold is still worth keeping. */
    internal data class MuteView(val shown: Boolean?, val holding: Boolean)

    /**
     * Reconcile a reported mute against one this phone asked for. Pure, so it can be tested.
     *
     * The rungs, in order:
     *
     *  1. **nothing outstanding** — the wire is the authority, which is the normal case;
     *  2. **the laptop stopped reporting** — there is no longer a quantity to hold, and holding one
     *     would keep drawing a mute state for a laptop that is no longer describing one;
     *  3. **it agrees with us** — our answer arrived, so the hold is done early. This is what makes
     *     the hold cheap: it almost never runs to its full length;
     *  4. **the hold expired** — the laptop's word wins again, even though it disagrees. A hold that
     *     could outlast a real change would let the glyph lie indefinitely after a dropped packet;
     *  5. **otherwise** — an echo of the state from before the tap. Dropped, not applied.
     */
    internal fun settleMute(reported: Boolean?, target: Boolean?, ageMs: Long): MuteView = when {
        target == null -> MuteView(reported, false)
        reported == null -> MuteView(null, false)
        reported == target -> MuteView(reported, false)
        ageMs > MUTE_HOLD_MS -> MuteView(reported, false)
        else -> MuteView(target, true)
    }

    /**
     * How long the optimistic position outranks the laptop's report.
     *
     * The daemon republishes immediately after `SetPosition` and the measured round trip on this link is
     * ~180 ms, so this is ~7× the expected reply. It only matters when the reply is *late*; a reply that
     * lands near the target clears the override early, below.
     */
    private const val SEEK_HOLD_MS = 1_300L

    /** How close a reported position has to be to the target to count as the answer to our seek. */
    private const val SEEK_SETTLED_MS = 2_000L

    /** Inbound. Called from `OrbitService.dispatch` on the service's scope, after the remote is updated. */
    fun onPacket(body: JsonObject) {
        if (body.str("op") != "state") return
        val anchor = SystemClock.elapsedRealtime()
        val parsed = (body["players"] as? JsonArray).orEmpty().mapNotNull { item ->
            val o = item as? JsonObject ?: return@mapNotNull null
            val id = o.str("id")?.takeIf { it.isNotBlank() } ?: return@mapNotNull null
            Player(
                id = id,
                identity = o.str("identity")?.takeIf { it.isNotBlank() } ?: id,
                status = o.str("status").orEmpty(),
                title = o.str("title")?.takeIf { it.isNotBlank() },
                artist = o.str("artist")?.takeIf { it.isNotBlank() },
                // MPRIS reports microseconds; everything on this side is milliseconds.
                positionMs = (o.long("position_us") ?: 0L) / 1000,
                anchorMs = anchor,
                durationMs = ((o.long("length_us") ?: 0L) / 1000).coerceAtLeast(0),
                // `can_pause` defaults true and the rest default false, matching `OrbitDeskMedia`'s
                // parse of the same packet: a missing flag must not become an enabled button.
                canPause = o.bool("can_pause") ?: true,
                canNext = o.bool("can_next") ?: false,
                canPrev = o.bool("can_previous") ?: false,
                canSeek = o.bool("can_seek") ?: false,
                art = o.str("art"),
                volume = o.dbl("volume"),
            )
        }

        // Held now — see [masterVolume]. Still fed to the session's VolumeProvider elsewhere, so the
        // phone's hardware volume buttons keep working; this copy is what the slider draws, so that the
        // slider does not depend on a media session existing.
        //
        // Absent rather than zero when the laptop does not report it: the field is missing entirely while
        // `volumekeys` is off, and a missing level must not render as "muted".
        val reportedVolume = body.dbl("master_volume")?.toFloat()
        val heldVolume = pendingVolume
        when {
            // Nothing outstanding: the wire is the authority, as the field's note says.
            heldVolume == null -> _masterVolume.value = reportedVolume
            // The laptop stopped reporting a level at all — `volumekeys` was switched off mid-gesture.
            // There is no longer a quantity to hold, and holding one would keep drawing a slider for a
            // switch that is now off.
            reportedVolume == null -> {
                pendingVolume = null
                _masterVolume.value = null
            }
            // Our answer arrived, or the hold ran out and the laptop's word wins again.
            Math.abs(reportedVolume - heldVolume.target) <= VOLUME_SETTLED ||
                anchor - heldVolume.atMs > VOLUME_HOLD_MS -> {
                pendingVolume = null
                _masterVolume.value = reportedVolume
            }
            // An echo of the level from before we moved it. Dropped, not applied: this is the packet that
            // used to drag the slider backwards.
            else -> Unit
        }

        // The real mute, alongside the level and deliberately not derived from it — see [masterMuted].
        // Absent stays absent: an older daemon sends no flag, and a missing flag must not become
        // "not muted".
        val view = settleMute(
            reported = body.bool("master_muted"),
            target = pendingMute?.target,
            ageMs = pendingMute?.let { anchor - it.atMs } ?: 0L,
        )
        if (!view.holding) pendingMute = null
        _masterMuted.value = view.shown

        _players.value = parsed
        // Before anything reads the list: remember what is playing, so the next pause has something to
        // fall back to. See [noteWhatIsPlaying].
        noteWhatIsPlaying(parsed)

        val pin = _focused.value
        if (pin != null && parsed.none { it.id == pin }) {
            // The app quit, or stopped and dropped off the bus. A pin left on a dead id would freeze the
            // card on a title that is no longer playing anywhere.
            Log.i(TAG, "focused player left the bus; following the laptop's choice again")
            _focused.value = null
        }

        val p = pending
        if (p != null) {
            val reported = parsed.firstOrNull { it.id == p.playerId }?.positionMs
            val settled = reported != null &&
                Math.abs(reported - p.targetMs) <= SEEK_SETTLED_MS
            if (settled || anchor - p.atMs > SEEK_HOLD_MS) pending = null
        }
    }

    /**
     * The player the card should show, given the pin, the laptop's sort, and what played last.
     *
     * The chain, in order, and each rung is there for a reason:
     *
     *  1. **the tap** — an explicit choice outranks everything, including something else starting;
     *  2. **anything playing** — sound coming out of the laptop is what the card should be pointed at;
     *  3. **whatever played last, if it is still listed** — see [lastPlaying]. This rung is the fix for
     *     the card jumping away the instant you paused something;
     *  4. **the first paused source** — a cold start, where nothing has played yet.
     *
     * A **stopped** player is never offered: a control surface for something that is not loaded is a
     * surface for nothing.
     *
     * `OrbitDeskMedia` applies the same four rungs to the same packets, and that is not incidental —
     * keeping the two identical is what makes the phone's card and the notification-shade remote show
     * the same track. Change one and change the other.
     */
    fun pick(
        list: List<Player>,
        focusedId: String?,
        lastPlayingId: String? = _lastPlaying.value,
    ): Player? =
        list.firstOrNull { it.id == focusedId }
            ?: list.firstOrNull { it.playing }
            // Only if it is still a *paused* source. If it went to Stopped, rung 4 is right.
            ?: list.firstOrNull { it.id == lastPlayingId && it.status.equals("Paused", true) }
            ?: list.firstOrNull { it.status.equals("Paused", true) }

    /**
     * The optimistic position for [id], or null if there is no seek outstanding for it.
     *
     * Advanced by the clock rather than returned flat, and for two separate reasons. A flat value makes
     * the bar and the clock figure *stall* for the hold window, which on a playing source reads as the
     * seek having frozen playback. And the ±5s arithmetic reads this too — two taps inside one round trip
     * have to add up to about ten seconds, which they only do if the second one measures from a playhead
     * that has moved on since the first.
     */
    fun optimisticPositionMs(id: String): Long? {
        val p = pending ?: return null
        if (p.playerId != id) return null
        val since = SystemClock.elapsedRealtime() - p.atMs
        if (since > SEEK_HOLD_MS) return null
        val here = _players.value.firstOrNull { it.id == id }
        val advanced = if (here?.playing == true) p.targetMs + since else p.targetMs
        val length = here?.durationMs ?: 0
        return if (length > 0) advanced.coerceIn(0, length) else advanced.coerceAtLeast(0)
    }

    /**
     * One transport action against one named player.
     *
     * `player` is always sent, never omitted. The daemon treats "" as "resolve the most relevant", which
     * is the right default for a command typed at `orbitctl` and the wrong one for a button the user
     * pressed while looking at a specific app's title — between the tap and the packet the laptop's sort
     * can have changed, and the pause would land on the wrong player.
     */
    fun command(playerId: String, action: String): Boolean =
        OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "command")
            put("action", action)
            put("player", playerId)
        })

    /**
     * Absolute seek, in milliseconds.
     *
     * Absolute because that is what the wire op is — `deskmedia.rs`'s `seek_to` calls MPRIS `SetPosition`,
     * which needs an absolute microsecond position and the current track id. So a ±5s button has to do
     * its own arithmetic against the extrapolated playhead; there is no relative op to lean on.
     */
    fun seekTo(playerId: String, positionMs: Long, durationMs: Long): Boolean {
        val target = positionMs.coerceAtLeast(0)
            .let { if (durationMs > 0) it.coerceAtMost(durationMs) else it }
        pending = PendingSeek(playerId, target, SystemClock.elapsedRealtime())
        return OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "seek")
            put("position_ms", target)
            put("player", playerId)
        })
    }

    /**
     * Set the laptop's master output, 0.0–1.0.
     *
     * Straight onto the wire, as a float. It used to go through the media session's `VolumeProvider`
     * (`MediaController.setVolumeTo`), on the reasoning that sharing one path with the phone's own volume
     * panel was the only way the two could not drift apart. Two things make the wire the better path now:
     *
     * * **Precision.** `setVolumeTo` takes an integer step, so the slider could only ever send
     *   `maxVolume` distinct levels — and `maxVolume` is now 20, because the hardware keys need one step
     *   to *be* one press (see `OrbitDeskMedia.VOLUME_STEPS`). Quantising a 220dp drag to twenty
     *   positions to suit the key scale would be trading one control's feel for the other's. This op is
     *   continuous, which is what the laptop's own level is.
     * * **It works without the notification grant.** The controller path needed an active
     *   `MediaController`, so the slider was dead exactly when [masterVolume] came off the wire and had a
     *   level to show.
     *
     * Drift is still not a risk, for the reason [masterVolume] already gives: the laptop republishes after
     * every volume op, so the provider is the derived copy and re-seeds itself from that report.
     */
    fun setMasterVolume(fraction: Float): Boolean {
        val target = fraction.coerceIn(0f, 1f)
        // Shown before it is sent. The whole point of the hold is that the slider never renders a value
        // older than the gesture that is driving it.
        pendingVolume = PendingVolume(target, SystemClock.elapsedRealtime())
        _masterVolume.value = target
        return OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "volume")
            put("scope", "master")
            put("level", target)
        })
    }

    /**
     * Mute or unmute the laptop's own speakers, leaving the level alone.
     *
     * BACKLOG #62's other half, and the mirror of the laptop muting *this phone*. The op is defined in
     * `daemon/src/protocol/mute.rs`; that module's note carries the argument, and the short version is
     * that the phone's old speaker glyph could only set the level to zero and remember where it had
     * been, because a `VolumeProvider` has a level and no mute bit.
     *
     * **Absolute, never a toggle.** `muted` is what the caller decided, not "flip it" — the same rule
     * the relays have and for the same reason: the popup on the laptop, this row, and `orbitctl` can
     * all be looking at this at once, and a toggle resolves to whichever packet arrived last.
     *
     * **Not a routing change.** Sending the laptop's sound to the phone captures the sink's *monitor*,
     * which keeps working while the speakers are muted, so this silences one end and leaves the other
     * playing. That is the property that makes it useful. Nothing here mutes anything automatically:
     * someone who wants both ends audible is not making a mistake.
     *
     * Sent with [OrbitBus.offer] like its neighbours, and the state is published locally first so the
     * glyph never renders a value older than the tap that drove it.
     *
     * One behaviour worth knowing rather than hiding: moving the slider afterwards **unmutes**, because
     * the daemon's `set_master_volume` clears the sink's mute on its way past — setting a level on a
     * muted sink changes a number nobody can hear. So the wire reports `false` and this flow follows it.
     */
    fun setMasterMute(muted: Boolean): Boolean {
        pendingMute = PendingMute(muted, SystemClock.elapsedRealtime())
        _masterMuted.value = muted
        return OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "mute")
            // Named rather than left to the daemon's default, so a later change to that default cannot
            // silently redirect this at something else. `mute.rs` refuses any other scope with a reason.
            put("scope", "master")
            put("muted", muted)
        })
    }

    /**
     * Set one player's own volume, 0..1.
     *
     * Per player, not the laptop's output — the daemon's `volume` op defaults to `scope = "player"` and
     * takes the id, so this has been supported on the wire for a while with nothing on the phone asking
     * for it. What made it worth surfacing is the browser extension: MPRIS gives one player per browser
     * *process*, so before it there was no case where two sources from one app could have different
     * volumes. Now three tabs are three players and each has its own level.
     *
     * Lossy send (`offer`), like the master slider: a drag produces far more values than the laptop needs
     * and the newest always supersedes the last.
     */
    fun setPlayerVolume(playerId: String, fraction: Float): Boolean =
        OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "volume")
            // Explicit rather than relying on the daemon's default, so a future change to that default
            // cannot silently redirect a per-player drag onto the master output.
            put("scope", "player")
            put("player", playerId)
            put("level", fraction.coerceIn(0f, 1f))
        })

    /** Ask the laptop for its players. Sent on every fresh link, because the list is its to know. */
    fun requestState(): Boolean =
        OrbitBus.offer(PLUGIN, buildJsonObject { put("op", "get") })

    private fun JsonArray?.orEmpty(): JsonArray = this ?: JsonArray(emptyList())

    private const val TAG = "OrbitDeskPlayers"
}
