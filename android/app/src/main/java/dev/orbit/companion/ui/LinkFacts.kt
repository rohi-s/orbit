package dev.orbit.companion.ui

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager
import android.os.SystemClock
import android.util.Log
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import dev.orbit.companion.OrbitBus
import dev.orbit.companion.OrbitClient
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface

/**
 * What Home's status card says, all of it measured on this phone right now.
 *
 * Nothing in here is cached across a process death and nothing has a plausible default: every field
 * that cannot be measured is `null`, and the card prints an em dash for those rather than a number that
 * would read as real. That is §4.2's rule ("a deliberate null beats a plausible guess") applied to the
 * UI, and it is the reason [rttMs] is nullable — see [measureRttMs] for the case where it stays null.
 */
data class LinkFacts(
    /** The laptop's own name, from the pairing it remembers. Null until something is paired. */
    val laptopName: String?,
    /** Where the laptop was last reached. Shown nowhere, used to measure [rttMs] and [transport]. */
    val laptopAddr: InetAddress?,
    /** Live, from [OrbitBus.linkUp] — the same flag [dev.orbit.companion.OrbitCost] buckets on. */
    val up: Boolean,
    val transport: Transport,
    /** Round trip to the laptop in milliseconds, or null when it could not be measured. */
    val rttMs: Long?,
    val batteryPct: Int?,
    val charging: Boolean?,
) {
    val paired: Boolean get() = laptopName != null
}

/**
 * How the phone is reaching the laptop, decided the same way the daemon decides it.
 *
 * Deliberately *not* read from `ConnectivityManager`'s active network: that answers "how does this phone
 * reach the internet", which is a different question and gives the wrong answer in the case that matters
 * most — a phone on mobile data, tethering over USB, whose active network is CELLULAR while the link to
 * the laptop is running over `usb0`. So the interface is found by asking which of this phone's own
 * subnets contains the laptop's address, and classified by name exactly as `daemon/src/transport/probe.rs`
 * classifies the laptop's side.
 */
enum class Transport(val label: String) {
    WIFI("Wi-Fi"),
    USB_TETHERING("tethering"),
    BLUETOOTH("Bluetooth"),
    /** A path exists but its interface name is not one we recognise. Shows the raw name instead. */
    OTHER("other"),
    /** No interface of this phone's is on the laptop's subnet. */
    NONE("no route"),
}

/**
 * Collect the facts, and keep collecting while this screen is composed.
 *
 * The poll interval is 5 s, which is a compromise with a measured cost on both sides: the round-trip
 * probe is one ICMP echo (see [measureRttMs]) and the battery read is two cheap system calls, but the
 * whole point of §4 is that Orbit's idle cost is honest, so a screen that polled every second for a
 * number nobody watches that closely would be spending the user's battery on decoration. Link state
 * itself is not polled at all — it is a `StateFlow`, so it updates the instant the socket dies.
 */
@Composable
fun rememberLinkFacts(): LinkFacts {
    val ctx = LocalContext.current
    val up by OrbitBus.linkUp.collectAsState()

    // The pairing is read once: it only changes when someone taps Trust, and that is on another screen.
    val paired = remember { OrbitClient(ctx.applicationContext).lastKnownPeer() }

    var measured by remember {
        mutableStateOf(
            LinkFacts(
                laptopName = paired?.first?.deviceName,
                laptopAddr = paired?.second,
                up = up,
                transport = Transport.NONE,
                rttMs = null,
                batteryPct = null,
                charging = null,
            )
        )
    }

    LaunchedEffect(paired?.second, up) {
        while (true) {
            val addr = paired?.second
            val transport = withContext(Dispatchers.IO) { transportTo(addr) }
            // Not probed with the link down: there is nothing to measure a round trip *to*, and an
            // unreachable-host timeout every five seconds is 1.5 s of radio for a dash we already know
            // to print.
            val rtt = if (up && addr != null) withContext(Dispatchers.IO) { measureRttMs(addr) } else null
            val (pct, charging) = readBattery(ctx)
            measured = LinkFacts(
                laptopName = paired?.first?.deviceName,
                laptopAddr = addr,
                up = up,
                transport = transport,
                rttMs = rtt,
                batteryPct = pct,
                charging = charging,
            )
            delay(5_000)
        }
    }

    // `up` is folded in on read rather than only inside the poll, so the chip flips the moment the
    // socket closes rather than up to five seconds later.
    return measured.copy(up = up)
}

/** Same read as `OrbitService.sendBattery`, so the card and the laptop cannot disagree. */
private fun readBattery(ctx: Context): Pair<Int?, Boolean?> {
    val bm = ctx.getSystemService(Context.BATTERY_SERVICE) as? BatteryManager
    val pct = bm?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)?.takeIf { it in 0..100 }
    // The sticky broadcast, which is where charging state lives — BATTERY_PROPERTY_* has no such field.
    val status = runCatching {
        ctx.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
    }.getOrNull()
    val charging = status?.getIntExtra(BatteryManager.EXTRA_STATUS, -1)?.let {
        it == BatteryManager.BATTERY_STATUS_CHARGING || it == BatteryManager.BATTERY_STATUS_FULL
    }
    return pct to charging
}

/**
 * Which of this phone's interfaces can reach [peer], by subnet containment.
 *
 * Measured on this phone 2026-08-21: `wlan0 192.168.0.42/24`, `usb0 192.168.15.77/24` and
 * `seth_lte0 100.x.y.z/24` were all up at once, with the laptop on `192.168.0.62` and
 * `192.168.15.36`. Only the subnet test distinguishes them — the active network was Wi-Fi in every
 * case, including while the laptop was reachable over the tether.
 */
private fun transportTo(peer: InetAddress?): Transport {
    if (peer !is Inet4Address) return Transport.NONE
    val target = peer.address.toInt32()
    val ifaces = runCatching { NetworkInterface.getNetworkInterfaces().toList() }.getOrNull()
        ?: return Transport.NONE
    for (iface in ifaces) {
        if (!runCatching { iface.isUp }.getOrDefault(false)) continue
        for (ia in iface.interfaceAddresses) {
            val local = ia.address as? Inet4Address ?: continue
            val prefix = ia.networkPrefixLength.toInt()
            if (prefix !in 1..32) continue
            val mask = (-1 shl (32 - prefix))
            if (local.address.toInt32() and mask == target and mask) return classify(iface.name)
        }
    }
    return Transport.NONE
}

/** Byte-for-byte the same rules as `probe.rs::classify`, so both ends name a path the same way. */
private fun classify(iface: String): Transport = when {
    iface.startsWith("wlan") || iface.startsWith("wl") -> Transport.WIFI
    iface.startsWith("usb") || iface.startsWith("rndis") || iface.startsWith("ncm") ->
        Transport.USB_TETHERING
    iface.startsWith("bt-pan") || iface.startsWith("bnep") -> Transport.BLUETOOTH
    else -> Transport.OTHER
}

private fun ByteArray.toInt32(): Int =
    (this[0].toInt() and 0xff shl 24) or (this[1].toInt() and 0xff shl 16) or
        (this[2].toInt() and 0xff shl 8) or (this[3].toInt() and 0xff)

/**
 * Round trip to the laptop, or null.
 *
 * ICMP, via `isReachable`, and not a TCP connect to the daemon's port. A connect probe would be a
 * perfectly good measurement and would also produce a daemon log line every five seconds —
 * `discovery.rs` logs *"connection from … did not become a session"* at info level precisely so that
 * "my phone will not connect" has an answer, and burying that answer under our own polling would be a
 * bad trade for a number on a card.
 *
 * Null is a real outcome, not a failure to try: `isReachable` needs an unprivileged ICMP socket, and
 * where the platform or the network refuses one it returns false with no way to distinguish "the host
 * is down" from "we were not allowed to ask". The card prints an em dash in both cases, because
 * claiming 0 ms or reusing the last figure would both be lies.
 *
 * Measured on this phone (SM-A035F, API 33) on 2026-08-21: the ICMP socket is permitted, and the figures
 * over Wi-Fi to 192.168.0.62 were 5, 7, 96 and 130 ms across four consecutive polls with the screen on.
 * The spread is real and is the Wi-Fi radio's power save, not the measurement — which is a reason to
 * show the number rather than smooth it: a laptop that answers in 130 ms is genuinely a laggier
 * trackpad than one that answers in 5.
 */
private fun measureRttMs(peer: InetAddress): Long? {
    val started = SystemClock.elapsedRealtimeNanos()
    val ok = runCatching { peer.isReachable(1_500) }.getOrElse {
        Log.d("OrbitUi", "rtt probe threw: ${it.message}")
        false
    }
    if (!ok) return null
    // Rounded up, so a sub-millisecond round trip over USB reads as 1ms rather than 0ms — a zero here
    // would look like a broken measurement, which is the one thing it is not.
    val ns = SystemClock.elapsedRealtimeNanos() - started
    return ((ns + 999_999) / 1_000_000).coerceAtLeast(1)
}
