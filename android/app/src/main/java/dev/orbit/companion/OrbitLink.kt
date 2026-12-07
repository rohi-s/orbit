package dev.orbit.companion

import android.util.Log
import kotlinx.coroutines.*
import java.io.BufferedReader
import java.io.InputStreamReader
import javax.net.ssl.SSLSocket

/**
 * A live connection to the laptop.
 *
 * Deliberately small: it owns a socket, a reader coroutine, and a send method. All
 * policy — when to reconnect, what to send — lives in [OrbitService], because the
 * service is what Android kills and restarts (§3.4) and this must not hold state that
 * would need restoring.
 *
 * Two things were added for Phase 3, both forced by there now being more than one
 * plugin sharing this socket:
 *
 *  * **[onPlugin]**, so inbound plugin messages reach a handler instead of a log line.
 *  * **A write lock.** With clipboard, media, notifications and a file transfer all
 *    producing packets, two threads calling [send] concurrently would interleave their
 *    bytes inside one line. The transport is newline-delimited JSON, so that does not
 *    corrupt one packet — it desynchronises the peer's reader for the rest of the
 *    session, and the symptom (a stream of undecodable-packet warnings minutes later)
 *    points nowhere near the cause.
 */
class OrbitLink(
    private val socket: SSLSocket,
    /**
     * Called on the reader thread for every inbound plugin message, in arrival order.
     *
     * Synchronous by design: [OrbitFileTransfer] needs chunks applied in the order they
     * arrived, and handing them to a dispatcher would reintroduce the possibility of
     * reordering. It also gives free flow control — while a handler works, we are not
     * reading, so the TCP window closes and the sender slows down.
     */
    private val onPlugin: (Packet.PluginMessage) -> Unit = {},
) {

    companion object { private const val TAG = "OrbitLink" }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    @Volatile private var alive = true

    /** Guards the output stream. See the class note on why interleaving is expensive. */
    private val writeLock = Any()

    /**
     * When a byte was last *received*. The only trustworthy evidence the peer is still there.
     *
     * A successful `write()` proves nothing: the kernel accepts bytes into the send buffer, so on a
     * half-open connection — the laptop gone, no FIN or RST ever delivered — every send succeeds and
     * the link looks perfectly healthy while nothing arrives at the other end. That is not
     * theoretical; it is what happened. The daemon logged a session open with no matching close, the
     * OS showed no socket on port 5290 at all, and the phone went on logging `battery sent` for
     * writes that went nowhere. A scan sent in that state vanishes silently.
     */
    @Volatile var lastRxMs: Long = System.currentTimeMillis()
        private set

    val isAlive: Boolean get() = alive && !socket.isClosed

    /**
     * Ask the peer to prove it is there.
     *
     * Ping/Pong already exists in the protocol and the daemon answers it, so this costs one tiny
     * packet each way and needs no protocol change. Call it, wait, then check [lastRxMs]: if no pong
     * came back the link is dead regardless of what [isAlive] claims.
     */
    fun probe(): Boolean = send(Packet.Ping(nonce = System.nanoTime()))

    fun startReader() {
        scope.launch {
            try {
                val reader = BufferedReader(InputStreamReader(socket.inputStream))
                while (isActive) {
                    val line = reader.readLine() ?: break
                    // Before anything else, and for *every* line including a pong: this timestamp is
                    // what the liveness check reads, so it must not depend on the packet decoding.
                    lastRxMs = System.currentTimeMillis()
                    // Counted before decoding, and counted per plugin only for plugin
                    // packets: attributing TLS and framing overhead to whichever plugin
                    // happened to be talking would be a guess, and §4.2 does not accept
                    // guesses. The whole-app TrafficStats figure is what accounts for it.
                    val pkt = packetFromLine(line)
                    if (pkt is Packet.PluginMessage) {
                        // UTF-8 byte length, not character count: notification text is
                        // full of emoji and non-Latin scripts, and `length` would report
                        // a third of the bytes those actually cost on the radio. +1 for
                        // the newline the framing consumed.
                        OrbitCost.countRx(pkt.plugin, line.toByteArray().size + 1)
                    }
                    when (pkt) {
                        is Packet.IdentityPacket ->
                            Log.i(TAG, "peer identity: ${pkt.deviceName}")
                        is Packet.Ping -> send(Packet.Pong(pkt.nonce))
                        is Packet.PluginMessage ->
                            // Never let a handler's failure kill the reader: the link is
                            // the only way back to the laptop, and losing it over one
                            // malformed body would take every other plugin down too.
                            try { onPlugin(pkt) } catch (e: Exception) {
                                Log.w(TAG, "handler for ${pkt.plugin} threw: ${e.message}")
                            }
                        null -> Log.d(TAG, "undecodable packet, ignored")
                        else -> Log.d(TAG, "unhandled packet: $pkt")
                    }
                }
            } catch (e: Exception) {
                Log.d(TAG, "reader ended: ${e.message}")
            } finally {
                alive = false
                // The socket closing is the earliest reliable signal that the link is
                // gone. OrbitCost buckets its battery samples on this, so a stale `true`
                // here would mis-attribute idle drain to a link that was not up.
                OrbitBus.setLinkUp(false)
            }
        }
    }

    /** Send one packet. Marks the link dead on failure rather than throwing. */
    fun send(p: Packet): Boolean {
        val bytes = try {
            p.toLine().toByteArray()
        } catch (e: Exception) {
            // A body that will not serialise is a bug in the producer, not a dead link.
            Log.w(TAG, "could not encode packet: ${e.message}")
            return false
        }
        return try {
            synchronized(writeLock) {
                socket.outputStream.write(bytes)
                socket.outputStream.flush()
            }
            // Counted after a successful write, so the figure describes bytes that
            // actually left the phone rather than bytes we intended to send.
            if (p is Packet.PluginMessage) OrbitCost.countTx(p.plugin, bytes.size)
            true
        } catch (e: Exception) {
            Log.d(TAG, "send failed: ${e.message}")
            alive = false
            OrbitBus.setLinkUp(false)
            false
        }
    }

    fun close() {
        alive = false
        OrbitBus.setLinkUp(false)
        scope.cancel()
        runCatching { socket.close() }
    }
}
