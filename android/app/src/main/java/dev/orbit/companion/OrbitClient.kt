package dev.orbit.companion

import android.content.Context
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonObject
import java.io.BufferedReader
import java.io.InputStreamReader
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import javax.net.ssl.SSLSocket

/**
 * Client half of the Orbit protocol.
 *
 * Role note that cost real debugging time on the reference implementation: the device
 * that ANNOUNCES over UDP acts as the TLS **server**. So when the laptop announces and
 * we connect back, we are the TLS **client** — which is this class. Getting it
 * backwards produces "Unable to parse TLS packet header" with no further explanation.
 */
class OrbitClient(private val ctx: Context) {

    companion object {
        private const val TAG = "OrbitClient"
        private const val PREFS = "orbit"
        private const val KEY_DEVICE_ID = "device_id"
        private const val KEY_PINNED = "pinned_fingerprint_"
        private const val KEY_LAST_ADDR = "last_addr_"
        private const val KEY_LAST_PORT = "last_port_"
        private const val KEY_LAST_PEER = "last_peer_id"
        /**
         * The laptop, specifically — remembered apart from "whatever we spoke to last".
         *
         * Exists because a second daemon on the LAN took the phone's session and kept it: both hosts
         * answer the same solicit, `awaitAnnouncement` returned whichever shouted first, and
         * `rememberPeer` then overwrote [KEY_LAST_PEER] with it — so the phone had genuinely
         * forgotten the laptop and reconnected to the wrong machine every time. Symptom on the phone
         * was a laptop that looked connected while the real one showed no device at all.
         */
        private const val KEY_PRIMARY_PEER = "primary_peer_id"
        /** How long a non-laptop announcement is held while waiting to hear the laptop instead. */
        private const val PRIMARY_GRACE_MS = 4_000L
        private const val KEY_LAST_NAME = "last_peer_name"
    }

    private val prefs by lazy { ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE) }

    /** Stable per-install id, 32 hex chars, persisted. Never derived from hardware. */
    val deviceId: String by lazy {
        prefs.getString(KEY_DEVICE_ID, null) ?: run {
            val bytes = ByteArray(16).also { java.security.SecureRandom().nextBytes(it) }
            val id = bytes.joinToString("") { "%02x".format(it) }
            prefs.edit().putString(KEY_DEVICE_ID, id).apply()
            id
        }
    }

    val fingerprint: String get() = OrbitTls.ourFingerprint(deviceId)

    fun pinnedFor(peerId: String): String? = prefs.getString(KEY_PINNED + peerId, null)

    /**
     * Has any laptop been trusted on this phone?
     *
     * Exists so launching the app can start the background service without making the user
     * walk the pairing flow again. Checks for the *presence* of a pinned fingerprint rather
     * than reachability: whether the laptop is on the network right now is the service's
     * problem, and it already handles "not found" by retrying.
     */
    fun hasAnyPinnedPeer(): Boolean =
        prefs.all.keys.any { it.startsWith(KEY_PINNED) && prefs.getString(it, null) != null }

    /**
     * Remember where a peer was last reached.
     *
     * Needed because waiting for a UDP announcement is not a reliable way to find the laptop: the
     * announce is periodic, so a feature starting up can sit for most of an interval doing
     * nothing, and on a network that blocks broadcast it never arrives at all. A remembered
     * address usually still works — the laptop is on ethernet with a stable lease — so it is
     * tried first and the announcement becomes the fallback rather than the only route.
     */
    fun rememberPeer(peer: Identity, addr: java.net.InetAddress) {
        // A laptop claims the primary slot whenever we speak to one. Nothing else ever does, so a
        // desktop peer can be spoken to, remembered and reconnected to without displacing the laptop
        // as the thing this phone is *for*.
        if (peer.deviceType == DeviceType.LAPTOP) {
            prefs.edit().putString(KEY_PRIMARY_PEER, peer.deviceId).apply()
        }
        // A loopback address is never where the laptop *lives*.
        //
        // `127.0.0.1` in the advertised list means an `adb reverse` tunnel is open, and the service
        // tries it first on purpose — over a cable it is the fastest route there is and it cannot
        // hang. But the daemon's own note says what it is worth to anybody else: "to any device not
        // on the other end of the tunnel it is a refused connection". Persisting it as the laptop's
        // address meant that unplugging the cable left the phone with a remembered address that can
        // only ever fail, so every later reconnect fell back to waiting for a UDP broadcast.
        //
        // That is invisible on a LAN, where the broadcast arrives a moment later. It is fatal over
        // Tailscale, where it never arrives at all — which is precisely the case the remembered
        // address exists to serve. The ids and the port are still recorded; only the address is left
        // alone, so whatever real address was learned last survives the cable.
        if (addr.isLoopbackAddress) {
            Log.i(TAG, "linked over the USB tunnel; keeping the previously known address for ${peer.deviceName}")
            prefs.edit()
                .putString(KEY_LAST_PEER, peer.deviceId)
                .putString(KEY_LAST_NAME, peer.deviceName)
                .putString(KEY_LAST_NAME + peer.deviceId, peer.deviceName)
                .putInt(KEY_LAST_PORT + peer.deviceId, peer.tcpPort)
                .apply()
            return
        }
        prefs.edit()
            .putString(KEY_LAST_PEER, peer.deviceId)
            .putString(KEY_LAST_NAME, peer.deviceName)
            // Per peer as well as globally. The global key is "the name of whoever we spoke to last",
            // which is the wrong name to draw once more than one peer exists.
            .putString(KEY_LAST_NAME + peer.deviceId, peer.deviceName)
            .putString(KEY_LAST_ADDR + peer.deviceId, addr.hostAddress)
            .putInt(KEY_LAST_PORT + peer.deviceId, peer.tcpPort)
            .apply()
    }

    /**
     * The last known peer and address, if any. Only returns a peer that is actually *paired* —
     * a remembered address for a device whose certificate was never pinned is not something to
     * reconnect to unprompted.
     */
    fun lastKnownPeer(): Pair<Identity, java.net.InetAddress>? =
        remembered(prefs.getString(KEY_PRIMARY_PEER, null))
            ?: remembered(prefs.getString(KEY_LAST_PEER, null))

    /** The remembered identity and address for one peer id, if it is paired and we have an address. */
    private fun remembered(peerId: String?): Pair<Identity, java.net.InetAddress>? {
        val id = peerId ?: return null
        if (pinnedFor(id) == null) return null
        val host = prefs.getString(KEY_LAST_ADDR + id, null) ?: return null
        val port = prefs.getInt(KEY_LAST_PORT + id, ORBIT_PORT)
        val name = prefs.getString(KEY_LAST_NAME + id, null)
            ?: prefs.getString(KEY_LAST_NAME, "laptop") ?: "laptop"
        val addr = runCatching { java.net.InetAddress.getByName(host) }.getOrNull() ?: return null
        return Identity(
            deviceId = id,
            deviceName = name,
            deviceType = DeviceType.LAPTOP,
            tcpPort = port,
        ) to addr
    }

    fun pin(peerId: String, fp: String) =
        prefs.edit().putString(KEY_PINNED + peerId, fp).apply()

    private fun ourIdentity(): Identity = Identity(
        deviceId = deviceId,
        deviceName = android.os.Build.MODEL ?: "Android",
        deviceType = DeviceType.PHONE,
        capabilities = PhoneCapabilities.probe(ctx),
        // Single source of truth, so what we advertise cannot drift from what we route.
        plugins = OrbitService.PLUGIN_IDS,
        addresses = localIpv4Addresses(),
    )

    /**
     * Ask, instead of only listening: broadcast our own identity so the laptop answers immediately.
     *
     * Discovery used to be one-directional — the laptop announced on a timer and we waited. That put the
     * whole reconnect time on a schedule this phone could not influence, and it fails worst in the case
     * that matters: **a Wi-Fi client in power save does not receive broadcast frames.** The access point
     * buffers unicast for a sleeping client and discards broadcast rather than queueing it, so the
     * laptop's announcement can simply never arrive over Wi-Fi however often it is sent. Over USB
     * tethering there is no power save, which is exactly why the link came up with a cable and not
     * without one.
     *
     * A broadcast we send ourselves has none of that problem — our own radio is awake because we are
     * transmitting — and the laptop replies by unicast, which an access point *will* deliver.
     *
     * Best-effort by design: a failure here just means falling back to waiting, which is what happened
     * before this existed.
     */
    fun solicit() {
        var sock: DatagramSocket? = null
        try {
            sock = DatagramSocket().apply { broadcast = true }
            // `toLine` already terminates with a newline, which is what the daemon's line reader expects.
            val line = ourIdentity().toPacket().toLine().toByteArray()
            for (b in broadcastAddresses()) {
                runCatching {
                    sock.send(DatagramPacket(line, line.size, b, ORBIT_PORT))
                }.onFailure { Log.i(TAG, "solicit to $b failed: ${it.message}") }
            }
        } catch (e: Exception) {
            Log.d(TAG, "solicit failed: ${e.message}")
        } finally {
            sock?.close()
        }
    }

    /**
     * Listen for a laptop announcing itself. Returns the first valid identity.
     *
     * Times out rather than blocking forever: this runs inside a foreground service
     * that Android may kill at any moment (§3.4), so every wait must be bounded and
     * every restart must be cheap.
     *
     * **Sliced, not one long receive.** A single `receive()` with a 60 s timeout was uninterruptible, and
     * that is worse than slow: a socket bound before the network changed may never receive on the new
     * interface at all, so the phone sat deaf — holding port 5290 — for a minute after walking into
     * Wi-Fi, exactly when it looks broken. `abandon` is polled between slices so the caller's
     * connectivity callback can cut the wait short; returning then lets the caller loop and **rebind**,
     * which is the part that actually fixes the dead socket.
     *
     * Each slice also re-[solicit]s, so the laptop is asked again rather than only on entry — cheap, and
     * it covers a laptop that was not yet up when we first asked.
     */
    suspend fun awaitAnnouncement(
        timeoutMs: Int = 30_000,
        sliceMs: Int = 1_000,
        abandon: () -> Boolean = { false },
    ): Pair<Identity, InetAddress>? =
        withContext(Dispatchers.IO) {
            var sock: DatagramSocket? = null
            val deadline = System.currentTimeMillis() + timeoutMs
            try {
                sock = DatagramSocket(null).apply {
                    reuseAddress = true
                    broadcast = true
                    bind(InetSocketAddress(ORBIT_PORT))
                    soTimeout = sliceMs.coerceAtMost(timeoutMs)
                }
                solicit()
                val buf = ByteArray(65535)
                val dp = DatagramPacket(buf, buf.size)
                // Only meaningful once a laptop has ever been paired. Before that there is nothing to
                // prefer, so the first peer to answer is the right answer.
                val primaryId = prefs.getString(KEY_PRIMARY_PEER, null)
                var fallback: Pair<Identity, InetAddress>? = null
                var fallbackAt = 0L
                while (true) {
                    if (abandon()) {
                        Log.i(TAG, "abandoning the wait; the network changed and this socket may be stale")
                        return@withContext null
                    }
                    if (System.currentTimeMillis() >= deadline) {
                        Log.i(TAG, "gave up waiting for an announcement")
                        return@withContext null
                    }
                    try {
                        sock.receive(dp)
                    } catch (t: java.net.SocketTimeoutException) {
                        // One quiet slice, not a failure. Ask again and keep waiting — unless a
                        // non-laptop peer has been waiting out its grace, in which case the laptop has
                        // had its chance and something reachable beats nothing.
                        fallback?.let {
                            if (System.currentTimeMillis() - fallbackAt >= PRIMARY_GRACE_MS) {
                                Log.i(TAG, "no laptop answered; falling back to ${it.first.deviceName}")
                                return@withContext it
                            }
                        }
                        solicit()
                        continue
                    }
                    val text = String(dp.data, 0, dp.length)
                    val parsed = packetFromLine(text)
                    if (parsed == null) {
                        // Logged loudly and permanently. An announcement that arrives and fails to
                        // parse is invisible otherwise — the phone simply never discovers the
                        // laptop, and every symptom points at the network instead of at a field
                        // that changed shape. Worth one line per broadcast to never chase that again.
                        Log.w(TAG, "announcement did not parse, IGNORING: ${text.take(300)}")
                        continue
                    }
                    val pkt = parsed as? Packet.IdentityPacket ?: run {
                        Log.d(TAG, "not an identity packet: $parsed")
                        null
                    } ?: continue
                    if (pkt.protocolVersion != PROTOCOL_VERSION) {
                        Log.w(TAG, "ignoring peer: protocol ${pkt.protocolVersion} != $PROTOCOL_VERSION")
                        continue
                    }
                    if (pkt.deviceId == deviceId) continue   // our own echo
                    val id = Identity(
                        pkt.deviceId, pkt.deviceName, pkt.deviceType,
                        pkt.protocolVersion, pkt.tcpPort, pkt.capabilities,
                        pkt.plugins, pkt.addresses
                    )
                    Log.i(TAG, "heard ${id.deviceName} from ${dp.address} (advertised ${id.addresses})")

                    // More than one machine on this LAN can answer a solicit, and taking the first
                    // one is how the phone ended up bound to the hub while the laptop sat idle. A
                    // laptop is taken immediately; anything else is held briefly in case the laptop
                    // is simply slower to answer, and only accepted once that grace has passed.
                    //
                    // The grace is not a delay in the common case: with one peer, or with the laptop
                    // answering at all, this returns on the first or second packet as before.
                    if (id.deviceType == DeviceType.LAPTOP || primaryId == null) {
                        return@withContext id to dp.address
                    }
                    if (fallback == null) {
                        fallback = id to dp.address
                        fallbackAt = System.currentTimeMillis()
                        Log.i(TAG, "holding ${id.deviceName} briefly; waiting to hear the laptop")
                    }
                    continue
                }
                @Suppress("UNREACHABLE_CODE") null
            } catch (e: Exception) {
                Log.d(TAG, "awaitAnnouncement ended: ${e.message}")
                null
            } finally {
                sock?.close()
            }
        }

    /** Result of a connection attempt, so the UI can explain failures (§3.2). */
    sealed class ConnectResult {
        data class Ok(val peer: Identity, val fingerprint: String, val pinned: Boolean) : ConnectResult()
        data class Failed(val reason: String) : ConnectResult()
    }

    /**
     * Open a persistent link: handshake, exchange identities, then keep the socket for
     * plugin traffic. Returns null on failure.
     *
     * The one-shot [connect] below stays for the pairing screen, which only needs to
     * show a fingerprint and hang up.
     */
    /**
     * How long to wait for a TCP connect on the LAN.
     *
     * 8 s was the original, and it is the right order for a link that might traverse anything. On a local
     * network it is wrong by an order of magnitude: a peer that is present answers in single-digit
     * milliseconds, and a peer that is absent will not answer at all. The cost was measured — walking two
     * advertised addresses where the first was dead spent 8 s per cycle discovering what a SYN would have
     * told us immediately, and reconnect took 54 s instead of seconds.
     *
     * 2 s keeps a wide margin over a congested Wi-Fi round trip while making a dead address cheap to rule
     * out. It is deliberately not shorter: a phone that has just woken its radio can be slow for the first
     * packet, and treating that as "absent" would drop a link that was about to work.
     */
    private val lanConnectMs = 2_000

    suspend fun openLink(
        peer: Identity,
        addr: InetAddress,
        /**
         * Where inbound plugin messages go. Passed in rather than set afterwards because
         * the reader starts before this function returns: a callback installed later
         * would miss whatever the daemon sends on connect, and it sends
         * `notification/sync_request` on every session open.
         */
        onPlugin: (Packet.PluginMessage) -> Unit = {},
    ): OrbitLink? =
        withContext(Dispatchers.IO) {
            val pinned = pinnedFor(peer.deviceId)
            val tofu = OrbitTls.TofuTrustManager()
            val trust = pinned?.let { OrbitTls.PinnedTrustManager(it) } ?: tofu
            try {
                val ctxSsl = OrbitTls.sslContext(deviceId, trust)
                val plain = Socket()
                plain.tcpNoDelay = true
                plain.connect(InetSocketAddress(addr, peer.tcpPort), lanConnectMs)
                val sock = ctxSsl.socketFactory
                    .createSocket(plain, addr.hostAddress, peer.tcpPort, true) as SSLSocket
                sock.useClientMode = true
                // No read timeout: the link is long-lived and idle is normal. The service
                // detects death via isAlive / write failure instead.
                sock.soTimeout = 0
                sock.startHandshake()

                sock.outputStream.write(ourIdentity().toPacket().toLine().toByteArray())
                sock.outputStream.flush()

                // Record where this worked, so a later feature does not have to wait for a
                // broadcast to find the same laptop again.
                rememberPeer(peer, addr)
                OrbitLink(sock, onPlugin).also { it.startReader() }
            } catch (e: Exception) {
                Log.w(TAG, "openLink failed: ${e.message}")
                null
            }
        }

    /**
     * Connect to a peer and exchange identities.
     *
     * If we already have a pinned fingerprint for this peer we require it; otherwise we
     * accept once and report what we saw so the user can confirm.
     */
    suspend fun connect(peer: Identity, addr: InetAddress): ConnectResult =
        withContext(Dispatchers.IO) {
            val pinned = pinnedFor(peer.deviceId)
            val tofu = OrbitTls.TofuTrustManager()
            val trust = pinned?.let { OrbitTls.PinnedTrustManager(it) } ?: tofu
            var socket: SSLSocket? = null
            try {
                val ctxSsl = OrbitTls.sslContext(deviceId, trust)
                val plain = Socket()
                plain.tcpNoDelay = true   // virtual input is jitter-bound; never Nagle
                plain.connect(InetSocketAddress(addr, peer.tcpPort), lanConnectMs)
                socket = ctxSsl.socketFactory.createSocket(plain, addr.hostAddress, peer.tcpPort, true) as SSLSocket
                socket.useClientMode = true
                socket.soTimeout = 10_000
                socket.startHandshake()

                val seen = pinned ?: tofu.seenFingerprint
                    ?: return@withContext ConnectResult.Failed("handshake produced no peer certificate")

                socket.outputStream.write(ourIdentity().toPacket().toLine().toByteArray())
                socket.outputStream.flush()

                // The daemon sends its identity on connect too; read it if offered.
                val reader = BufferedReader(InputStreamReader(socket.inputStream))
                val line = try { reader.readLine() } catch (_: Exception) { null }
                val theirs = line?.let { packetFromLine(it) as? Packet.IdentityPacket }
                if (theirs != null) {
                    Log.i(TAG, "peer confirmed: ${theirs.deviceName} plugins=${theirs.plugins.size}")
                }

                ConnectResult.Ok(peer, seen, pinned != null)
            } catch (e: Exception) {
                ConnectResult.Failed(e.message ?: e.javaClass.simpleName)
            } finally {
                try { socket?.close() } catch (_: Exception) {}
            }
        }
}
