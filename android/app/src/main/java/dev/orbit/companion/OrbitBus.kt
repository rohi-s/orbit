package dev.orbit.companion

import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.longOrNull

/**
 * In-process message bus between Orbit's components.
 *
 * ## Why this exists at all
 *
 * [OrbitNotificationListener] is a `NotificationListenerService`: the *system* binds it,
 * on its own schedule, whenever notification access is granted. [OrbitService] is a
 * foreground service that *we* start, and it is the thing that owns the TLS socket.
 * They are two separate `Service` instances that happen to share a process, and there is
 * no way to hand a socket from one to the other — a `Service` is not a place you can
 * reach into.
 *
 * The tempting alternatives are both wrong:
 *
 *  * **Give the listener its own socket.** Two TLS sessions from one phone means the
 *    daemon sees two devices with the same device id, and the pinned-certificate logic
 *    in `OrbitTls` has no way to tell which is which. It also doubles the idle keepalive
 *    cost, which is precisely the number §4 exists to keep honest.
 *  * **Bind the listener to the service.** `bindService` between two of our own services
 *    adds a lifecycle dependency in the direction Android will not honour: the system
 *    unbinds and rebinds the listener at will (§3.4), so the binding would be down
 *    exactly when a notification arrives.
 *
 * So: the socket stays owned by [OrbitService], and everything else talks to it through
 * these flows. The listener never learns that a network exists.
 *
 * ## Dropping is correct here
 *
 * With `replay = 0` and no subscriber, a `SharedFlow` discards. That is the behaviour we
 * want: no subscriber means [OrbitService] is dead or the link is down, and there is
 * nowhere for the message to go. The protocol already has the recovery mechanism — the
 * daemon sends `notification/sync_request` on every session open precisely because the
 * phone's listener is killed and restarted independently of the link.
 *
 * [send] suspends (real backpressure, for things that must not be lost — a dropped file
 * chunk is a corrupt file) while [offer] drops (for state snapshots and progress, where
 * the next one supersedes the last anyway).
 */
object OrbitBus {

    /** One outbound plugin body, tagged with the plugin id it will be attributed to. */
    data class Outgoing(val plugin: String, val body: JsonObject)

    /**
     * 32 slots, sized against the one bursty producer: a file transfer pumping 64 KiB
     * chunks, each ~87 KiB once base64'd. Smaller and [send] would spend its life
     * suspended for no gain; 128 would let a stalled socket accumulate ~11 MB of base64
     * strings on a phone RECON measured at 703 MB available, which is how the low-memory
     * killer decides the transfer is over.
     */
    private val _outbound = MutableSharedFlow<Outgoing>(replay = 0, extraBufferCapacity = 32)
    val outbound: SharedFlow<Outgoing> = _outbound.asSharedFlow()

    /**
     * Inbound traffic, but **only for plugins that live outside [OrbitService]** — which
     * today means `notification` and nothing else. `media`, `filetransfer` and
     * `plugin-cost` are handled by objects the service owns, so the service calls them
     * directly rather than routing through here.
     *
     * That is not a stylistic choice. File-transfer chunks must be applied in the order
     * they arrived, and a flow with a coroutine collector reintroduces the possibility of
     * reordering; a direct call from the reader thread cannot reorder by construction.
     */
    private val _inbound = MutableSharedFlow<Packet.PluginMessage>(replay = 0, extraBufferCapacity = 64)
    val inbound: SharedFlow<Packet.PluginMessage> = _inbound.asSharedFlow()

    /**
     * Whether the link to the laptop is currently up.
     *
     * Read by [OrbitCost] to decide which bucket a battery-current sample belongs in.
     * It is a `StateFlow` rather than a callback because the sampler wants the value
     * *now*, at an arbitrary moment, not a notification when it changed.
     */
    private val _linkUp = MutableStateFlow(false)
    val linkUp: StateFlow<Boolean> = _linkUp.asStateFlow()

    fun setLinkUp(up: Boolean) { _linkUp.value = up }

    /** Backpressured send. Use for anything whose loss would be a correctness bug. */
    suspend fun send(plugin: String, body: JsonObject) =
        _outbound.emit(Outgoing(plugin, body))

    /** Lossy send. Use for snapshots and progress, where the next one supersedes this. */
    fun offer(plugin: String, body: JsonObject): Boolean =
        _outbound.tryEmit(Outgoing(plugin, body))

    /** Deliver an inbound packet to the out-of-service handlers. */
    fun deliver(pkt: Packet.PluginMessage): Boolean = _inbound.tryEmit(pkt)
}

// ---------------------------------------------------------------------------
// Body-reading helpers.
//
// Every inbound body is free-form JSON, and PROTOCOL.md's rule is that a body without a
// recognised shape is ignored with a log line and never an error. `jsonPrimitive` throws
// on a type mismatch, which would turn a peer's typo into a crashed reader thread, so
// everything below casts and returns null instead.
// ---------------------------------------------------------------------------

internal fun JsonObject.str(key: String): String? =
    (this[key] as? JsonPrimitive)?.contentOrNull

internal fun JsonObject.int(key: String): Int? =
    (this[key] as? JsonPrimitive)?.intOrNull

internal fun JsonObject.long(key: String): Long? =
    (this[key] as? JsonPrimitive)?.longOrNull

internal fun JsonObject.bool(key: String): Boolean? =
    (this[key] as? JsonPrimitive)?.booleanOrNull

internal fun JsonObject.dbl(key: String): Double? =
    (this[key] as? JsonPrimitive)?.doubleOrNull
