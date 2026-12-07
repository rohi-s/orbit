package dev.orbit.companion

import android.app.Activity
import android.os.Bundle
import android.util.Log
import android.widget.Toast
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Runs one Orbit action and disappears.
 *
 * Every shortcut in [OrbitShortcuts] points here with an action id. Samsung's Modes and Routines
 * launches it exactly as the launcher would, so this is the single entry point for "something asked
 * Orbit to do a thing" — routines, the long-press menu, and anything else that can run a shortcut.
 *
 * ## Why it is an Activity at all
 *
 * A broadcast would be tidier and does not work: Android 8 onwards will not let a background app start
 * arbitrary work from a broadcast, and Routines launches *activities*. An activity with no window that
 * finishes immediately is the shape that both the platform and Routines accept.
 *
 * `android:theme="@android:style/Theme.NoDisplay"` and `finish()` before the first frame mean nothing
 * is ever drawn — the screen does not flash, and whatever you were looking at stays put.
 *
 * ## The room actions do not need the laptop, and that is the point
 *
 * [OrbitDirect] drives both ESPs over Wi-Fi from the phone, with its own 1.5 s stagger floor (see
 * `#37` — "lights controls must work with the laptop off"). So a routine that turns the lights on at
 * sunset works while the laptop is shut. Only `laptop.lock` and `clip.send` go through the daemon, and
 * those are marked `needsLaptop` in the catalogue so the laptop can say so when you choose them.
 *
 * ## Feedback, deliberately minimal
 *
 * A Toast, and only on failure. A routine that fires while the phone is in a pocket should not pop a
 * confirmation for something the user cannot see; but a *silent* failure would leave "my routine does
 * nothing" with no thread to pull, and that is the more expensive outcome.
 */
class ShortcutRunActivity : Activity() {

    companion object {
        private const val TAG = "OrbitShortcut"
        const val ACTION_RUN = "dev.orbit.companion.RUN_SHORTCUT"
        const val EXTRA_ACTION = "dev.orbit.companion.SHORTCUT_ACTION"
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val id = intent?.getStringExtra(EXTRA_ACTION)
        if (id == null) {
            Log.w(TAG, "launched with no action id")
            finish()
            return
        }

        // Reported before the work, not after: the process may be killed the moment this activity
        // finishes, and a log line that only exists on success is no use when nothing happened.
        Log.i(TAG, "running shortcut action $id")

        // The application context, because `this` is finishing immediately and the work outlives it.
        val app = applicationContext
        CoroutineScope(Dispatchers.IO).launch {
            val ok = try {
                run(app, id)
            } catch (e: Exception) {
                Log.w(TAG, "shortcut $id failed: ${e.message}")
                false
            }
            if (!ok) {
                withContext(Dispatchers.Main) {
                    Toast.makeText(app, "Orbit could not ${OrbitShortcuts.byId(id)?.label ?: id}",
                        Toast.LENGTH_SHORT).show()
                }
            }
        }

        // Before the first frame. See the class note.
        finish()
    }

    private suspend fun run(app: android.content.Context, id: String): Boolean = when (id) {
        // ── The room. Straight to the ESPs, so these work with the laptop asleep. ──────────────
        //
        // Relay numbers are 1-based on the wire, matching `/api/setRelay?relay=1..3`, and named here
        // rather than numbered at the call site so a reader does not have to remember which is which.
        "main.on" -> OrbitDirect.setRelay(RELAY_MAIN, true).ok
        "main.off" -> OrbitDirect.setRelay(RELAY_MAIN, false).ok
        "night.on" -> OrbitDirect.setRelay(RELAY_NIGHT, true).ok
        "night.off" -> OrbitDirect.setRelay(RELAY_NIGHT, false).ok
        "fan.on" -> OrbitDirect.setRelay(RELAY_FAN, true).ok
        "fan.off" -> OrbitDirect.setRelay(RELAY_FAN, false).ok

        // Toggles. `/toggleRelay` on the controller, so the flip is against the relay's *measured*
        // state — which is what makes it agree with the wall switch rather than with this phone's
        // idea of the room.
        "main.toggle" -> OrbitDirect.toggleRelay(RELAY_MAIN).ok
        "night.toggle" -> OrbitDirect.toggleRelay(RELAY_NIGHT).ok
        "fan.toggle" -> OrbitDirect.toggleRelay(RELAY_FAN).ok

        // Speed *and* power, because "fan speed 2" from a routine plainly means "run the fan at 2",
        // not "set a speed on a fan that is off". Speed first so it does not spin up at the old one —
        // the same ordering the Matter bridge uses, for the same reason.
        "fan.1", "fan.2", "fan.3", "fan.4" -> {
            val speed = id.substringAfter('.').toInt()
            OrbitDirect.setFan(speed).ok && OrbitDirect.setRelay(RELAY_FAN, true).ok
        }

        // The ESP8266's own Wake-on-LAN. Not routed through the daemon for the obvious reason: the
        // laptop it wakes is by definition not answering.
        "laptop.wake" -> OrbitDirect.wakeLaptop().ok

        // ── The laptop. These need the link, and say so if it is not there. ───────────────────
        // `id`, not a name: `commands.rs` keys its built-ins by id and ships one called "lock".
        // Sending `command` instead — which is what this said first — is silently ignored, because the
        // daemon matches on names it recognises and drops the rest.
        "laptop.lock" -> OrbitBus.offer(OrbitCommands.PLUGIN, buildJsonObject {
            put("op", "run")
            put("id", "lock")
        })

        "clip.send" -> {
            // Routed through the existing send path rather than reading the clipboard here: Android 16
            // only lets the focused app read it, and this activity finishes before it has focus. See
            // ClipSendActivity, which exists entirely because of that rule.
            val i = android.content.Intent(app, ClipSendActivity::class.java).apply {
                action = ClipSendActivity.ACTION_SEND_CLIP
                addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            app.startActivity(i)
            true
        }

        else -> {
            Log.w(TAG, "unknown shortcut action $id")
            false
        }
    }
}

private const val RELAY_MAIN = 1
private const val RELAY_NIGHT = 2
private const val RELAY_FAN = 3
