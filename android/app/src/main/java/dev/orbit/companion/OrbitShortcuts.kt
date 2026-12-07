package dev.orbit.companion

import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.core.content.pm.ShortcutInfoCompat
import androidx.core.content.pm.ShortcutManagerCompat
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.add
import kotlinx.serialization.json.addJsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray

/**
 * Orbit's actions, published as Android app shortcuts.
 *
 * ## Why shortcuts, of all things
 *
 * Samsung's **Modes and Routines** has an action called *"Open an app or do an app action"*, and the
 * "app action" half is simply the app's published shortcuts — the same entries you get by long-pressing
 * an icon in the launcher. Adobe Scan's "New Scan" and "Scan from Photos" appear there by exactly this
 * route, and they are an ordinary third-party app.
 *
 * That matters because the obvious-looking path is a dead end. Samsung *does* have a Routines plugin
 * SDK (`routine-plugin-sdk`, provider action `com.samsung.android.sdk.routines.v3.ROUTINE_PROVIDER`),
 * and its permission `com.samsung.android.permission.sdk.routines.v3.ACCESS_ROUTINES` is
 * `signature|privileged` — unavailable to us, and the SDK is not in Samsung's public catalogue. An hour
 * went into that before looking at the screen, where Adobe Scan was quietly demonstrating the public
 * answer. Checked, not assumed: `dumpsys shortcut` shows its entries are `shortLabel=new_scan` and
 * friends, plain `ShortcutInfo`s.
 *
 * The upshot is that nothing here is Samsung-specific. These shortcuts work in Routines, in the
 * launcher's long-press menu, and in any other automation tool that can run a shortcut.
 *
 * ## Dynamic, not static — and that is the whole point
 *
 * Static shortcuts live in `res/xml/shortcuts.xml` and can only change by reinstalling the app. The
 * user's requirement was the opposite: *"make it toggable in the barycentre, if possible to do this
 * without reinstalling the applicaiotn"*. So these are **dynamic**: the laptop sends the chosen list,
 * this publishes it, and Routines sees the change at once. The APK is installed once for the machinery
 * and never again for the list.
 *
 * ## The 15 that matter
 *
 * `maxShortcutsPerActivity` is **15** on this device (`dumpsys shortcut`), and it is a real ceiling
 * rather than a guideline — `setDynamicShortcuts` throws past it. [CATALOGUE] therefore holds more
 * actions than can be published at once, and the laptop chooses which. Publishing is clamped rather
 * than allowed to throw, because a list one item too long should cost the last item, not every item.
 */
object OrbitShortcuts {
    private const val TAG = "OrbitShortcuts"

    /** The plugin id both ends agree on. Matches `daemon/src/plugin/shortcuts.rs`. */
    const val PLUGIN = "shortcuts"

    /** Android's own per-activity limit; read from `dumpsys shortcut` on this device, not guessed. */
    const val MAX_PUBLISHED = 15

    /**
     * One thing Orbit can be told to do.
     *
     * @param id stable, and the contract with the laptop — the chosen list is a list of these. Never
     *   renamed once shipped: a rename silently drops the action out of every routine already built on
     *   it, and Routines gives no hint why.
     * No icon: this app ships no `res/drawable`, and a shortcut without one gets the app's own
     * icon — which is the right answer anyway, since every entry in the Routines picker being an Orbit
     * icon is exactly what identifies them as Orbit's.
     *
     * @param label what appears in the Routines picker and the launcher's long-press menu. Short,
     *   because both truncate.
     * @param needsLaptop true when the action goes through the daemon rather than straight to an ESP.
     *   Shown to the user when choosing, since a routine that fires while the laptop is asleep will do
     *   nothing — the room actions have no such caveat, which is the interesting half.
     */
    data class Action(
        val id: String,
        val label: String,
        val needsLaptop: Boolean = false,
    )

    /**
     * Everything that can be exposed. Longer than [MAX_PUBLISHED] on purpose; the laptop picks.
     *
     * The room half goes through [OrbitDirect], which drives both ESPs over Wi-Fi with its own stagger
     * floor — so those shortcuts work **with the laptop asleep**, which is the case a routine is most
     * likely to fire in. That property is the reason this feature is worth having at all, and it is why
     * the room actions are listed first.
     */
    val CATALOGUE: List<Action> = listOf(
        Action("main.on", "Main light on"),
        Action("main.off", "Main light off"),
        Action("night.on", "Night light on"),
        Action("night.off", "Night light off"),
        Action("fan.on", "Fan on"),
        Action("fan.off", "Fan off"),
        Action("fan.1", "Fan speed 1"),
        Action("fan.2", "Fan speed 2"),
        Action("fan.3", "Fan speed 3"),
        Action("fan.4", "Fan speed 4"),
        // Toggles, asked for 2026-09-12: "not only on and off, but also toggle".
        //
        // These are what a routine attached to a button or an NFC tag actually wants — the intent is
        // "flip it", not "set it", and there is no drawn state for them to contradict. They use the
        // controller's own `/toggleRelay`, so the flip happens against the relay's measured state
        // rather than against anything this phone believes.
        Action("main.toggle", "Toggle main light"),
        Action("night.toggle", "Toggle night light"),
        Action("fan.toggle", "Toggle fan"),
        // Wake is deliberately *not* marked as needing the laptop: it is the ESP8266's
        // `/wakeSystem`, which exists precisely for when the laptop is off.
        Action("laptop.wake", "Wake laptop"),
        Action("laptop.lock", "Lock laptop", needsLaptop = true),
        Action("clip.send", "Send clipboard", needsLaptop = true),
    )

    /**
     * What a fresh install offers before the laptop has said otherwise.
     *
     * The six that need no laptop and no explanation — the ones a routine is most likely to want, and
     * all of which work with the laptop asleep. Deliberately not the full catalogue: an unconfigured
     * picker with thirteen entries is worse than one with six, and the laptop can widen it in a click.
     */
    val DEFAULTS: List<String> =
        listOf("main.on", "main.off", "night.on", "night.off", "fan.on", "fan.off")

    fun byId(id: String): Action? = CATALOGUE.firstOrNull { it.id == id }

    /**
     * Publish exactly these ids, in this order.
     *
     * Unknown ids are skipped rather than refused: the laptop may be a version ahead, and dropping one
     * unrecognised entry is better than publishing nothing and leaving the user with an empty picker
     * and no explanation.
     */
    fun publish(ctx: Context, ids: List<String>): Int {
        val wanted = ids.mapNotNull { byId(it) }.take(MAX_PUBLISHED)
        if (wanted.size < ids.size) {
            Log.w(TAG, "asked for ${ids.size} shortcuts, publishing ${wanted.size} " +
                "(unknown ids dropped, and the limit is $MAX_PUBLISHED)")
        }

        val shortcuts = wanted.map { a ->
            ShortcutInfoCompat.Builder(ctx, a.id)
                .setShortLabel(a.label)
                .setLongLabel(a.label)
                .setIntent(
                    Intent(ctx, ShortcutRunActivity::class.java).apply {
                        // An explicit action string as well as the extra: a shortcut intent must be
                        // fully self-describing, because the system stores and replays it long after
                        // this process is gone.
                        action = ShortcutRunActivity.ACTION_RUN
                        putExtra(ShortcutRunActivity.EXTRA_ACTION, a.id)
                    })
                .build()
        }

        return try {
            ShortcutManagerCompat.setDynamicShortcuts(ctx, shortcuts)
            Log.i(TAG, "published ${shortcuts.size} shortcuts: ${wanted.joinToString { it.id }}")
            shortcuts.size
        } catch (e: Exception) {
            // Rate limiting is real here: `maxUpdatesPerInterval` is 10 per 24h for a background app,
            // and exceeding it throws. Logged rather than crashed — a failed republish leaves the
            // previous list in place, which is a working state.
            Log.w(TAG, "could not publish shortcuts: ${e.message}")
            0
        }
    }

    /** What is published right now, in order. Reported to the laptop so Barycentre shows the truth. */
    fun published(ctx: Context): List<String> =
        try {
            ShortcutManagerCompat.getDynamicShortcuts(ctx).map { it.id }
        } catch (e: Exception) {
            emptyList()
        }

    /**
     * A message from the laptop.
     *
     * `set` publishes the given ids; `get` answers with the catalogue and what is published now, which
     * is what lets Barycentre draw the picker without hardcoding a copy of the list. The catalogue
     * lives here rather than on the laptop for one reason: this side is the only one that knows which
     * actions this build of the app can actually perform.
     */
    fun onPacket(ctx: Context, body: kotlinx.serialization.json.JsonObject) {
        when ((body["op"] as? kotlinx.serialization.json.JsonPrimitive)?.content) {
            "set" -> {
                val ids = (body["ids"] as? kotlinx.serialization.json.JsonArray)
                    ?.mapNotNull { (it as? kotlinx.serialization.json.JsonPrimitive)?.content }
                    ?: emptyList()
                val n = publish(ctx, ids)
                report(ctx, published = n)
            }
            "get" -> report(ctx)
            else -> Log.d(TAG, "ignoring an unrecognised shortcuts op")
        }
    }

    /** Tell the laptop the catalogue and the live list. */
    fun report(ctx: Context, published: Int? = null) {
        val body = kotlinx.serialization.json.buildJsonObject {
            put("op", "state")
            put("max", MAX_PUBLISHED)
            putJsonArray("catalogue") {
                CATALOGUE.forEach { a ->
                    addJsonObject {
                        put("id", a.id)
                        put("label", a.label)
                        put("needs_laptop", a.needsLaptop)
                    }
                }
            }
            putJsonArray("published") { published(ctx).forEach { add(it) } }
            if (published != null) put("just_published", published)
        }
        if (!OrbitBus.offer(PLUGIN, body)) {
            Log.w(TAG, "could not queue the shortcuts state; the laptop will ask again")
        }
    }
}
