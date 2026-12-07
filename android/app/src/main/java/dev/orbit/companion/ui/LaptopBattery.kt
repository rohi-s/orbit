package dev.orbit.companion.ui

import android.util.Log
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import dev.orbit.companion.OrbitBus
import dev.orbit.companion.bool
import dev.orbit.companion.dbl
import dev.orbit.companion.int
import dev.orbit.companion.str
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * The **laptop's** charge, as the laptop reports it.
 *
 * The status card used to show this phone's own battery percentage back at the person holding the phone,
 * which is the one number on the screen they could already see in their own status bar. It did that
 * because nothing else was available: `daemon/src/plugin/battery.rs` read sysfs faithfully and had no way
 * to speak on the link — its own note says so. It has one now, on plugin id `battery-laptop`, so the
 * card can show the fact that is actually worth crossing the network.
 *
 * ## Why a held snapshot and not a flow off the bus
 *
 * The daemon pushes on *change*, polled every 30 s (`battery.rs::start`), and compares the whole
 * rendered snapshot rather than the percentage — so plugging the charger in arrives immediately, and a
 * quiet laptop sends nothing for minutes at a time. `OrbitBus.inbound` has `replay = 0`, so a UI that
 * subscribed to it would show an em dash from the moment it was composed until the next *change* on the
 * laptop, which on mains power is never. Holding the last snapshot in a `StateFlow` here means opening a
 * tab shows the charge that is already known, and [request] covers the cold start.
 *
 * There is deliberately no "as of" stamp on the reading. A laptop on mains at 100% legitimately sends
 * nothing for hours — the daemon compares snapshots, so silence means *unchanged*, not stale — and an age
 * beside the figure would read as doubt about a number that is still exactly right.
 */
object LaptopBattery {

    /** Matches `PluginInfo.id` in `daemon/src/plugin/battery.rs`. */
    const val PLUGIN = "battery-laptop"

    /**
     * One reading, with the field names taken from `battery.rs::snapshot()` rather than guessed.
     *
     * Everything except [available] is nullable because that function makes it so: it reads `energy_*`
     * on some machines and `charge_*` on others, tries both, and emits nulls where the firmware offers
     * neither. `available: false` is the whole body when there is no system battery at all — a desktop —
     * and that is a different fact from "0%".
     */
    data class Snapshot(
        val available: Boolean,
        /** `capacity_pct`. */
        val pct: Int?,
        /** `status`, verbatim from sysfs: `Charging`, `Discharging`, `Full`, `Not charging`, `Unknown`. */
        val status: String?,
        /**
         * `health_pct` — how much of the design capacity survives. Null when the firmware reports only
         * one of `energy_full` and `energy_full_design`, since the ratio needs both.
         */
        val healthPct: Double?,
    ) {
        /**
         * The word under the figure, in sysfs's own vocabulary rather than a two-way charging flag.
         *
         * All four states sysfs distinguishes are kept apart because they are four different situations:
         * `Full` is a laptop at 100% on mains, which a "battery" label would describe as unplugged;
         * `Not charging` is plugged in with the charge deliberately stopped (a charge limit), which is
         * neither charging nor discharging. Not a sentence — it sits in a 3-up metric row.
         */
        val label: String
            get() = when {
                !available -> "no battery"
                status.equals("Charging", ignoreCase = true) -> "charging"
                status.equals("Full", ignoreCase = true) -> "full, on mains"
                status.equals("Not charging", ignoreCase = true) -> "held, on mains"
                status.equals("Discharging", ignoreCase = true) -> "laptop"
                // An unknown or absent status is not translated into a confident one.
                else -> "laptop"
            }
    }

    private val _state = MutableStateFlow<Snapshot?>(null)
    val state: StateFlow<Snapshot?> = _state.asStateFlow()

    /**
     * Ask for the reading now.
     *
     * `offer` rather than `send`: this is a snapshot request, the next one supersedes it, and every
     * caller is a composition-time effect rather than something that can afford to suspend on a full
     * buffer. Returns whether it was queued, which is not whether it was sent — with the link down
     * `OrbitService`'s collector drops it, by design.
     */
    fun request(): Boolean = OrbitBus.offer(PLUGIN, buildJsonObject { put("op", "get") })

    /** Inbound `op:"state"`. Called from `OrbitService.dispatch` on the reader thread. */
    fun onPacket(body: JsonObject) {
        if (body.str("op") != "state") {
            Log.d(TAG, "ignoring op '${body.str("op")}'")
            return
        }
        val b = body["battery"] as? JsonObject ?: run {
            Log.d(TAG, "state without a battery object, ignored")
            return
        }
        val available = b.bool("available") ?: false
        _state.value = Snapshot(
            available = available,
            // Clamped to a plausible range rather than trusted: a percentage outside 0..100 is a broken
            // reading, and an em dash is the honest rendering of one.
            pct = b.int("capacity_pct")?.takeIf { it in 0..100 },
            status = b.str("status")?.takeIf { it.isNotBlank() },
            healthPct = b.dbl("health_pct")?.takeIf { it > 0.0 },
        )
        Log.i(TAG, "laptop battery: ${_state.value?.pct}% ${_state.value?.status}")
    }

    private const val TAG = "OrbitLaptopBattery"
}

/**
 * The laptop's charge, asking for it whenever there is a fresh link to ask over.
 *
 * Keyed on `linkUp`: the daemon only pushes on change, so a session that has just come up would
 * otherwise hold whatever was last known — including a figure from before the laptop slept.
 */
@Composable
fun rememberLaptopBattery(): LaptopBattery.Snapshot? {
    val snapshot by LaptopBattery.state.collectAsState()
    val up by OrbitBus.linkUp.collectAsState()
    LaunchedEffect(up) {
        if (up) LaptopBattery.request()
    }
    return snapshot
}
