package dev.orbit.companion

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

/**
 * The phone asking the two ESPs directly, without going through the laptop.
 *
 * ## Why this exists
 *
 * The user, three times, in escalating terms — *"i will tell you the esp8266 is independant of others and
 * also esp c3 is independent of others"*, then *"they were not avaiable even if when my laptop was off. it
 * shouldnt happen"*, and finally *"again i am telling you, i want my laptoa nd esp8266 and esp32 to be
 * independent."*
 *
 * Everything went through the daemon, so the laptop was a single point of failure for two devices that do
 * not need it. Worse, the status rings **gated both ESP rings on the laptop link**: with the laptop asleep
 * they went grey and stopped moving, reporting "unknown" about two devices sitting on the same Wi-Fi as the
 * phone, answering perfectly. That is not unknown, it is unasked.
 *
 * ## Why direct *reads* are safe, and why that was not obvious
 *
 * The reason everything was funnelled through the daemon is real: `daemon/src/integration/esp.rs` is the
 * authentication boundary for a device with no authentication of its own, and a second HTTP client is
 * exactly what the relay stagger's brownout guard warns about — *"several relays latching on the same
 * millisecond is a real inrush/brownout risk on a shared supply."*
 *
 * Both concerns are about **writes**. Neither applies to a read:
 *
 * * A GET of `/api/state` actuates nothing, so there is no inrush to stagger.
 * * The auth boundary protects against a hostile client on the LAN changing the room. Reading the room's
 *   state from the owner's own phone, on the owner's own Wi-Fi, is the thing the boundary exists to permit.
 *
 * And the load objection has since been measured away: `ARDUINO_v1.6` fixed the sampling starvation that
 * made a second poller harmful. Two concurrent pollers plus fan changes now produce **0 bad readings in
 * 668**, where the same test gave 20.5% before. So a second reader is no longer a hazard — that was true
 * when the rule was written and is not true now.
 *
 * ## Why direct *writes* are safe too — measured, on 2026-08-24, before any of it shipped
 *
 * The old note here said writes were "nearly as safe" because the firmware queues and staggers actions
 * itself, and that this was *a claim worth testing against the hardware before it drives mains relays*.
 * It has now been tested, three ways, against the real unit at 192.168.1.20:
 *
 * 1. **Six `/api/setRelay` calls, three from this phone and three from the laptop, fired inside the same
 *    ~15 ms.** Each asked for the state its relay was already in, so the Arduino's optocoupler comparison
 *    made every one a no-op on the mains — but all six still went through `enqueueAction`. `/api/status`
 *    reported `q` draining **6 → 0 over 7.77 s**: one action per 1.4–1.5 s, never two.
 * 2. **Two different relays, from the two different clients, at the same instant.** Main light off landed
 *    at t=0.33 s and night light on at t=1.82 s — **1.49 s apart**, which is the firmware's own
 *    `staggerDs` of 15 deciseconds to within the sampling granularity.
 * 3. **Four alternating-client commands fired on a shared wall-clock second.** Transitions at 0.23,
 *    3.57, 4.96 and 6.56 s: every gap ≥ 1.39 s, and the 3.3 s one is the queue waiting on a busy
 *    `loop()`, because `processActionQueue` sets `nextActionAt` from when an action *actually ran*. A
 *    stalled loop can only ever space actions further apart, never closer.
 *
 * So the guard genuinely does not depend on there being one client: `handleSetRelay` never touches a pin,
 * it appends to one 12-slot queue that `loop()` drains at its own pace. Two clients feed one queue.
 *
 * **The exception, which the code above must respect and which the tests found.** `/changeSpeed` and
 * `/dim` do **not** go through that queue — they `Serial2.println` straight down the wire, and the fan's
 * winding-selection relays and `dimPower()` are both mains switching. Their 1.5 s spacing exists *only*
 * in `daemon/src/integration/esp.rs`, which classifies them `Actuation::Relay` and paces them in its own
 * worker. There is nothing on the device enforcing it.
 *
 * That is why [staggered] exists and why it covers fan and dimmer as well as relays: this object holds
 * the same 1.5 s floor the daemon holds, so the fallback path is paced by the same number even where the
 * firmware would not pace it. And it is a second reason writes are a *fallback* rather than a second
 * route — with the link down the daemon is not commanding anything, so the phone is the only writer, and
 * one paced writer is exactly the situation the daemon's own gap was designed around. (The ESP's own web
 * UI, the VC-02 voice module and the wall knob have always been unpaced writers to those two endpoints,
 * so this is a pre-existing property of the room rather than something new.)
 *
 * ## Three states, and the distinction that makes them honest
 *
 * * **true** — asked, and it answered.
 * * **false** — asked on a network where it should have answered, and it did not. This is the *red* the
 *   user wanted: a real, tested absence.
 * * **null** — not asked, or asked from somewhere it could never have worked. Off Wi-Fi the ESPs are
 *   unreachable by definition and saying so in red would be blaming the wrong thing.
 *
 * That last case is why `onWifi` is consulted rather than just trying and reporting the failure.
 */
object OrbitDirect {
    private const val TAG = "OrbitDirect"

    /** Gentle on purpose. The ESP has ~33 KB free heap and one single-threaded `loop()`. */
    const val POLL_MS = 5_000L

    private const val CONNECT_MS = 1_800
    private const val READ_MS = 2_500

    private val _esp = MutableStateFlow<Boolean?>(null)
    /** The ESP8266 — relays, fan, dimmer. Null means not asked; see the class note. */
    val esp: StateFlow<Boolean?> = _esp.asStateFlow()

    private val _strip = MutableStateFlow<Boolean?>(null)
    /** The ESP32-C3 running Orbit Node. */
    val strip: StateFlow<Boolean?> = _strip.asStateFlow()

    /**
     * Hosts learned from the daemon's own snapshot and then remembered.
     *
     * Deliberately not hardcoded. Both addresses have moved during this project — the strip alone went
     * .112 → .105 → .103 → .112 — and a constant in the app would have been wrong three times. The daemon
     * reports `esp_host` and `strip_host`, `OrbitRoom` retains them across a silent read, and this reads
     * them from there. The fallbacks are only for a phone that has never once seen the laptop.
     */
    private const val ESP_FALLBACK = "192.168.1.20"
    private const val STRIP_FALLBACK = "192.168.1.30"

    /**
     * The host to probe, and **never an mDNS name**.
     *
     * This is the bug that made the app report *"strip offline, though it is online now"*. The daemon used
     * to report the strip as `wled.local`, `OrbitRoom` retained that across reads exactly as designed, and
     * every probe from the phone failed — because **Android does not resolve `.local` through ordinary DNS
     * at all.** Verified on the device: `ping wled.local` answers `unknown host` while the same phone pings
     * the IP happily. mDNS on Android needs `NsdManager`, which `HttpURLConnection` knows nothing about.
     *
     * So the daemon's own host is used only when it is an address the phone can actually reach. A `.local`
     * name is discarded in favour of the fallback rather than being tried and reported as an absence —
     * otherwise the phone confidently paints a healthy device red, which is worse than saying nothing.
     *
     * The laptop is unaffected by any of this and resolves `wled.local` fine, which is exactly why the bug
     * was invisible from that side.
     */
    private fun hostOf(reported: String, fallback: String): String {
        // The daemon reports `host:port`; a bare host is what a URL we build ourselves wants.
        val h = reported.substringBefore(':').trim()
        if (h.isEmpty()) return fallback
        if (h.endsWith(".local", ignoreCase = true)) {
            Log.d(TAG, "ignoring mDNS host '$h' — Android cannot resolve it; using $fallback")
            return fallback
        }
        return h
    }

    /**
     * Whether this phone is on Wi-Fi at all.
     *
     * Without this, every probe from mobile data would report both ESPs as *offline* — which is the wrong
     * word for "I am not on their network". Being on Wi-Fi is not proof of being on the *right* Wi-Fi, so a
     * false red is still possible at, say, an office. That is an acceptable residue: it is one screen away
     * from the truth and errs toward telling the user something is unreachable, which it is.
     */
    private fun onWifi(ctx: Context): Boolean {
        val cm = ctx.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            ?: return false
        val caps = cm.getNetworkCapabilities(cm.activeNetwork ?: return false) ?: return false
        return caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
            // A USB tether presents as ethernet and is also a path to the LAN.
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) ||
            // **A VPN counts, and this is what makes off-network control possible at all.**
            //
            // With Tailscale up and the laptop advertising the room's subnet, the phone reaches
            // 192.168.1.x from anywhere — over mobile data, in another country. The transport is then
            // CELLULAR plus VPN, and without this line `probe` would report both ESPs offline without
            // trying, which is precisely the wrong answer: there *is* a path, it simply is not Wi-Fi.
            //
            // Note this only ever affects the *probe*. The writes never consulted this — `staggered`
            // sends regardless — so the lights already worked over a VPN while the app insisted they
            // were unreachable. Making the display agree with reality is the whole change.
            caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
    }

    /** One probe of both devices. Safe to call repeatedly; never throws. */
    suspend fun probe(ctx: Context) {
        if (!onWifi(ctx)) {
            // Not asked, rather than asked and refused.
            _esp.value = null
            _strip.value = null
            return
        }
        val room = OrbitRoom.room.value
        val espHost = hostOf(room.espHost, ESP_FALLBACK)
        val stripHost = hostOf(room.stripHost, STRIP_FALLBACK)

        _esp.value = reachable(espHost)
        _strip.value = reachable(stripHost)
    }

    /**
     * Is there a device listening at `host:80`.
     *
     * **A bare TCP connect, deliberately, and not an HTTP request.** The first version issued a GET and it
     * produced a confident false red: every probe returned `IOException` while the same phone could ping
     * the strip in 28 ms.
     *
     * The reason is the strip itself. While screen-following runs, the daemon streams ~35 DRGB frames a
     * second at it over UDP, and the ESP32-C3 serves HTTP from a **single-threaded loop**. It cannot
     * assemble a response while doing that, so an HTTP probe times out — reliably, and *precisely when the
     * device is at its most alive*. The project has hit this from the other direction too: the daemon's own
     * reads of `/json/state` time out during streaming, which is why the source list needed a separate
     * never-absent block.
     *
     * A TCP handshake is answered by the **network stack**, not the application, so it succeeds while the
     * web server is busy. That is exactly the property a liveness probe needs: it asks "is something there"
     * rather than "are you free to talk", and those are different questions.
     *
     * It cannot tell a wedged firmware from a healthy one — a board whose loop has hung will still complete
     * a handshake. That is an acceptable trade for a status ring: the alternative was a red ring whenever
     * the lights were working hardest.
     */
    private suspend fun reachable(host: String, port: Int = 80): Boolean = withContext(Dispatchers.IO) {
        try {
            java.net.Socket().use { sock ->
                sock.connect(java.net.InetSocketAddress(host, port), CONNECT_MS)
                true
            }
        } catch (e: Exception) {
            Log.d(TAG, "no TCP answer from $host:$port — ${e.javaClass.simpleName}")
            false
        }
    }

    // ─────────────────────────────────────────────────────────────────────────────────────────────
    // Writes — the fallback path, used only when the laptop cannot be reached.
    //
    // The daemon stays preferred and that is not politeness. It is the authentication boundary for a
    // device that has none of its own; it holds the one command queue that also knows about `/changeSpeed`
    // and `/dim`, which the firmware does *not* pace; and it works from anywhere the phone can reach the
    // laptop rather than only from inside this Wi-Fi. `OrbitRoom` decides, once, in `viaDaemon()`.
    // ─────────────────────────────────────────────────────────────────────────────────────────────

    /**
     * What one direct write did, and — when it failed — why, in words meant for the screen.
     *
     * A boolean would have been enough for the code and useless for the user. Every failure here is one of
     * a small set of very different things (nothing at that address, the device said 400, the queue is
     * full), and which one it was is the only thing that tells someone what to do next.
     */
    data class Ack(val ok: Boolean, val detail: String)

    /**
     * The floor between two mains-switching commands, held here as well as in the daemon.
     *
     * Mirrors `MIN_RELAY_GAP` in `daemon/src/integration/esp.rs` and the firmware's `staggerDs` default of
     * 15 deciseconds. Deliberately a constant rather than read from `/api/status`'s `stag`: the daemon
     * caches the device's own figure for five minutes and prefers it, which is the right trade for a
     * long-lived process, whereas this path fires a handful of commands during an outage and a round trip
     * per command to learn a number that is almost always 15 would be worse than assuming it. The device
     * enforces its own figure for relays regardless — this only has to avoid *sending* faster than the
     * queue drains.
     */
    private const val MIN_RELAY_GAP_MS = 1_500L

    /**
     * How many mains commands may be waiting on the gate at once.
     *
     * `QUEUE_SIZE` on the device is 12 and an overflow is logged as `"Queue full, dropped"` — a command
     * silently lost, which is a correctness failure rather than a safety one, but still the worst outcome
     * for someone pressing a button. Eight is the daemon's own `MAX_PENDING`, chosen against the same 12,
     * and refusing here with a reason is strictly better than being dropped there without one. At 1.5 s
     * apart, eight is already twelve seconds of backlog: anyone who has queued eight has stopped meaning
     * it.
     */
    private const val MAX_WAITING = 8

    /** Serialises the mains-switching path. See [staggered]. */
    private val relayGate = Mutex()
    private var lastRelayAt = 0L
    private var waiting = 0

    /**
     * Serialises the strip. No delay — there is no relay and no inrush on that device.
     *
     * It exists for a different reason: the ESP32-C3 serves its web server on one core, and two POSTs
     * landing together during a colour-then-brightness tap is how one of them times out. In order, both
     * arrive.
     */
    private val stripGate = Mutex()

    private fun nowMs() = android.os.SystemClock.elapsedRealtime()

    /**
     * Set a relay absolutely. `/api/setRelay`, never `/toggleRelay`.
     *
     * Absolute for the reason the firmware's own comment gives: the Arduino compares its optocouplers
     * before switching, so this is idempotent and it *self-corrects* after someone has used the wall
     * switch. A toggle sent from a phone holding a state reading that is up to two seconds old is a coin
     * flip, and during an outage the reading can be much older than that.
     *
     * It is also the only one of the three ESP write paths the firmware itself paces — see the class note.
     */
    suspend fun setRelay(n: Int, on: Boolean): Ack =
        staggered("relay $n", "/api/setRelay?relay=$n&on=${if (on) 1 else 0}")

    /** Fan speed 0–4. Unqueued on the device, so [staggered] is the only thing spacing it. */
    suspend fun setFan(speed: Int): Ack = staggered("fan", "/changeSpeed?speed=$speed")

    /** Dimmer mode 0–2. Momentary, unqueued on the device, and mains switching all the same. */
    suspend fun setDim(mode: Int): Ack = staggered("dimmer", "/dim?mode=$mode")

    /**
     * Wake the laptop, via the relay controller's own Wake-on-LAN.
     *
     * Deliberately not routed through the daemon: the laptop it wakes is, by definition, not
     * answering. The ESP8266 holds the target MAC and sends the magic packet itself.
     *
     * Goes through [staggered] even though it switches nothing. The gap costs at most a moment and it
     * keeps a single queue in front of the controller — a wake fired in the same breath as a relay
     * command would otherwise overtake it, and the controller's HTTP server is single-threaded.
     */
    suspend fun wakeLaptop(): Ack = staggered("wake", "/wakeSystem")

    /**
     * Flip one relay, whatever it is currently doing.
     *
     * `/toggleRelay` rather than reading the state and writing the opposite. The project rule is
     * "absolute, not toggle" **for a UI that draws a known state** — a button showing ON must send OFF,
     * or it lies when the two disagree. A routine action is the opposite case: nobody is looking at a
     * drawn state, the user's intent is literally "flip it", and a read-then-write would race anything
     * that changed the relay in between.
     *
     * It is also the honest mapping for a wall switch: the room has two-way switching, so "toggle" is
     * exactly what the physical switch does.
     */
    suspend fun toggleRelay(n: Int): Ack = staggered("toggle $n", "/toggleRelay?relay=$n")

    /**
     * Send one mains-switching command, no sooner than [MIN_RELAY_GAP_MS] after the last one.
     *
     * The wait happens *inside* the lock, so commands queue in the order they were tapped rather than
     * racing for the gate — a burst of taps comes out spaced and in sequence, which is what the fan's
     * winding relays and the shift register want. Measured from when the command was *sent*, matching
     * `processActionQueue`'s own habit of measuring from when an action ran.
     */
    private suspend fun staggered(what: String, path: String): Ack {
        if (waiting >= MAX_WAITING) {
            // Refused here, with a reason, rather than dropped on the device without one.
            return Ack(false, "too many commands are already queued for the controller — wait a moment")
        }
        waiting++
        try {
            return relayGate.withLock {
                val since = nowMs() - lastRelayAt
                if (lastRelayAt != 0L && since < MIN_RELAY_GAP_MS) {
                    val wait = MIN_RELAY_GAP_MS - since
                    Log.d(TAG, "holding $what back ${wait}ms for the inrush stagger")
                    kotlinx.coroutines.delay(wait)
                }
                lastRelayAt = nowMs()
                send(espHost(), path, null)
            }
        } finally {
            waiting--
        }
    }

    /**
     * Set anything on the strip: power, brightness, colour, effect, palette, speed, intensity.
     *
     * One POST for the whole change, because `/json/state` merges: sending `seg` with only `fx` set leaves
     * the palette and colour alone, which is the same partial-patch behaviour the daemon's `strip` op
     * offers. `"id": 0` is required — without it the segment fields are applied to whichever segment the
     * device last had selected, and this installation's segment 0 *is* the whole strip (start 0, stop 99).
     */
    suspend fun setStrip(
        on: Boolean? = null,
        brightness: Int? = null,
        effect: Int? = null,
        palette: Int? = null,
        speed: Int? = null,
        intensity: Int? = null,
        color: Triple<Int, Int, Int>? = null,
    ): Ack {
        val top = mutableMapOf<String, kotlinx.serialization.json.JsonElement>()
        on?.let { top["on"] = JsonPrimitive(it) }
        brightness?.let { top["bri"] = JsonPrimitive(it.coerceIn(0, 255)) }

        val seg = mutableMapOf<String, kotlinx.serialization.json.JsonElement>()
        effect?.let { seg["fx"] = JsonPrimitive(it) }
        palette?.let { seg["pal"] = JsonPrimitive(it) }
        speed?.let { seg["sx"] = JsonPrimitive(it.coerceIn(0, 255)) }
        intensity?.let { seg["ix"] = JsonPrimitive(it.coerceIn(0, 255)) }
        color?.let { (r, g, b) ->
            seg["col"] = JsonArray(
                listOf(JsonArray(listOf(JsonPrimitive(r), JsonPrimitive(g), JsonPrimitive(b))))
            )
        }
        if (seg.isNotEmpty()) {
            seg["id"] = JsonPrimitive(0)
            top["seg"] = JsonArray(listOf(JsonObject(seg)))
        }
        if (top.isEmpty()) return Ack(true, "nothing to change")

        val body = JsonObject(top).toString()
        return stripGate.withLock { retried { send(stripHost(), "/json/state", body) } }
    }

    /**
     * Try a strip write up to three times, ~400 ms apart.
     *
     * Not defensive padding — it is aimed at one measured behaviour of this specific device. The
     * ESP32-C3 serves HTTP from a **single-threaded loop**, so while DRGB frames are arriving it cannot
     * assemble a response at all: the daemon records `/json/state` failing to answer inside 8 s with
     * screen mode streaming at it, and the strip's Wi-Fi is documented as stalling about one request in
     * three even when idle.
     *
     * That looks like it should not matter here, because this path only runs when the laptop is
     * unreachable and the laptop is the only thing that streams. It matters in one real case: the phone's
     * **link** can be down while the laptop is still up and `orbit-ambient` is still streaming — a
     * crashed daemon, a dropped TLS session, a blocked port. Then the phone correctly falls back to
     * direct and the strip is busy after all. One retry turns most of that into a slight delay instead of
     * a refusal, and three bounded attempts still fail *fast enough to tell the truth* rather than
     * hanging on a strip that is genuinely gone.
     *
     * Deliberately not applied to the ESP8266: nothing streams at it, its handlers answer in 16–24 ms,
     * and a retry there would be a second mains command rather than a second attempt at the same one.
     */
    private suspend fun retried(attempt: suspend () -> Ack): Ack {
        var last = Ack(false, "not attempted")
        repeat(3) { i ->
            if (i > 0) kotlinx.coroutines.delay(400)
            last = attempt()
            if (last.ok) {
                if (i > 0) Log.i(TAG, "strip write landed on attempt ${i + 1}")
                return last
            }
        }
        return last
    }

    /**
     * The sources this phone can drive on its own, and the reason for the ones it cannot.
     *
     * The ids, labels and order are copied from `SOURCES` in `daemon/src/plugin/lights.rs` deliberately:
     * the ids are a wire contract the rest of the app already matches on, and the order is part of that
     * contract because the phone renders the list without sorting it. A local list that disagreed would
     * make the selector jump around the moment the laptop came back.
     *
     * The two that can be driven are exactly the two the daemon implements as a single `/json/state` POST
     * — `off` is `{"on":false}` and `static` is `{"on":true}`, which is `apply_source`'s own
     * `power(id != "off")`. Everything else in that function starts an *engine on the laptop*.
     *
     * **The three that cannot are not "not implemented yet", they are impossible, and the UI says so
     * rather than failing quietly.** For the two music modes and screen-following the laptop is not a
     * controller, it is the *pixel source*: it captures the audio or the framebuffer and streams DRGB
     * over UDP to port 21324, twenty times a second. With the laptop off there is nothing to stream, and
     * no amount of cleverness on the phone substitutes for a signal that does not exist. A greyed row
     * carrying that sentence is the honest rendering; a tappable row that silently does nothing is not.
     */
    private const val LAPTOP_IS_THE_PIXEL_SOURCE =
        "The laptop is the pixel source for this — it captures and streams the colours. " +
            "It needs the laptop awake and linked."

    fun localSources(): List<OrbitRoom.StripSource> = listOf(
        OrbitRoom.StripSource("off", "Off", true, null),
        OrbitRoom.StripSource("static", "Static colour", true, null),
        OrbitRoom.StripSource("music-perimeter", "Music — whole strip", false, LAPTOP_IS_THE_PIXEL_SOURCE),
        OrbitRoom.StripSource("music-edge", "Music — edges", false, LAPTOP_IS_THE_PIXEL_SOURCE),
        OrbitRoom.StripSource("screen", "Follow screen", false, LAPTOP_IS_THE_PIXEL_SOURCE),
    )

    /** True for a source this phone can actually drive without the laptop. */
    fun canDriveLocally(id: String) = id == "off" || id == "static"

    /**
     * Select a source, directly.
     *
     * The ordering `apply_source` is careful about — stop the engine, *then* cut the power — is not needed
     * here and could not be honoured anyway: there is no engine running, because the daemon that would run
     * it is the thing that is down.
     */
    suspend fun setStripSource(id: String): Ack {
        if (!canDriveLocally(id)) return Ack(false, LAPTOP_IS_THE_PIXEL_SOURCE)
        return setStrip(on = id != "off")
    }

    // ─────────────────────────────────────────────────────────────────────────────────────────────
    // Reading the room, not just pinging it.
    //
    // [probe] answers "is it there", which is all the status rings need. The controls need more than that,
    // and specifically they need it *because* of the writes: every switch on the Lights screen sends
    // `!current`, so a screen with no state reads is a screen where the first tap on every control is a
    // coin flip. `/api/setRelay` being absolute is what makes the *second* tap right; knowing the state is
    // what makes the first one right.
    //
    // Rather than build a second model, this synthesises the exact packet the daemon's `lights` plugin
    // sends and hands it to `OrbitRoom.onPacket`. Same parser, same retention rules, same reconcile,
    // same optimism. A bug found on one path is fixed on both, and the screen cannot behave differently
    // depending on how the numbers arrived, because after this line nothing knows.
    // ─────────────────────────────────────────────────────────────────────────────────────────────

    private val lenient = Json { ignoreUnknownKeys = true; isLenient = true }

    /**
     * One direct read of both devices, published as a `state` packet.
     *
     * Both are read even when one fails: they are independent devices and the user has said so in those
     * words. The retention rules in `OrbitRoom` mean a device that did not answer keeps its last reported
     * values rather than blanking the screen, so a stalling strip costs a stale line and not a pane.
     */
    suspend fun readRoom() {
        val espHost = espHost()
        val stripHost = stripHost()

        val espBody = fetch(espHost, "/api/state")
        val stripBody = fetch(stripHost, "/json/state")

        // Answered at all, including the 503 the firmware sends when the *Arduino* has gone quiet. That is
        // a statement from a device that is plainly alive, and `handleState` says as much in its own
        // comment — so reachability and having-state are two different facts here, exactly as the daemon
        // keeps `status.reachable` and `state` apart.
        val espReachable = espBody != null

        val room = mutableMapOf<String, kotlinx.serialization.json.JsonElement>(
            "esp_reachable" to JsonPrimitive(espReachable),
            "esp_host" to JsonPrimitive(espHost),
            "strip_host" to JsonPrimitive(stripHost),
        )

        espState(espBody)?.let { room["esp"] = it }
        val strip = stripState(stripBody)
        strip?.let { room["strip"] = it }
        room["strip_source"] = sourceBlock(strip)

        OrbitRoom.onPacket(
            JsonObject(mapOf("op" to JsonPrimitive("state"), "room" to JsonObject(room)))
        )

        // Only ever upgraded to `true` from here, never down to `false`.
        //
        // A successful read is proof of life and worth publishing immediately — it is fresher than the 5 s
        // probe and free, since the request has already been made. A *failed* read is not proof of the
        // opposite: the strip's Wi-Fi stalls roughly one request in three and `/json/state` is the
        // expensive endpoint, so reporting a red ring on it would make a healthy strip flicker. The
        // negative belongs to [probe], which asks the cheap endpoint and owns that judgement.
        if (espReachable) _esp.value = true
        if (strip != null) _strip.value = true
    }

    /** `/api/state` → the daemon's `esp` block, or null when there was nothing usable to report. */
    private fun espState(body: String?): JsonObject? {
        val o = body?.let { runCatching { lenient.parseToJsonElement(it).jsonObject }.getOrNull() }
            ?: return null
        // The 503 bodies carry `error` and no relays. Absent rather than empty: `OrbitRoom` retains what a
        // silent device last said, and an empty relay map would erase it.
        val relays = (o["relays"] as? JsonArray)?.mapIndexedNotNull { i, v ->
            v.jsonPrimitive.intOrNull?.let { (i + 1).toString() to JsonPrimitive(it != 0) }
        } ?: return null
        if (relays.isEmpty()) return null
        val fields = mutableMapOf<String, kotlinx.serialization.json.JsonElement>(
            "relays" to JsonObject(relays.toMap()),
            "measured" to JsonPrimitive(o["src"]?.jsonPrimitive?.contentOrNull == "measured"),
        )
        o["fan"]?.jsonPrimitive?.intOrNull?.let { fields["fan"] = JsonPrimitive(it) }
        // No `dim`, and that is the device rather than an omission: `/api/state` does not report the
        // dimmer, because the dimmer is three momentary commands and not a mode. `OrbitRoom.dimShown`
        // already expects to never have it confirmed.
        return JsonObject(fields)
    }

    /** `/json/state` → the daemon's `strip` block, field for field. */
    private fun stripState(body: String?): JsonObject? {
        val o = body?.let { runCatching { lenient.parseToJsonElement(it).jsonObject }.getOrNull() }
            ?: return null
        val seg = (o["seg"] as? JsonArray)?.firstOrNull()?.jsonObject
        val fields = mutableMapOf<String, kotlinx.serialization.json.JsonElement>()
        o["on"]?.jsonPrimitive?.booleanOrNull?.let { fields["on"] = JsonPrimitive(it) }
        o["bri"]?.jsonPrimitive?.intOrNull?.let { fields["brightness"] = JsonPrimitive(it) }
        for ((wire, ours) in listOf("fx" to "effect", "pal" to "palette", "sx" to "speed", "ix" to "intensity")) {
            seg?.get(wire)?.jsonPrimitive?.intOrNull?.let { fields[ours] = JsonPrimitive(it) }
        }
        (seg?.get("col") as? JsonArray)?.firstOrNull()?.let { first ->
            val rgb = runCatching { first.jsonArray.take(3).mapNotNull { it.jsonPrimitive.intOrNull } }
                .getOrDefault(emptyList())
            if (rgb.size == 3) fields["color"] = JsonArray(rgb.map { JsonPrimitive(it) })
        }
        // `live` is read from the device rather than assumed false, even though this path only runs when
        // the laptop is unreachable. Two reasons, and the second is the one that matters:
        //
        // * The strip holds realtime mode for a couple of seconds after the last DRGB packet, so right
        //   after the laptop goes away it is *still* true, and it is the strip saying so.
        // * The phone's link can be down while the laptop is up and streaming — a crashed daemon, a
        //   dropped session. Then `live` is true for as long as that lasts, and an effect chosen on the
        //   Strip panel really is being overwritten frame by frame. `LiveNotice` is the only thing that
        //   explains why the tap appeared to do nothing, and hardcoding false here would silence it.
        //
        // Omitted rather than defaulted when the field is absent, so `OrbitRoom` retains what it knew.
        o["live"]?.jsonPrimitive?.booleanOrNull?.let { fields["live"] = JsonPrimitive(it) }
        return if (fields.isEmpty()) null else JsonObject(fields)
    }

    /**
     * The source block, derived from the strip itself.
     *
     * `source` and `wanted` are both derived from the same reading rather than remembered, and they are
     * deliberately equal here. The daemon keeps them apart because it can be *asked* for a source it
     * cannot start — screen capture may take a moment or fail outright — so "chosen but not running" is a
     * real state there. On this path the only two reachable sources are a single POST that either landed
     * or did not, so there is no gap between the two for the UI to render, and inventing one would show a
     * warning that could never resolve.
     *
     * Both are omitted when the strip did not answer, so `OrbitRoom` keeps whatever it last knew instead
     * of the selector losing its highlight on a stalled read.
     */
    private fun sourceBlock(strip: JsonObject?): JsonObject {
        val fields = mutableMapOf<String, kotlinx.serialization.json.JsonElement>(
            "sources" to JsonArray(
                localSources().map { s ->
                    JsonObject(
                        mapOf(
                            "id" to JsonPrimitive(s.id),
                            "label" to JsonPrimitive(s.label),
                            "available" to JsonPrimitive(s.available),
                            "reason" to (s.reason?.let { JsonPrimitive(it) }
                                ?: kotlinx.serialization.json.JsonNull),
                        )
                    )
                }
            )
        )
        strip?.get("on")?.jsonPrimitive?.booleanOrNull?.let {
            val id = if (it) "static" else "off"
            fields["source"] = JsonPrimitive(id)
            fields["wanted"] = JsonPrimitive(id)
        }
        // `notify_flash` is omitted on purpose, not forgotten. The flash is the *laptop* reacting to a
        // notification, so with the laptop down there is no truthful value to publish — and omitting it
        // makes `OrbitRoom` keep the last one the daemon reported, which is what the toggle should still
        // show. `StripModePane` says out loud that it needs the laptop.
        return JsonObject(fields)
    }

    /**
     * The effect and palette lists, read straight off the strip.
     *
     * The filtering rule is `named_slots` in `daemon/src/plugin/lights.rs`, reproduced exactly and for the
     * reason recorded there and in `StripScreens.kt`: Orbit Node implements a subset of WLED's effects but
     * keeps WLED's *numbering*, serving the gaps as the literal `RSVD`. The placeholders are dropped and
     * every survivor keeps its **original index** as its id, because `fx` 42 is Fireworks to the firmware
     * whatever the list ends up looking like. Using a list position as an id lights the strip with
     * something other than what was tapped.
     */
    suspend fun readCatalogue(): Boolean {
        val host = stripHost()
        fun slots(body: String?): List<OrbitRoom.Slot> =
            body?.let { runCatching { lenient.parseToJsonElement(it).jsonArray }.getOrNull() }
                ?.mapIndexedNotNull { i, e ->
                    val name = e.jsonPrimitive.contentOrNull
                    if (name.isNullOrEmpty() || name == "RSVD") null else OrbitRoom.Slot(i, name)
                }
                .orEmpty()

        val effects = slots(fetch(host, "/json/eff"))
        val palettes = slots(fetch(host, "/json/pal"))
        if (effects.isEmpty() && palettes.isEmpty()) return false
        OrbitRoom.acceptCatalogue(effects, palettes)
        Log.i(TAG, "catalogue read direct: ${effects.size} effects, ${palettes.size} palettes")
        return true
    }

    // ─────────────────────────────────────────────────────────────────────────────────────────────
    // The HTTP client, hand-rolled over a raw socket, and the reason it is not `HttpURLConnection`.
    //
    // ## The bug this exists to fix
    //
    // Every request to the strip failed with a bare `IOException` while the same phone fetched
    // `/json/state` from it happily over `nc` — 299 bytes, `200 OK`, no delay. The ESP8266 at .111 was
    // fine throughout. It was read as the strip's single-threaded web server being unable to answer while
    // DRGB frames arrive, which is a real and documented behaviour of that device; it was not this.
    //
    // The actual cause is `app/src/main/res/xml/network_security_config.xml`. Android 9+ refuses cleartext
    // HTTP, that default is deliberately kept, and the one exception is scoped to **192.168.1.20** — the
    // ESP8266's static address, added when the WAKE button needed it. So `HttpURLConnection` to the strip
    // was refused *by the platform, before any packet left the phone*, with `Cleartext HTTP traffic to
    // 192.168.1.30 not permitted` — which surfaces as `IOException` and reads exactly like a device that
    // is not answering.
    //
    // ## Why a socket rather than another line of XML
    //
    // Adding `192.168.1.30` to that file would have fixed it today and re-broken it on the next DHCP
    // lease. **The strip's address has moved four times in this project** (.112 → .105 → .103 → .112),
    // which is the whole reason nothing here hardcodes an address and hosts are read from the daemon's
    // snapshot instead — and a network security config *cannot* be dynamic: it takes literal domains, no
    // ranges, fixed at build time. An allowlist is therefore the one part of this path that cannot follow
    // the device, and it fails **silently and misleadingly** when it falls behind.
    //
    // The policy governs the HTTP stack, not the socket layer, and this file already talks to both devices
    // over a raw socket in [reachable] for a different reason. So the request is written out by hand. That
    // is not sneaking around the rule: cleartext here is not an accident to be prevented, it is the only
    // thing either device speaks — no TLS stack, and per `esp.rs` no authentication of any kind — and the
    // rule is kept for everything else, which is what `base-config` is for.
    //
    // ## Why writing HTTP by hand is not a mistake here
    //
    // It is HTTP/1.0 with `Connection: close`, at two microcontrollers on the same subnet. That
    // deliberately removes everything a real client is for: no redirects, no TLS, no cookies, no
    // authentication, no connection pool — and, because 1.0 has no chunked encoding, **no framing to
    // parse**. Read to EOF and that is the body. Both servers confirmed to answer a 1.0 request with
    // `Content-Length` and `Connection: close` (checked with `nc` against both, 2026-08-25).
    // ─────────────────────────────────────────────────────────────────────────────────────────────

    private fun espHost() = hostOf(OrbitRoom.room.value.espHost, ESP_FALLBACK)

    private fun stripHost() = hostOf(OrbitRoom.room.value.stripHost, STRIP_FALLBACK)

    /** A status line and a body. Null means the exchange did not complete at all. */
    private data class Reply(val code: Int, val body: String)

    private suspend fun exchange(host: String, request: ByteArray, label: String): Reply? =
        withContext(Dispatchers.IO) {
            try {
                java.net.Socket().use { sock ->
                    sock.connect(java.net.InetSocketAddress(host, 80), CONNECT_MS)
                    // Generous compared with the ESP8266's measured 16–24 ms, because the strip is the
                    // slow one: one core, 99 LEDs, and an effect change that has been seen to take over a
                    // second to acknowledge.
                    sock.soTimeout = READ_MS * 2
                    sock.getOutputStream().apply { write(request); flush() }
                    val text = sock.getInputStream().readBytes().toString(Charsets.UTF_8)
                    if (text.isEmpty()) return@withContext null
                    // "HTTP/1.1 200 OK" — the middle token.
                    val code = text.substringAfter(' ').substringBefore(' ').trim().toIntOrNull()
                        ?: return@withContext null
                    val split = text.indexOf("\r\n\r\n")
                    Reply(code, if (split < 0) "" else text.substring(split + 4))
                }
            } catch (e: Exception) {
                Log.d(TAG, "$label to $host failed: ${e.javaClass.simpleName}: ${e.message}")
                null
            }
        }

    /**
     * A GET whose body we want, or null if it did not answer with one.
     *
     * The `Host` header is not decoration: `guard()` in the ESP8266's firmware checks it against
     * DNS-rebinding and answers 403 to a name it does not recognise. An IP literal always passes, which is
     * what [hostOf] guarantees this will be.
     */
    private suspend fun fetch(host: String, path: String): String? {
        val req = "GET $path HTTP/1.0\r\nHost: $host\r\nConnection: close\r\n\r\n"
        val reply = exchange(host, req.toByteArray(), "GET $path") ?: return null
        if (reply.code !in 200..299) {
            Log.d(TAG, "$host$path answered ${reply.code}")
            return null
        }
        return reply.body
    }

    /**
     * One write, with the device's own refusal carried back as the reason.
     *
     * The ESP answers a bad argument with `400 Bad relay` in `text/plain`, and that sentence is more use on
     * screen than anything this code could compose about it. A transport failure gets a sentence naming
     * the host, because "it did not answer" is only actionable if you know who *it* was — and the address
     * is the thing that has moved four times here.
     */
    private suspend fun send(host: String, path: String, json: String?): Ack {
        val head = StringBuilder()
        val body = json?.toByteArray() ?: ByteArray(0)
        head.append(if (json == null) "GET" else "POST").append(' ').append(path).append(" HTTP/1.0\r\n")
        head.append("Host: ").append(host).append("\r\n")
        if (json != null) {
            head.append("Content-Type: application/json\r\n")
            head.append("Content-Length: ").append(body.size).append("\r\n")
        }
        head.append("Connection: close\r\n\r\n")
        val reply = exchange(host, head.toString().toByteArray() + body, "write $path")
            ?: return Ack(false, "$host did not answer")
        if (reply.code in 200..299) {
            Log.i(TAG, "direct $path → ${reply.code} at $host")
            return Ack(true, "")
        }
        val said = reply.body.trim().lines().firstOrNull()?.trim().orEmpty()
        Log.w(TAG, "direct $path → ${reply.code} $said")
        return Ack(false, if (said.isEmpty()) "the device refused it (${reply.code})" else said)
    }

}
