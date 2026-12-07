package dev.orbit.companion

import android.util.Log
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.int
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.jsonPrimitive

/**
 * A JSON string, or null for an absent or JSON-null value.
 *
 * A local copy because the identical helper next door is file-private. `JsonPrimitive.content` is not a
 * substitute: on `JsonNull` it returns the literal string `"null"`, so a field the laptop deliberately
 * sent as null would render as the word null.
 */
private fun JsonPrimitive.textOrNull(): String? = if (this is JsonNull) null else content

/**
 * The room: the ESP8266's relays, fan and dimmer, plus the LED strip.
 *
 * The phone half of `daemon/src/plugin/lights.rs`. Until that plugin existed the Lights tab could only
 * read — it went to the ESP over plain HTTP itself, which worked only on the home network and could not
 * actuate anything. Everything now goes through the daemon, which means it works from anywhere the phone
 * can reach the laptop, and the laptop stays the only thing that talks to the hardware.
 *
 * That last point is the security argument and it is not incidental: the ESP has **no authentication of
 * any kind**. Keeping the daemon as the sole client means the auth boundary is the paired TLS session,
 * rather than "whoever is on the Wi-Fi".
 *
 * ## Optimism, and its limit
 *
 * A tap moves the control immediately and the daemon confirms a moment later. The confirmation is not
 * instant by choice: the relay board staggers switching to keep inrush off a shared supply, so the daemon
 * waits out the device's own stagger figure before reading back. Without local optimism every light switch
 * would feel like it had not worked.
 *
 * The limit is that optimism is *dropped*, never merged, when the device confirms it — see [reconcile].
 * It is not merged and it is not blended: a relay can refuse, someone can flip the wall switch, and the
 * device's own measurement is the only thing that knows.
 *
 * What a guess is **not** retired by is a reading that merely disagrees with it. That distinction did not
 * matter while state only ever arrived after an actuation, and it matters a great deal now that the screen
 * polls: a poll landing inside the 1.9 s a relay takes to become readable reports the old state entirely
 * correctly, and treating that as a refusal would snap the button back under the finger. Refusals have
 * their own channel — the daemon's `failed`, which names the op — so nothing is lost by waiting for a yes.
 */
object OrbitRoom {
    const val PLUGIN = "lights"
    private const val TAG = "OrbitRoom"

    /**
     * How long a local guess survives without confirmation.
     *
     * Longer than the daemon's own settle (400 ms plus the device's stagger, typically 1.5 s here),
     * because the guess must outlive the confirmation it is waiting for or the control flickers back
     * before the answer lands. Short enough that a daemon which never answers does not leave a lie on
     * screen indefinitely.
     *
     * Raised from 4 s once fast pressing actually worked, because the bound is not one command's settle
     * — it is the *n*th rapid press's. Presses are spaced by the relay's 1.5 s inrush stagger, so the
     * third one in a burst is confirmed roughly 2 × 1500 + 1900 ms after the first and about 4.3 s after
     * its own tap. At 4 s that guess expired ~300 ms before its answer arrived and the button visibly
     * flicked back and forth; 6 s covers a burst of four.
     *
     * This is not the mechanism that catches a command the device refused — that is the `failed` op,
     * which names the op it was and clears only its guesses, and arrives immediately. This timer is only
     * the backstop for a daemon that says nothing at all.
     */
    private const val OPTIMISM_MS = 6_000L

    /**
     * How often the phone asks for room state while the Lights screen is on top.
     *
     * ## Why the phone drives this and not the daemon
     *
     * `daemon/src/plugin/lights.rs` has no timer and deliberately still does not: it cannot know whether
     * anyone is looking at the room, and a daemon-side poll keyed on "a phone is paired" would read the
     * ESP all night. The phone is the only side that knows the screen is open, so the phone is the side
     * that ticks. [pollWhileOpen] is run under `repeatOnLifecycle(RESUMED)`, so it stops on tab change,
     * on background and on screen-off, with no teardown to forget.
     *
     * ## Why 2 s
     *
     * Measured against the device rather than picked. `/api/state` answers in 16–19 ms and `/api/status`
     * in 16–24 ms (five samples each, 2026-08-23, straight from the laptop), so one round occupies the
     * ESP8266's single `loop()` for about 35 ms — **1.75% duty at this interval**, which leaves the IR
     * blaster and the relay stagger queue that share that loop essentially undisturbed. Free heap did not
     * move from 34.1 KB across the run.
     *
     * The bounds either side are both real:
     *
     * * Slower is worse for the thing this was asked for. A wall switch, the ESP's own web UI or a voice
     *   command has to show up here, and this interval *is* the worst-case lag before it does.
     * * Faster buys little. The relays are staggered 1.5 s apart by the hardware, so nothing on the mains
     *   side can change faster than that anyway, and a 500 ms poll would be 7% of the loop for a
     *   resolution the device cannot produce.
     *
     * For scale: `legacy/roomcontrol-android` polled this same ESP every 5 s **continuously**, foreground
     * or not, and the GNOME extension defaults to 10 s. This is 2.5× gentler per unit of attention than
     * the legacy app and, unlike it, costs nothing when nobody is looking.
     *
     * ## What this is *not* a guarantee of
     *
     * [pollWhileOpen] delays *after* each round rather than ticking on a fixed schedule, so the real period
     * is this plus one round trip and one room read — and the room read is bounded by the LED strip, not by
     * the ESP. Measured end to end (a relay flipped by `curl` straight at the ESP, phone untouched, frames
     * captured every ~0.5 s): the change reached the screen in **3.0–3.5 s** while the strip was stalling
     * against `orbit-ambient`'s live stream, and in a little over 2 s once it recovered.
     *
     * The fixed delay is the deliberate choice. A fixed-rate tick would keep firing while a device is slow
     * to answer, which is how a struggling device gets a queue of requests instead of a rest — and the
     * daemon coalescing them would then be hiding a problem rather than avoiding one.
     */
    private const val POLL_MS = 2_000L

    data class Room(
        /** Relay number (1–3) to on/off. Empty when the ESP did not answer. */
        val relays: Map<Int, Boolean> = emptyMap(),
        val fan: Int? = null,
        val dim: Int? = null,
        /**
         * Whether the ESP *measured* this or is reporting what it last intended.
         *
         * Shown, not hidden. An intended state cannot notice a wall switch being flipped, a relay
         * failing, or the Arduino rebooting — in all three the intended state is a confident lie, and the
         * user deserves to know which kind of answer they are looking at.
         */
        val measured: Boolean = false,
        val espReachable: Boolean = false,
        val espHost: String = "",
        val stripOn: Boolean? = null,
        val stripBrightness: Int? = null,
        /** Effect and palette ids, as the device numbers them — see [effects] on why the id is not the index. */
        val stripEffect: Int? = null,
        val stripPalette: Int? = null,
        val stripSpeed: Int? = null,
        val stripIntensity: Int? = null,
        /** The primary colour as r, g, b, or null. */
        val stripColor: Triple<Int, Int, Int>? = null,
        /**
         * True while the laptop is streaming pixels at the strip.
         *
         * The UI needs this rather than hiding it: an effect chosen while ambient is live is overwritten
         * frame by frame, so a control that silently does nothing is worse than one that says why.
         */
        val stripLive: Boolean = false,
        /**
         * Whether the strip answered the *last* read.
         *
         * Distinct from every other field here, which carry the last value the strip *did* report. The
         * strip's own HTTP server stops answering while the daemon streams pixels at it, so this goes
         * false routinely and briefly during normal use — it means "this reading is not fresh", never
         * "the strip is gone". A screen that blanks itself on this is wrong, and did.
         */
        val stripAnswering: Boolean = false,
        /**
         * Which source is *actually* driving the strip right now, as an id from [stripSources].
         *
         * Derived by the daemon from what is true rather than what was asked for — there is no single
         * field on the device that answers it, so it has to be inferred from whether the ambient engine
         * is running, whether pixels are arriving, and the device's own local state. Null when the
         * daemon has not said.
         */
        val stripSource: String? = null,
        /**
         * The source the user last *chose*, which the daemon persists.
         *
         * Deliberately separate from [stripSource]: "you asked for screen-following and it is not
         * running" is a real state with a real cause, and collapsing the two would make it look like
         * the tap never registered.
         */
        val stripWanted: String? = null,
        /** The selectable sources, in the order the daemon wants them shown. */
        val stripSources: List<StripSource> = emptyList(),
        /** Whether the strip flashes for notifications. */
        val stripNotifyFlash: Boolean = false,
        val stripHost: String = "",
        /** Set when the last command failed, cleared by the next state. */
        val failure: String? = null,
        /**
         * Bumped on every local guess, for one reason: `MutableStateFlow` deduplicates on equality, so
         * `copy(failure = null)` when `failure` is already null produces an equal object and emits
         * nothing — and the optimistic value would never reach the screen. The guesses live outside this
         * object (they are a claim with an expiry, not state), so something inside it has to change.
         */
        val nonce: Int = 0,
    ) {
        /** True when neither device answered — the away-from-home case, not a fault. */
        val nothingAnswered: Boolean get() = !espReachable && stripOn == null
    }

    private val _room = MutableStateFlow(Room())
    val room: StateFlow<Room> = _room.asStateFlow()

    /** One entry in the strip's effect or palette list. */
    data class Slot(val id: Int, val name: String)

    /**
     * One thing that can drive the strip — music, the screen, a static colour, or nothing.
     *
     * [available] and [reason] carry the daemon's established "unavailable, with a reason" convention all
     * the way to the screen. A source that cannot run is shown greyed *with its reason*, never hidden:
     * screen-following is unavailable on a laptop that cannot start a screencast, and a user who taps a
     * missing tile learns nothing while a user who reads "needs the laptop awake" learns everything.
     */
    data class StripSource(
        val id: String,
        val label: String,
        val available: Boolean,
        val reason: String?,
    )

    /**
     * The strip's effect and palette lists, or empty until asked for.
     *
     * Held separately from [room] because they are large and static: the daemon sends them only on request,
     * so pushing them with every 2-second poll would be most of the traffic for none of the information.
     *
     * **The `id` is not the list position.** The device reserves slots it has not implemented and serves
     * them as `RSVD`; those are filtered out on the laptop side but the survivors keep their original
     * numbering, because `fx` 42 means Fireworks to the firmware whatever the list looks like.
     */
    /**
     * The selectable sources from whichever block carried them.
     *
     * Returns empty rather than null on anything malformed, so the caller can fall back to the previous
     * list with `ifEmpty` — an empty selector is a screen with no buttons, which is the failure this
     * whole retention scheme exists to avoid.
     */
    private fun parseSources(block: JsonObject?): List<StripSource> =
        (block?.get("sources") as? kotlinx.serialization.json.JsonArray)
            ?.mapNotNull { e ->
                val o = e as? JsonObject ?: return@mapNotNull null
                val id = o["id"]?.jsonPrimitive?.textOrNull() ?: return@mapNotNull null
                StripSource(
                    id = id,
                    label = o["label"]?.jsonPrimitive?.textOrNull() ?: id,
                    // Absent means available: a daemon that has not learned to report this yet must not
                    // make every source render as broken.
                    available = o["available"]?.jsonPrimitive?.booleanOrNull ?: true,
                    reason = o["reason"]?.jsonPrimitive?.textOrNull(),
                )
            }
            .orEmpty()

    private val _effects = MutableStateFlow<List<Slot>>(emptyList())
    val effects: StateFlow<List<Slot>> = _effects.asStateFlow()
    private val _palettes = MutableStateFlow<List<Slot>>(emptyList())
    val palettes: StateFlow<List<Slot>> = _palettes.asStateFlow()

    /**
     * Local guesses, keyed by control, with the time they were made.
     *
     * Keyed so two quick taps on different controls do not cancel each other: turning the light on and
     * then immediately changing the fan should leave both optimistic, not just the later one.
     */
    private val pending = HashMap<String, Pair<Any, Long>>()

    private fun now() = android.os.SystemClock.elapsedRealtime()

    private fun stale(at: Long) = now() - at > OPTIMISM_MS

    // ─────────────────────────────────────────────────────────────────────────────────────────────
    // Which path a command takes.
    //
    // Asked for four times, most recently as *"you know, right, some mode of strips and full control over
    // esp8266 should be there even if laptop is down?"* — and the answer had been "no", because every
    // control on this screen went through `OrbitBus` to the daemon's `lights` plugin, which is unreachable
    // by definition when the laptop is the thing that is off.
    //
    // ## The daemon stays preferred, and this is the reason rather than the habit
    //
    // * It is the **authentication boundary** for a device that has none. The ESP checks a `Host` header
    //   against DNS-rebinding and nothing else: anything on this Wi-Fi can switch the room. Going through
    //   the paired TLS session means the boundary is the pairing.
    // * It holds the **one queue that knows about all three ESP endpoints**. `/api/setRelay` is paced by
    //   the firmware itself — measured, see `OrbitDirect`'s class note — but `/changeSpeed` and `/dim` are
    //   not paced by anything on the device, only by `esp.rs`'s worker.
    // * It works **from anywhere the phone can reach the laptop**, not only from inside this Wi-Fi. Direct
    //   writes are LAN-only by construction, so they are strictly the narrower path.
    //
    // So this is a fallback and is written as one: [viaDaemon] is consulted per command, the direct path
    // is taken only when the link is down, and nothing about the optimistic model changes either way.
    // ─────────────────────────────────────────────────────────────────────────────────────────────

    /** Which route the last command took. */
    enum class Via { DAEMON, DIRECT }

    /**
     * The last command and how it left the phone.
     *
     * Surfaced on screen because a tap that reached the controller directly and a tap that went via the
     * laptop are **different facts**, and when something misbehaves that difference is the first thing
     * worth knowing — "it worked from the phone but not from the laptop" is a diagnosis, and it is
     * invisible if both look identical. One quiet line, not a running log.
     */
    data class Sent(val what: String, val via: Via, val host: String, val ok: Boolean, val at: Long)

    private val _lastSent = MutableStateFlow<Sent?>(null)
    val lastSent: StateFlow<Sent?> = _lastSent.asStateFlow()

    /**
     * Whether the laptop is reachable right now.
     *
     * `OrbitBus.linkUp` and not a probe of our own: it is the live socket state, so it goes false the
     * instant the TLS session dies rather than at the end of some interval, and it is the same flag
     * `OrbitCost` buckets battery samples on.
     *
     * Deliberately *not* widened to "prefer direct whenever the daemon reports the ESP unreachable". That
     * case is real — the laptop can lose the ESP while this phone can still see it — but it is a second
     * decision axis with its own failure modes (a daemon mid-recovery, a poll that has not landed yet),
     * and mixing it in would mean a command's route depended on the freshness of a reading. One rule:
     * link up, the laptop does it.
     */
    private fun viaDaemon() = OrbitBus.linkUp.value

    /**
     * Send a command by whichever path is available, and record which it was.
     *
     * The guess has *already* been recorded by the caller before this runs, and that ordering is the whole
     * reason direct writes need no second optimistic layer: the control has already moved, this only
     * decides who is told about it. [keys] names the guesses this command owns, so a direct refusal can
     * retire exactly those and leave the rest of a burst in flight — the same precision the daemon's
     * `failed` op gets from its `was` field, and for the same reason (clearing everything is what made
     * fast toggling unusable).
     */
    private suspend fun route(
        what: String,
        keys: List<String>,
        strip: Boolean = false,
        daemon: suspend () -> Unit,
        direct: suspend () -> OrbitDirect.Ack,
    ) {
        if (viaDaemon()) {
            daemon()
            _lastSent.value = Sent(what, Via.DAEMON, "the laptop", true, now())
            return
        }
        val host = if (strip) _room.value.stripHost else _room.value.espHost
        val ack = direct()
        _lastSent.value = Sent(what, Via.DIRECT, host.ifBlank { "the device" }, ack.ok, now())
        if (!ack.ok) {
            keys.forEach { pending.remove(it) }
            // Straight into the same `failure` field the daemon's refusals use, so the same Notice renders
            // it and there is exactly one place on screen where "that did not go through" appears.
            _room.value = _room.value.copy(failure = ack.detail)
        }
    }

    fun onPacket(body: JsonObject) {
        when (body["op"]?.jsonPrimitive?.textOrNull()) {
            "state" -> {
                val room = body["room"]?.jsonObject ?: return
                val esp = room["esp"]?.let { if (it is JsonObject) it else null }
                val strip = room["strip"]?.let { if (it is JsonObject) it else null }
                // `strip_source` when the daemon offers it, else whatever `strip` carried. Never both.
                val sourceBlock = (room["strip_source"] as? JsonObject) ?: strip

                val relays = esp?.get("relays")?.jsonObject?.mapNotNull { (k, v) ->
                    val n = k.toIntOrNull() ?: return@mapNotNull null
                    val on = runCatching { v.jsonPrimitive.boolean }.getOrNull() ?: return@mapNotNull null
                    n to on
                }?.toMap().orEmpty()

                // Reconciled per control, NOT cleared wholesale.
                //
                // `pending.clear()` here was a real bug and a visible one. Each command makes the daemon
                // wait out the relay stagger (~1.5 s) before reading back, so a second tap almost always
                // lands while the first is still settling — and the first one's state push then destroyed
                // the second one's guess, so the second control visibly reverted until its own push
                // arrived a stagger later. Reported as "i cannot fast toggle anything and that kind of put
                // things in bad state".
                //
                // A guess is dropped only when the device's answer *agrees with it*, or when it expires.
                reconcile(relays, esp, strip)

                // ── Retain what the device did not answer ────────────────────────────
                //
                // A fresh `Room(...)` used to be built from each packet, so every field the device had
                // not answered became null. That is wrong in a specific and very visible way, because
                // **the strip's `/json/state` times out whenever the daemon is streaming to it** — which
                // is exactly when the user is most likely to be looking at the strip screens. The whole
                // pane flipped to "the strip is not answering", then back, then away again, reported as:
                // *"the strip mode page glitches a lot? it says not avaiable, and screen flickers by
                // hiding all buttons and then coming back sayign nothign is replying to it."*
                //
                // The rule now: **a device that did not speak does not get to erase what it last said.**
                // Retention is keyed on the whole sub-object being absent, not on an individual field
                // being null — if the ESP answers and says its fan speed is unknown, that is a fact and
                // it is kept. Only silence is papered over, and `espReachable` / `stripAnswering` say so
                // out loud so nothing here is pretending.
                val prev = _room.value
                _room.value = Room(
                    relays = if (esp != null) relays else prev.relays,
                    fan = if (esp != null) esp["fan"]?.jsonPrimitive?.intOrNull else prev.fan,
                    dim = if (esp != null) esp["dim"]?.jsonPrimitive?.intOrNull else prev.dim,
                    measured = if (esp != null) {
                        esp["measured"]?.jsonPrimitive?.booleanOrNull ?: false
                    } else {
                        prev.measured
                    },
                    espReachable = room["esp_reachable"]?.jsonPrimitive?.booleanOrNull ?: false,
                    espHost = room["esp_host"]?.jsonPrimitive?.textOrNull().orEmpty()
                        .ifEmpty { prev.espHost },
                    stripAnswering = strip != null,
                    stripOn = if (strip != null) strip["on"]?.jsonPrimitive?.booleanOrNull else prev.stripOn,
                    stripEffect = if (strip != null) strip["effect"]?.jsonPrimitive?.intOrNull else prev.stripEffect,
                    stripPalette = if (strip != null) strip["palette"]?.jsonPrimitive?.intOrNull else prev.stripPalette,
                    stripSpeed = if (strip != null) strip["speed"]?.jsonPrimitive?.intOrNull else prev.stripSpeed,
                    stripIntensity = if (strip != null) strip["intensity"]?.jsonPrimitive?.intOrNull else prev.stripIntensity,
                    stripColor = if (strip != null) {
                        (strip["color"] as? kotlinx.serialization.json.JsonArray)?.let { c ->
                            val v = c.mapNotNull { it.jsonPrimitive.intOrNull }
                            if (v.size >= 3) Triple(v[0], v[1], v[2]) else null
                        }
                    } else {
                        prev.stripColor
                    },
                    stripLive = if (strip != null) {
                        strip["live"]?.jsonPrimitive?.booleanOrNull ?: false
                    } else {
                        prev.stripLive
                    },
                    stripBrightness = if (strip != null) {
                        strip["bri"]?.jsonPrimitive?.intOrNull
                            ?: strip["brightness"]?.jsonPrimitive?.intOrNull
                    } else {
                        prev.stripBrightness
                    },
                    // The selector reads from a **sibling** block, not from `strip`. That is deliberate
                    // on the daemon's side: `strip` is null exactly when the strip is busy being streamed
                    // to, which is precisely when a mode selector matters most, so the daemon publishes
                    // the computed source block separately where it is never absent.
                    stripSource = sourceBlock?.get("source")?.jsonPrimitive?.textOrNull() ?: prev.stripSource,
                    stripWanted = sourceBlock?.get("wanted")?.jsonPrimitive?.textOrNull() ?: prev.stripWanted,
                    stripSources = parseSources(sourceBlock).ifEmpty { prev.stripSources },
                    stripNotifyFlash = sourceBlock?.get("notify_flash")?.jsonPrimitive?.booleanOrNull
                        ?: prev.stripNotifyFlash,
                    stripHost = room["strip_host"]?.jsonPrimitive?.textOrNull().orEmpty()
                        .ifEmpty { prev.stripHost },
                )
            }
            "catalogue" -> {
                val strip = body["strip"]?.let { it as? JsonObject }
                fun slots(key: String): List<Slot> =
                    (strip?.get(key) as? kotlinx.serialization.json.JsonArray)
                        ?.mapNotNull { e ->
                            val o = e as? JsonObject ?: return@mapNotNull null
                            val id = o["id"]?.jsonPrimitive?.intOrNull ?: return@mapNotNull null
                            val name = o["name"]?.jsonPrimitive?.textOrNull() ?: return@mapNotNull null
                            Slot(id, name)
                        }
                        .orEmpty()
                _effects.value = slots("effects")
                _palettes.value = slots("palettes")
                Log.i(TAG, "strip catalogue: ${_effects.value.size} effects, ${_palettes.value.size} palettes")
            }
            "failed" -> {
                val why = body["reason"]?.jsonPrimitive?.textOrNull() ?: "the laptop refused it"
                val what = body["was"]?.jsonPrimitive?.textOrNull().orEmpty()
                Log.i(TAG, "room command '$what' failed: $why")
                // Only the guess for the op that failed, where the op is known. A failure names what it
                // was (`was`), so clearing every control's guess would revert the ones that are still
                // in flight and perfectly fine — the same over-broad clearing that made fast toggling
                // unusable. With no op named, clearing everything is the safe fallback.
                if (what.isEmpty()) pending.clear() else pending.keys.removeAll { it.startsWith(what) }
                _room.value = _room.value.copy(failure = why)
            }
            else -> Log.d(TAG, "ignoring op ${body["op"]}")
        }
    }

    /**
     * Drop the guesses this state **confirms**, and keep the ones still in flight.
     *
     * ## Agreement only, and why that changed
     *
     * This used to retire a guess whenever the packet mentioned that control at all, in either direction:
     * agreement retired it, and so did contradiction, on the reading that "a contradiction is the device
     * saying the command did not take".
     *
     * That reading was defensible only while state arrived *exclusively* after an actuation. It is not
     * defensible now that the phone polls every [POLL_MS] while the screen is open, because the commonest
     * contradiction is no longer a refusal — it is a poll that simply landed before the command did. A
     * relay is 1.5 s of inrush stagger plus 400 ms of settle away from being readable, which is a window
     * one or two polls wide, and every one of them reports the *old* state perfectly correctly. Retiring
     * on that would make the button someone just pressed snap back within 2 s, every time. It would have
     * turned polling — which is what was asked for — into a regression in exactly the thing that was
     * asked for alongside it.
     *
     * A command that genuinely does not take is not left to this function. The daemon broadcasts `failed`
     * with the op it was, immediately, and that path clears the guesses for that op — see [onPacket]. So
     * the cost of waiting for agreement is bounded by [OPTIMISM_MS] and only paid when the daemon says
     * nothing whatsoever, which is the one case where a stale guess is not the worst thing happening.
     */
    private fun reconcile(
        relays: Map<Int, Boolean>,
        esp: JsonObject?,
        strip: JsonObject?,
    ) {
        val fan = esp?.get("fan")?.jsonPrimitive?.intOrNull
        val on = strip?.get("on")?.jsonPrimitive?.booleanOrNull
        val bri = strip?.get("bri")?.jsonPrimitive?.intOrNull
            ?: strip?.get("brightness")?.jsonPrimitive?.intOrNull

        pending.keys.toList().forEach { key ->
            val guess = pending[key]?.first
            val confirmed = when {
                key.startsWith("relay") -> key.removePrefix("relay").toIntOrNull()
                    ?.let { relays[it] } == guess
                key == "fan" -> fan != null && fan == guess
                key == "stripOn" -> on != null && on == guess
                key == "stripEffect" -> strip?.get("effect")?.jsonPrimitive?.intOrNull == guess
                key == "stripPalette" -> strip?.get("palette")?.jsonPrimitive?.intOrNull == guess
                key == "stripSpeed" -> strip?.get("speed")?.jsonPrimitive?.intOrNull == guess
                key == "stripIntensity" -> strip?.get("intensity")?.jsonPrimitive?.intOrNull == guess
                // Agreement is against `wanted`, not `source`. The daemon may accept a source and still
                // not be running it — screen-following needs a screencast that can take a moment, or can
                // fail outright — and reconciling against `source` would drop the user's choice on the
                // first poll every time. `wanted` is what acknowledges the tap.
                key == "stripSource" -> strip?.get("wanted")?.jsonPrimitive?.textOrNull() == guess
                key == "stripNotifyFlash" ->
                    strip?.get("notify_flash")?.jsonPrimitive?.booleanOrNull == guess
                key == "stripBri" -> bri != null && bri == guess
                // The dimmer has no reported state — it is three momentary commands, not a mode. A guess
                // about it can never be confirmed by a state packet, so it is left to expire on its own.
                else -> false
            }
            if (confirmed) pending.remove(key)
        }
    }

    /** What a control should show: the local guess while it is fresh, otherwise the device's answer. */
    fun relayShown(n: Int): Boolean? {
        (pending["relay$n"])?.let { (v, at) -> if (!stale(at)) return v as? Boolean }
        return _room.value.relays[n]
    }

    fun fanShown(): Int? {
        (pending["fan"])?.let { (v, at) -> if (!stale(at)) return v as? Int }
        return _room.value.fan
    }

    fun dimShown(): Int? {
        (pending["dim"])?.let { (v, at) -> if (!stale(at)) return v as? Int }
        return _room.value.dim
    }

    fun stripOnShown(): Boolean? {
        (pending["stripOn"])?.let { (v, at) -> if (!stale(at)) return v as? Boolean }
        return _room.value.stripOn
    }

    fun stripEffectShown(): Int? {
        (pending["stripEffect"])?.let { (v, at) -> if (!stale(at)) return v as? Int }
        return _room.value.stripEffect
    }

    fun stripPaletteShown(): Int? {
        (pending["stripPalette"])?.let { (v, at) -> if (!stale(at)) return v as? Int }
        return _room.value.stripPalette
    }

    fun stripSpeedShown(): Int? {
        (pending["stripSpeed"])?.let { (v, at) -> if (!stale(at)) return v as? Int }
        return _room.value.stripSpeed
    }

    fun stripIntensityShown(): Int? {
        (pending["stripIntensity"])?.let { (v, at) -> if (!stale(at)) return v as? Int }
        return _room.value.stripIntensity
    }

    @Suppress("UNCHECKED_CAST")
    fun stripColorShown(): Triple<Int, Int, Int>? {
        (pending["stripColor"])?.let { (v, at) ->
            if (!stale(at)) return v as? Triple<Int, Int, Int>
        }
        return _room.value.stripColor
    }

    fun stripBrightnessShown(): Int? {
        (pending["stripBri"])?.let { (v, at) -> if (!stale(at)) return v as? Int }
        return _room.value.stripBrightness
    }

    /**
     * Ask for state once, from whoever can answer.
     *
     * The branch is the whole reason the Lights screen keeps working with the laptop off. `OrbitBus.send`
     * is not an error when nothing is listening — a `SharedFlow` with no subscriber simply discards, which
     * is correct for a state request and completely silent. So before this branch existed, opening Lights
     * with the laptop asleep produced no reads at all and no complaint: the controls sat on whatever they
     * last knew, indefinitely.
     *
     * [OrbitDirect.readRoom] answers the same question from the same devices and publishes it through
     * [onPacket], so nothing downstream can tell the difference. See its note on why it synthesises the
     * daemon's packet rather than owning a second model.
     */
    suspend fun refresh() {
        if (viaDaemon()) OrbitBus.send(PLUGIN, obj("op" to JsonPrimitive("get")))
        else OrbitDirect.readRoom()
    }

    /**
     * Keep asking, for as long as the caller's scope lives. Never returns normally.
     *
     * The whole design is in *who calls this*: it must be a `repeatOnLifecycle(RESUMED)` block, so that
     * cancelling the scope is the only teardown and there is nothing to remember to stop. See [POLL_MS]
     * for the interval and why the phone owns it rather than the daemon.
     *
     * `refresh` first and delay second, so opening the screen reads immediately rather than showing
     * whatever was last known for [POLL_MS]. The daemon coalesces reads, so a tick that arrives while the
     * previous one is still out — an ESP that has gone slow, or away — is dropped there rather than
     * building a backlog against a struggling device.
     */
    suspend fun pollWhileOpen(): Nothing {
        while (true) {
            refresh()
            kotlinx.coroutines.delay(POLL_MS)
        }
    }

    /**
     * Set a relay, absolutely.
     *
     * Absolute and not a toggle, even though the hardware's native op is a toggle: the daemon turns this
     * into `SetRelay` and only falls back to toggling if the device cannot report state. A phone sending
     * "toggle" would be guessing about a switch it cannot see.
     */
    suspend fun setRelay(n: Int, on: Boolean) {
        pending["relay$n"] = on to now()
        bump()
        route(
            what = if (on) "switched on" else "switched off",
            keys = listOf("relay$n"),
            daemon = {
                OrbitBus.send(
                    PLUGIN,
                    obj(
                        "op" to JsonPrimitive("relay"),
                        "relay" to JsonPrimitive(n),
                        "on" to JsonPrimitive(on),
                    ),
                )
            },
            direct = { OrbitDirect.setRelay(n, on) },
        )
    }

    suspend fun setFan(speed: Int) {
        pending["fan"] = speed to now()
        bump()
        route(
            what = "fan set to $speed",
            keys = listOf("fan"),
            daemon = {
                OrbitBus.send(PLUGIN, obj("op" to JsonPrimitive("fan"), "speed" to JsonPrimitive(speed)))
            },
            direct = { OrbitDirect.setFan(speed) },
        )
    }

    suspend fun setDim(mode: Int) {
        pending["dim"] = mode to now()
        bump()
        route(
            what = "dimmer",
            keys = listOf("dim"),
            daemon = {
                OrbitBus.send(PLUGIN, obj("op" to JsonPrimitive("dim"), "mode" to JsonPrimitive(mode)))
            },
            direct = { OrbitDirect.setDim(mode) },
        )
    }

    /**
     * An AC remote button, 0–11, sent as infrared by the ESP. Fire-and-forget: IR has no acknowledgement.
     *
     * **Deliberately not given a direct fallback, and there is no UI for it.** `/ACcontrol?button=0-11`
     * exists on the firmware and works all the way down to `Serial2`, but **the IR LED is physically
     * broken**, so every AC path in this system is currently a no-op at the hardware. A screen full of AC
     * buttons that emit nothing is theatre, and the room dial's AC entry stays a placeholder until the LED
     * is replaced. Note also that infrared is `Actuation::Infrared` in `esp.rs` — no relay, no inrush — so
     * had it worked it would have needed no stagger.
     */
    suspend fun acButton(button: Int) =
        OrbitBus.send(PLUGIN, obj("op" to JsonPrimitive("ac"), "button" to JsonPrimitive(button)))

    /**
     * Ask for the effect and palette lists. Cheap to call twice; the daemon just re-reads the device.
     *
     * With the link down this reads the strip itself. The lists are not held across a process death, so
     * without this the Strip panel would show "the strip has not sent its animation list yet" for the
     * whole of an outage — the one screen whose contents are entirely local to the strip, blank because of
     * the laptop.
     */
    suspend fun requestCatalogue() {
        if (viaDaemon()) OrbitBus.send(PLUGIN, obj("op" to JsonPrimitive("catalogue")))
        else OrbitDirect.readCatalogue()
    }

    /**
     * Publish a catalogue read somewhere other than the `catalogue` packet.
     *
     * Exists so [OrbitDirect] can reach the same two flows rather than duplicating them, and takes already
     * parsed slots because the filtering rule (drop `RSVD`, keep the original index as the id) belongs
     * wherever the raw list is read. Empty lists are ignored: a failed read must not blank a list that is
     * on screen and still correct.
     */
    internal fun acceptCatalogue(effects: List<Slot>, palettes: List<Slot>) {
        if (effects.isNotEmpty()) _effects.value = effects
        if (palettes.isNotEmpty()) _palettes.value = palettes
    }

    /**
     * Set an effect, palette, speed or intensity — any subset.
     *
     * Separate from [setStrip] only for readability; it is the same `strip` op, and the daemon merges a
     * partial patch so unmentioned fields are left alone.
     */
    suspend fun setStripLook(
        effect: Int? = null,
        palette: Int? = null,
        speed: Int? = null,
        intensity: Int? = null,
    ) {
        val fields = mutableListOf<Pair<String, JsonPrimitive>>("op" to JsonPrimitive("strip"))
        effect?.let { pending["stripEffect"] = it to now(); fields += "effect" to JsonPrimitive(it) }
        palette?.let { pending["stripPalette"] = it to now(); fields += "palette" to JsonPrimitive(it) }
        speed?.let { pending["stripSpeed"] = it to now(); fields += "speed" to JsonPrimitive(it) }
        intensity?.let {
            pending["stripIntensity"] = it to now(); fields += "intensity" to JsonPrimitive(it)
        }
        if (fields.size == 1) return
        bump()
        route(
            what = "strip",
            keys = listOfNotNull(
                effect?.let { "stripEffect" },
                palette?.let { "stripPalette" },
                speed?.let { "stripSpeed" },
                intensity?.let { "stripIntensity" },
            ),
            strip = true,
            daemon = { OrbitBus.send(PLUGIN, obj(*fields.toTypedArray())) },
            direct = {
                OrbitDirect.setStrip(
                    effect = effect,
                    palette = palette,
                    speed = speed,
                    intensity = intensity,
                )
            },
        )
    }

    /**
     * Choose what drives the strip.
     *
     * Optimistic like every other control here, and for the same reason — but note the guess is recorded
     * against `wanted` rather than the live source, which is what [reconcile] compares. Asking for
     * screen-following when the laptop cannot capture leaves `wanted` set and `source` elsewhere, and the
     * screen is expected to show that difference rather than hide it.
     */
    suspend fun setStripSource(id: String) {
        // No guess for something that cannot happen.
        //
        // With the laptop down, music and screen-following are not slow or unreliable — they are
        // impossible, because the laptop *is* the pixel source. Recording an optimistic guess would light
        // the row up as chosen for six seconds and then drop it, which reads as "it worked, then stopped".
        // The refusal carries the reason instead, and the row is already greyed with that same reason.
        val possible = viaDaemon() || OrbitDirect.canDriveLocally(id)
        if (possible) {
            pending["stripSource"] = id to now()
        }
        bump()
        route(
            what = "strip source",
            keys = listOf("stripSource"),
            strip = true,
            daemon = {
                OrbitBus.send(
                    PLUGIN,
                    obj("op" to JsonPrimitive("source"), "source" to JsonPrimitive(id)),
                )
            },
            direct = { OrbitDirect.setStripSource(id) },
        )
    }

    /**
     * The sources to render, with honest availability for the path actually in use.
     *
     * The daemon's list is authority while the link is up — it knows whether the laptop can capture audio
     * or start a screencast, which the phone cannot. With the link down that same list becomes a **lie**,
     * and specifically a retained one: `OrbitRoom` deliberately keeps the last list the daemon sent so the
     * selector never empties, so what is on screen would still claim music and screen-following are
     * available, from a laptop that is off.
     *
     * So the local list replaces it wholesale rather than being merged in. Same ids, same order, same
     * `available`/`reason` convention — the greyed row with its reason attached, which is how every other
     * unavailable thing in this app explains itself.
     */
    fun stripSourcesShown(): List<StripSource> =
        if (viaDaemon()) _room.value.stripSources else OrbitDirect.localSources()

    /** True when a command right now would go straight to the device instead of through the laptop. */
    fun directNow() = !viaDaemon()

    /**
     * Turn the strip's notification flash on or off.
     *
     * **No direct fallback, on purpose.** The flash is not a strip setting — it is the *laptop* watching
     * notifications arrive and briefly driving the strip. There is nothing on the device to set, so with
     * the link down this is stored nowhere and does nothing; `StripModePane` says so beside the toggle
     * rather than letting it slide and forget.
     */
    suspend fun setStripNotifyFlash(on: Boolean) {
        pending["stripNotifyFlash"] = on to now()
        bump()
        OrbitBus.send(
            PLUGIN,
            obj("op" to JsonPrimitive("notify_flash"), "on" to JsonPrimitive(on)),
        )
    }

    fun stripSourceShown(): String? {
        (pending["stripSource"])?.let { (v, at) -> if (!stale(at)) return v as? String }
        // `wanted`, not `source`: this is what the *selector* highlights, and the selector should show
        // the choice that has been made. Whether it is actually running is reported separately.
        return _room.value.stripWanted ?: _room.value.stripSource
    }

    fun stripNotifyFlashShown(): Boolean {
        (pending["stripNotifyFlash"])?.let { (v, at) -> if (!stale(at)) return v as? Boolean ?: false }
        return _room.value.stripNotifyFlash
    }

    /** Set the strip's primary colour. */
    suspend fun setStripColor(r: Int, g: Int, b: Int) {
        pending["stripColor"] = Triple(r, g, b) to now()
        bump()
        route(
            what = "strip colour",
            keys = listOf("stripColor"),
            strip = true,
            daemon = {
                OrbitBus.send(
                    PLUGIN,
                    JsonObject(
                        mapOf(
                            "op" to JsonPrimitive("strip"),
                            "color" to kotlinx.serialization.json.JsonArray(
                                listOf(JsonPrimitive(r), JsonPrimitive(g), JsonPrimitive(b))
                            ),
                        )
                    ),
                )
            },
            direct = { OrbitDirect.setStrip(color = Triple(r, g, b)) },
        )
    }

    suspend fun setStrip(on: Boolean? = null, brightness: Int? = null) {
        val fields = mutableListOf<Pair<String, JsonPrimitive>>("op" to JsonPrimitive("strip"))
        if (on != null) {
            pending["stripOn"] = on to now()
            fields += "on" to JsonPrimitive(on)
        }
        if (brightness != null) {
            pending["stripBri"] = brightness to now()
            fields += "brightness" to JsonPrimitive(brightness)
        }
        bump()
        route(
            what = "strip",
            keys = listOfNotNull(on?.let { "stripOn" }, brightness?.let { "stripBri" }),
            strip = true,
            daemon = { OrbitBus.send(PLUGIN, obj(*fields.toTypedArray())) },
            direct = { OrbitDirect.setStrip(on = on, brightness = brightness) },
        )
    }

    /**
     * Republish the same value so collectors re-read the `*Shown()` helpers.
     *
     * The optimistic values live in a plain map rather than in the state object, because they are not
     * state — they are a claim with an expiry. But Compose only recomposes on a flow emission, so the
     * flow has to be nudged. Clearing `failure` at the same time: a new command supersedes the previous
     * one's error, and leaving it on screen would attribute an old failure to a new tap.
     */
    private fun bump() {
        _room.value = _room.value.copy(failure = null, nonce = _room.value.nonce + 1)
    }

    private fun obj(vararg pairs: Pair<String, JsonPrimitive>) = JsonObject(pairs.toMap())
}
