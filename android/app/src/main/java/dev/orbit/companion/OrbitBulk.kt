package dev.orbit.companion

import android.util.Log
import java.io.BufferedInputStream
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import javax.net.ssl.SSLSocket
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/**
 * The bulk plane, phone side. See `docs/PROTOCOL.md` -> *The bulk plane*.
 *
 * A second TLS connection carrying binary frames instead of newline JSON, because video cannot
 * ride the control session: base64 costs 33% (measured at 33.6% on a real transfer), so a 6 Mbps
 * stream would become 8 Mbps on a link that measures around 13 Mbps at home.
 *
 * ## Two things that are easy to get wrong
 *
 * 1. **The laptop writes its own `identity` packet before it knows which plane this connection
 *    is** — it writes first and reads second. So the first line to arrive is always an identity,
 *    and `bulk_accept` is the *second*. Parsing the accept off the wrong line makes a working
 *    stream look like a refusal with no reason attached.
 * 2. **Framing is a 4-byte big-endian length followed by exactly that many bytes.** One frame is
 *    one H.264 access unit. `DataOutputStream` is not used because its `writeInt` plus a separate
 *    `write` can interleave with another thread's frame; this class owns the stream and writes
 *    both parts under one lock.
 *
 * ## Which direction a connection runs
 *
 * Both, depending on the `stream` label, and never both at once. `webcam`, `mirror-in` and
 * `audio-in` are opened here and then written to ([sendFrame]); `mirror-out` is opened here and
 * then only read from ([readFrame]), because for that stream the laptop is the producer. The two halves share
 * the socket and the framing but not a thread, and mixing them on one stream would deadlock both
 * ends — each waiting politely for the other's first frame.
 */
class OrbitBulk private constructor(
    private val socket: SSLSocket,
    private val out: OutputStream,
    private val input: InputStream,
    /**
     * Which bucket [OrbitCost] should charge these bytes to.
     *
     * Every bulk stream used to be charged to `"mirror"`, which was fine while every bulk stream
     * *was* mirroring. `audio-in` is a continuous 1.536 Mbps for as long as it is on — far and away
     * the app's largest consumer — and burying that inside the mirroring total would make the cost
     * report actively misleading about which feature to turn off.
     */
    private val costLabel: String,
) {
    companion object {
        private const val TAG = "OrbitBulk"
        /** Matches the daemon's cap. A larger announced length is a desynchronised stream. */
        private const val MAX_FRAME = 8 * 1024 * 1024

        /** Shared, because a keep-alive carries no data and allocating for it every five
         *  seconds for the life of a stream is pure garbage. Never written to. */
        private val EMPTY_FRAME = ByteArray(0)

        /**
         * Open a bulk connection and negotiate a stream.
         *
         * Returns null on any failure, having logged the reason — a stream that will not start is
         * normal (the laptop may have the feature switched off) and must not throw into a
         * capture pipeline.
         */
        fun open(
            client: OrbitClient,
            peer: Identity,
            addr: InetAddress,
            stream: String,
            width: Int,
            height: Int,
            fps: Int,
            target: String = "",
            /**
             * Degrees the laptop should rotate frames clockwise to make them upright.
             *
             * Sent from here because only the phone knows both halves — the camera's sensor orientation
             * and how the device is being held — and applied on the laptop because rotating pixels costs
             * power that the phone has less of. Zero for screen mirroring, which is already upright.
             */
            rotation: Int = 0,
            /**
             * Audio only: the PCM format this connection will carry.
             *
             * Separate from [fps] because audio has no framerate and packing 48000 into a field the
             * laptop prints in its `width` column would report the stream as 48000x2. Zero means
             * "not audio", and the fields are then omitted from the JSON entirely so an older
             * laptop sees exactly the packet it saw before.
             */
            sampleRate: Int = 0,
            channels: Int = 0,
        ): OrbitBulk? {
            return try {
                val pinned = client.pinnedFor(peer.deviceId)
                val trust = pinned?.let { OrbitTls.PinnedTrustManager(it) }
                    ?: OrbitTls.TofuTrustManager()
                val ctx = OrbitTls.sslContext(client.deviceId, trust)
                val plain = Socket()
                // Bulk is throughput-bound, not latency-bound, but a video frame still should
                // not wait for a full segment — Nagle would add a frame of delay at low bitrates.
                plain.tcpNoDelay = true
                plain.connect(InetSocketAddress(addr, peer.tcpPort), 8_000)
                val sock = ctx.socketFactory
                    .createSocket(plain, addr.hostAddress, peer.tcpPort, true) as SSLSocket
                sock.useClientMode = true
                // Long-lived and legitimately idle between frames on a static screen.
                sock.soTimeout = 0
                sock.startHandshake()

                val out = sock.outputStream
                val ins = BufferedInputStream(sock.inputStream)

                val open = buildJsonObject {
                    put("type", "bulk_open")
                    put("device_id", client.deviceId)
                    put("stream", stream)
                    put("width", width)
                    put("height", height)
                    put("fps", fps)
                    if (target.isNotEmpty()) put("target", target)
                    if (rotation != 0) put("rotation", rotation)
                    if (sampleRate != 0) put("sample_rate", sampleRate)
                    if (channels != 0) put("channels", channels)
                }
                out.write((orbitJson.encodeToString(JsonObject.serializer(), open) + "\n")
                    .toByteArray())
                out.flush()

                // Read past the laptop's identity to find the accept. See the class note.
                var accepted = false
                var reason = "no accept received"
                for (attempt in 0 until 3) {
                    val line = readLine(ins) ?: break
                    val obj = runCatching {
                        orbitJson.parseToJsonElement(line) as JsonObject
                    }.getOrNull() ?: continue
                    val type = obj["type"]?.jsonPrimitive?.contentOrNull ?: ""
                    if (type == "identity") continue
                    accepted = obj["ok"]?.jsonPrimitive?.booleanOrNull ?: false
                    reason = obj["reason"]?.jsonPrimitive?.contentOrNull
                        ?.ifEmpty { "refused without a reason" }
                        ?: "refused without a reason"
                    break
                }
                if (!accepted) {
                    Log.w(TAG, "laptop refused the $stream stream: $reason")
                    runCatching { sock.close() }
                    return null
                }
                if (sampleRate != 0) {
                    Log.i(TAG, "bulk plane open for $stream at $sampleRate Hz x$channels")
                } else {
                    Log.i(TAG, "bulk plane open for $stream at ${width}x$height@$fps")
                }
                OrbitBulk(sock, out, ins, if (stream == "audio-in") "audio" else "mirror")
            } catch (e: Exception) {
                Log.w(TAG, "could not open the bulk plane: ${e.message}")
                null
            }
        }

        /** Read one newline-delimited line without over-reading into the binary that follows. */
        private fun readLine(ins: InputStream): String? {
            val sb = StringBuilder()
            while (true) {
                val b = ins.read()
                if (b < 0) return if (sb.isEmpty()) null else sb.toString()
                if (b == '\n'.code) return sb.toString()
                sb.append(b.toChar())
            }
        }
    }

    private val writeLock = Any()
    @Volatile private var alive = true

    val isAlive: Boolean get() = alive && !socket.isClosed

    /** Send one access unit. False means the peer is gone. */
    fun sendFrame(data: ByteArray, offset: Int = 0, length: Int = data.size): Boolean {
        if (length > MAX_FRAME) {
            Log.w(TAG, "refusing to send a $length-byte frame")
            return false
        }
        return try {
            synchronized(writeLock) {
                out.write(
                    byteArrayOf(
                        (length ushr 24).toByte(), (length ushr 16).toByte(),
                        (length ushr 8).toByte(), length.toByte(),
                    )
                )
                out.write(data, offset, length)
                // Flushed per frame: pairing a frame with the next one to save a syscall costs a
                // whole frame interval of latency, which is the one thing mirroring cannot spend.
                out.flush()
            }
            OrbitCost.countTx(costLabel, length + 4)
            true
        } catch (e: Exception) {
            Log.d(TAG, "bulk send failed: ${e.message}")
            alive = false
            false
        }
    }

    /**
     * Read one frame, blocking until it arrives. Null means the stream is over.
     *
     * "One frame" is whatever the sender put in one, and for `mirror-out` that is **one NAL unit,
     * not one access unit**: the daemon's `pump_raw_to_frames` cuts the H.264 byte stream at every
     * Annex-B start code, so a keyframe arrives as an SPS, a PPS and a slice in three separate
     * frames. Framing is transport, not semantics — reassembling is the caller's job, and
     * [MirrorOutActivity] does it.
     *
     * Only one thread may call this. Framing is stateful — a length and then exactly that many
     * bytes — so two concurrent readers would each take part of the other's frame and every
     * subsequent length would be read out of the middle of a picture. There is no lock here
     * because a lock would hide that mistake rather than fix it: the frames would be atomic but
     * arrive interleaved at two consumers, which for a decoder is the same corruption.
     *
     * Nothing here has a timeout, by design: `soTimeout` is 0 because a static laptop screen
     * legitimately produces no frames for seconds at a time, and a read timeout would report
     * that as a dead link. Teardown therefore has to unblock this by *closing the socket*, which
     * makes the pending read throw and this return null. Cancelling a coroutine does not
     * interrupt it — there is no suspension point in a blocking socket read.
     */
    fun readFrame(): ByteArray? {
        return try {
            val header = ByteArray(4)
            if (!readFully(header, 4)) {
                // EOF exactly on a frame boundary is the peer hanging up cleanly, which is how
                // a stream normally ends. Not worth a warning.
                alive = false
                return null
            }
            // Assembled through Long, not Int. A length with the top bit set — from a
            // desynchronised stream or a peer speaking something else — becomes a negative Int,
            // and a negative length passes a naive `> MAX_FRAME` check and then throws
            // NegativeArraySizeException from somewhere that says nothing about framing.
            val len = ((header[0].toLong() and 0xff) shl 24) or
                ((header[1].toLong() and 0xff) shl 16) or
                ((header[2].toLong() and 0xff) shl 8) or
                (header[3].toLong() and 0xff)
            if (len > MAX_FRAME) {
                // Not recoverable: the length was read from what is really picture data, so the
                // stream position is meaningless from here on and resynchronising would mean
                // guessing. Fail loudly at a known point instead of decoding garbage.
                Log.w(TAG, "peer announced a $len-byte frame, over the $MAX_FRAME cap — the " +
                    "stream is desynchronised; dropping the connection")
                alive = false
                return null
            }
            // Length zero is the keep-alive the sender uses to prove a still screen is not a
            // dead link. Returned as an empty array rather than skipped, so the caller can tell
            // "nothing to decode" from "the stream ended".
            if (len == 0L) return EMPTY_FRAME
            val body = ByteArray(len.toInt())
            if (!readFully(body, len.toInt())) {
                // Mid-frame EOF is a different event from a clean one and worth saying so: the
                // peer died while sending rather than finishing.
                Log.w(TAG, "peer closed mid-frame after announcing $len bytes")
                alive = false
                return null
            }
            OrbitCost.countRx(costLabel, len.toInt() + 4)
            body
        } catch (e: Exception) {
            Log.d(TAG, "bulk read ended: ${e.message}")
            alive = false
            null
        }
    }

    /**
     * Fill [need] bytes of [dst], looping until they are all there. False on EOF.
     *
     * The loop is the whole point. A single `read` is allowed to return fewer bytes than asked
     * for — routinely does, once a frame is larger than a TCP segment or the TLS record boundary
     * falls mid-frame — so treating one call as complete leaves the rest of the frame to be read
     * as the *next* frame's length. The stream then never resynchronises, and the symptom is
     * video that decodes for a moment and then turns to blocks, minutes away from the cause.
     */
    private fun readFully(dst: ByteArray, need: Int): Boolean {
        var off = 0
        while (off < need) {
            val n = input.read(dst, off, need - off)
            if (n < 0) return false
            off += n
        }
        return true
    }

    /** Zero-length keep-alive, so a static screen does not look like a dead connection. */
    fun keepAlive(): Boolean = sendFrame(ByteArray(0))

    fun close() {
        alive = false
        runCatching { socket.close() }
    }
}
