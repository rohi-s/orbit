package dev.orbit.companion.ui

import android.util.Log
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import dev.orbit.companion.OrbitBus
import dev.orbit.companion.bool
import dev.orbit.companion.str
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * The **laptop's** Do Not Disturb, as the laptop reports it.
 *
 * Asked for on 2026-09-28 — *"control from my phone that if i wanna hide notifications showing on my
 * laptop"*. It is GNOME's own switch (`show-banners`, inverted), read and written by
 * `daemon/src/plugin/dnd.rs`, so the laptop's quick-settings tile and this row can never disagree.
 *
 * Held as a `StateFlow` for the reason [LaptopBattery] gives: the daemon pushes on change, and
 * `OrbitBus.inbound` has no replay, so a screen that subscribed there would show nothing until the next
 * change. [request] covers a fresh link.
 *
 * `null` is "not known" — no link yet, or GNOME did not answer — and is drawn as such, never as "showing".
 */
object LaptopDnd {

    /** Matches `PluginInfo.id` in `daemon/src/plugin/dnd.rs`. */
    const val PLUGIN = "dnd"

    private val _quiet = MutableStateFlow<Boolean?>(null)
    val quiet: StateFlow<Boolean?> = _quiet.asStateFlow()

    fun request(): Boolean = OrbitBus.offer(PLUGIN, buildJsonObject { put("op", "get") })

    /**
     * Ask for a state. Absolute, never "toggle": the same rule as the relays, because a toggle that is
     * retried or double-tapped lands on the opposite of what was asked for.
     */
    fun set(quiet: Boolean): Boolean = OrbitBus.offer(PLUGIN, buildJsonObject {
        put("op", "set")
        put("quiet", quiet)
    })

    /** Inbound `op:"state"`. Called from `OrbitService.dispatch` on the reader thread. */
    fun onPacket(body: JsonObject) {
        if (body.str("op") != "state") {
            Log.d(TAG, "ignoring op '${body.str("op")}'")
            return
        }
        _quiet.value = if (body["quiet"] is JsonNull) null else body.bool("quiet")
        Log.i(TAG, "laptop Do Not Disturb: ${_quiet.value}")
    }

    /** Forget the state when the link drops, so a stale "hidden" is not drawn as a fact. */
    fun forget() {
        _quiet.value = null
    }

    private const val TAG = "OrbitLaptopDnd"
}

/** The laptop's DND, asking for it whenever there is a fresh link to ask over. */
@Composable
fun rememberLaptopDnd(): Boolean? {
    val quiet by LaptopDnd.quiet.collectAsState()
    val up by OrbitBus.linkUp.collectAsState()
    LaunchedEffect(up) {
        if (up) LaptopDnd.request() else LaptopDnd.forget()
    }
    return if (up) quiet else null
}
