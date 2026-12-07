package dev.orbit.companion

import android.content.Context
import android.util.Log
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put

/**
 * Triggers laptop commands from the phone.
 *
 * ## The phone holds names and ids, never command lines
 *
 * The laptop sends `{id, name, description, confirm}` and nothing else. Even if this app were fully
 * compromised, the worst it could ask for is one of the commands the user themselves wrote down — the
 * argv never leaves the laptop. See the module note in `commands.rs`.
 *
 * ## Why a notification and not a screen
 *
 * The commands need a trigger that is reachable in one gesture from anywhere, which is what a
 * notification with action buttons is. A screen would mean unlocking, finding the app, and waiting for
 * it to start — for an action whose entire value is being quicker than walking to the laptop.
 *
 * ## One button, not three, and it is no longer this file's notification
 *
 * This used to post its own ongoing "Laptop commands" notification with the first three commands on it.
 * Backlog #29 collapsed Orbit's own chrome into a single notification, and on it these get **one** slot
 * of three — see [OrbitShade] for what the other two are and why a fourth is not available. So the
 * *order* of `commands.json` matters more than it did, not less: only its first entry gets a button.
 *
 * Everything past the first is reachable through [names], which is what the quick-action grid
 * (backlog #18) is for. That is the right home for it anyway — a list that has been one entry long for
 * a while does not need a permanent row in the shade.
 */
object OrbitCommands {

    const val PLUGIN = "commands"
    private const val TAG = "OrbitCommands"

    private data class Entry(val id: String, val name: String, val confirm: Boolean)

    private var commands: List<Entry> = emptyList()

    suspend fun onPacket(ctx: Context, body: JsonObject) {
        when (val op = body.str("op")) {
            "list" -> {
                val parsed = runCatching {
                    body["commands"]?.jsonArray?.mapNotNull { item ->
                        val o = item.jsonObject
                        val id = o.str("id") ?: return@mapNotNull null
                        Entry(
                            id = id,
                            name = o.str("name") ?: id,
                            confirm = o.bool("confirm") ?: false,
                        )
                    }
                }.getOrNull().orEmpty()
                commands = parsed
                Log.i(TAG, "laptop offers ${parsed.size} command(s)")
                // No notification of its own any more (backlog #29): the first command is a button on
                // Orbit's one persistent notification, so all this has to do is ask for a redraw. An
                // empty list is handled by the same call — with nothing to offer, the button is simply
                // not built.
                OrbitShade.refresh(ctx)
            }

            "result" -> {
                val ok = body.bool("ok") ?: false
                val name = body.str("name") ?: body.str("id") ?: "command"
                if (ok) {
                    Log.i(TAG, "'$name' ran")
                } else {
                    Log.w(TAG, "'$name' failed: ${body.str("error") ?: body.str("stderr") ?: "?"}")
                }
                // Shown briefly, because a command triggered from a notification otherwise gives no
                // feedback at all and there is no way to tell it worked.
                toast(ctx, if (ok) "$name ✓" else "$name failed")
            }

            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    /** Ask the laptop for its command list. */
    suspend fun requestList() {
        OrbitBus.send(PLUGIN, buildJsonObject { put("op", "get") })
    }

    /** Ask the laptop to run one. */
    suspend fun run(ctx: Context, id: String) {
        // Checked, because the launcher notification survives process death and stays tappable with the
        // laptop off. Without this, pressing a button did nothing at all — no toast, no error, and no way
        // to tell that from a command that ran silently.
        if (!OrbitBus.linkUp.value) {
            Log.w(TAG, "cannot run '$id': no link to the laptop")
            toast(ctx, "Laptop not connected")
            return
        }
        Log.i(TAG, "asking the laptop to run '$id'")
        OrbitBus.send(PLUGIN, buildJsonObject { put("op", "run"); put("id", id) })
    }

    /** The names currently on offer, for anything that wants to show them. */
    fun names(): List<Pair<String, String>> = commands.map { it.id to it.name }

    /**
     * The one command that gets a button on Orbit's notification: id to label, or null if the laptop
     * has offered nothing yet.
     *
     * The label carries the trailing ellipsis for a command the laptop marked `confirm`. There is
     * nowhere in a notification action to ask, so the honest thing is to say the button is loaded
     * rather than to silently skip the check — this is the retired launcher's rule, kept.
     */
    fun buttonCommand(): Pair<String, String>? = commands.firstOrNull()?.let {
        it.id to if (it.confirm) "${it.name}…" else it.name
    }

    private fun toast(ctx: Context, text: String) {
        runCatching {
            android.os.Handler(android.os.Looper.getMainLooper()).post {
                android.widget.Toast.makeText(ctx, text, android.widget.Toast.LENGTH_SHORT).show()
            }
        }
    }
}
