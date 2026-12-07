package dev.orbit.companion.ui

import android.content.Context
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.net.HttpURLConnection
import java.net.URL

/**
 * The ESP8266 in the room, reached directly from this phone.
 *
 * ## Why this does not go through the daemon
 *
 * Every other thing the phone asks for goes over the link to the laptop, and this one deliberately does
 * not. Wake-on-LAN's only purpose is to start a machine that is not running — and the daemon is on that
 * machine. Routing WAKE through it would mean the button worked exactly when it was not needed and
 * failed exactly when it was. The `commands` plugin could carry an `orbitctl esp wake` today with no
 * protocol change, and it would refuse with "Laptop not connected" in the only situation anyone would
 * press this.
 *
 * So the phone asks the ESP itself. The ESP is what actually sends the magic packet — see
 * `daemon/src/integration/esp.rs`, `Command::WakeLaptop` → `GET /wakeSystem`, and
 * `firmware/nodemcu/NODEMCU_v1.5.ino:572` where that route is registered.
 *
 * ## Why this is not a hole in the daemon's auth boundary
 *
 * `esp.rs` states the rule: the ESP has no authentication of any kind, the daemon is the auth boundary,
 * and the automation API binds to loopback. That rule is about not *exposing* the ESP to anything
 * unauthenticated — it is not a claim that the daemon holds a lock on the device, which it could not,
 * since anything on the LAN can already curl it.
 *
 * The property that would be genuinely dangerous to bypass is the other one: **relays must not latch on
 * the same millisecond** (inrush/brownout on a shared supply), which the daemon enforces by spacing
 * every relay command by the firmware's own stagger. A second client that fired relay commands the
 * daemon's queue could not see would defeat that. So this file sends **only** the two commands the
 * firmware classifies as `Actuation::None` — the wake packet, and the read-only state — and never a
 * relay, a fan or a dimmer. Those stay with the daemon, where the stagger is.
 */
object EspLink {

    /**
     * The firmware's static IP, from `esp.rs`'s `DEFAULT_HOST`.
     *
     * Overridable in the same prefs file the rest of the UI uses, because `esp.rs` allows an override
     * for a second unit and a phone hard-wired to one address would be the odd one out.
     */
    private const val DEFAULT_HOST = "192.168.1.20"
    private const val PREFS = "orbit-ui"
    private const val KEY_HOST = "esp_host"

    /**
     * 2 s. Long enough for an ESP8266 on the same Wi-Fi — measured round trips to it are tens of
     * milliseconds — and short enough that "you are not on the home network" is answered while the
     * user still has their thumb near the button. The failure this timeout describes is a *routed
     * elsewhere* network, which never answers at all rather than answering slowly.
     */
    private const val TIMEOUT_MS = 2_000

    fun host(ctx: Context): String =
        ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString(KEY_HOST, null)
            ?: DEFAULT_HOST

    sealed class Result {
        /** The ESP answered 200. The packet is out; whether the laptop wakes is now the laptop's business. */
        data class Sent(val body: String) : Result()
        /** The ESP was reached and refused. Its own status code, not a guess. */
        data class Refused(val http: Int) : Result()
        /**
         * Nothing answered.
         *
         * [reason] is the sentence, kept because it is the wording `orbitctl limitations` uses for the
         * same fault. [host] and [phoneIp] are the same fault as *two addresses*, which is what the
         * compact form on the status card shows: `192.168.0.42 → 192.168.1.20` puts the whole
         * diagnosis on one line, because the different third octet **is** the explanation. [phoneIp] is
         * null when this phone has no usable IPv4 at all, which is a different problem and reads as one.
         */
        data class Unreachable(
            val reason: String,
            val host: String,
            val phoneIp: String?,
        ) : Result()
    }

    /**
     * This phone's own IPv4, preferring Wi-Fi.
     *
     * Only used to make an unreachable ESP legible. Wi-Fi first because the ESP is on Wi-Fi: showing the
     * USB tether's `192.168.15.77` next to the ESP's `192.168.1.20` would be two addresses that were
     * never meant to reach each other, which explains nothing. Falls back to any non-loopback IPv4 so
     * that a phone with Wi-Fi off still shows something true.
     *
     * The same `NetworkInterface` enumeration `LinkFacts.transportTo` uses, and for the same reason:
     * `ConnectivityManager`'s active network answers "how does this phone reach the internet", which is a
     * different question.
     */
    fun phoneIpv4(): String? {
        val ifaces = runCatching { java.net.NetworkInterface.getNetworkInterfaces().toList() }
            .getOrNull() ?: return null
        var fallback: String? = null
        for (iface in ifaces) {
            if (!runCatching { iface.isUp }.getOrDefault(false)) continue
            if (runCatching { iface.isLoopback }.getOrDefault(true)) continue
            for (addr in iface.inetAddresses) {
                val v4 = addr as? java.net.Inet4Address ?: continue
                val text = v4.hostAddress ?: continue
                if (iface.name.startsWith("wlan") || iface.name.startsWith("wl")) return text
                if (fallback == null) fallback = text
            }
        }
        return fallback
    }

    /**
     * Ask the ESP to send the magic packet to the laptop's MAC.
     *
     * The refusal path is the one verified so far, and it verified properly: on 2026-08-21 the phone was
     * on `192.168.0.42` and the connect to `192.168.1.20:80` timed out after the full 2 s, which is the
     * *routed-elsewhere* shape rather than a refusal — and the laptop agreed, `orbitctl limitations`
     * naming the same device unreachable from the same network. The success path is therefore reasoned
     * from the firmware's route table and not observed: it needs the home network.
     */
    suspend fun wake(ctx: Context): Result = get(ctx, "/wakeSystem")

    /**
     * Relay/fan state, if this firmware reports any.
     *
     * `esp.rs`: *"Read-only. Safe to poll, and the only ESP call that is."* Used by the Lights tile to
     * say something true about the room instead of offering a switch the phone must not throw.
     */
    suspend fun state(ctx: Context): Result = get(ctx, "/api/state")

    private suspend fun get(ctx: Context, path: String): Result = withContext(Dispatchers.IO) {
        val host = host(ctx)
        val url = "http://$host$path"
        var conn: HttpURLConnection? = null
        try {
            conn = (URL(url).openConnection() as HttpURLConnection).apply {
                connectTimeout = TIMEOUT_MS
                readTimeout = TIMEOUT_MS
                requestMethod = "GET"
                // The device's only defence is a Host header check (`guard()` in the firmware, a
                // DNS-rebinding measure). HttpURLConnection sets it from the URL, so this is already
                // right — noted so nobody "fixes" it by overriding the header later.
                useCaches = false
            }
            val code = conn.responseCode
            if (code != 200) {
                Log.i(TAG, "$path answered HTTP $code")
                return@withContext Result.Refused(code)
            }
            val body = conn.inputStream.bufferedReader().use { it.readText() }.trim()
            Log.i(TAG, "$path ok: ${body.take(120)}")
            Result.Sent(body)
        } catch (e: Exception) {
            Log.i(TAG, "cannot reach the ESP at $host: ${e.message}")
            // The daemon's own wording, because it is right and because a user who has seen
            // `orbitctl limitations` should not have to work out that this is the same fault.
            Result.Unreachable(
                reason = "Cannot reach the ESP at $host. It has a static IP, so this usually means this " +
                    "phone is on a different network — the office network cannot route to the home LAN.",
                host = host,
                phoneIp = phoneIpv4(),
            )
        } finally {
            runCatching { conn?.disconnect() }
        }
    }

    private const val TAG = "OrbitEsp"
}
