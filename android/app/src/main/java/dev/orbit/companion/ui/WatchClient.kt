package dev.orbit.companion.ui

import android.util.Log
import dev.orbit.companion.OrbitBus
import dev.orbit.companion.bool
import dev.orbit.companion.int
import dev.orbit.companion.str
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Search-and-play, from this phone — the phone half of `daemon/src/plugin/watch.rs`.
 *
 * Say what you want to hear, the laptop searches with `yt-dlp` and opens the chosen result. No API key
 * and no account: the daemon's module note has the measurement behind that choice, and the reason the
 * hits are organic (yt-dlp reports the search page's own video results, so promoted slots never appear —
 * a property of the tool, not of filtering afterwards).
 *
 * ## Same tab is not pretended
 *
 * The daemon accepts `sameTab` and answers `sameTabHonoured` — which is **always false today**, because
 * reusing the tab Orbit opened last time is a genuinely different mechanism per browser. So this file
 * never asks for it. There is no toggle, and the reply's flag is checked rather than assumed: if a future
 * daemon starts honouring it, [Play.sameTabHonoured] is what the message reads from, so the phone starts
 * telling the truth about it with no change here.
 *
 * ## Why the state lives in an object and not in the screen
 *
 * A search is 25 s of `yt-dlp` at worst (`SEARCH_TIMEOUT` in the plugin). Holding the in-flight query in
 * a composable would mean a tab switch or a rotation threw the result away, and the reply is a broadcast
 * with no request id to re-associate it with. Held here, the results are still there when the Media tab
 * comes back.
 */
object WatchClient {

    /** Matches `PluginInfo.id` in `daemon/src/plugin/watch.rs`. */
    const val PLUGIN = "watch"

    /**
     * How many results to ask for.
     *
     * Five is what the daemon's own note says the UI shows, and it is what one screenful holds at 411dp
     * without the list becoming the whole tab. The count is clamped on the laptop too.
     */
    const val COUNT = 5

    /** One hit, exactly the fields `Hit::as_json` writes. */
    data class Hit(
        val id: String,
        val title: String,
        /** yt-dlp's channel field. Blank for some uploads, so nullable rather than "Unknown". */
        val channel: String?,
        /** Null for a live stream — yt-dlp prints `NA` and the daemon passes the null through. */
        val secs: Int?,
    )

    sealed interface Search {
        data object Idle : Search
        data class Running(val query: String) : Search
        data class Done(val query: String, val hits: List<Hit>) : Search
        /** The laptop's own words. `watch.rs` writes these for a person; they are not re-worded here. */
        data class Failed(val query: String, val why: String) : Search
    }

    /** The outcome of the last [play], for the one line the UI says about it. */
    data class Play(val ok: Boolean, val url: String?, val error: String?, val sameTabHonoured: Boolean)

    private val _search = MutableStateFlow<Search>(Search.Idle)
    val search: StateFlow<Search> = _search.asStateFlow()

    /**
     * One-plays-at-a-time, as the daemon calls `solo`: pause every running MPRIS player before opening
     * the new one. Null until the laptop has said, because the default is *its* to know — `watch.rs`
     * initialises it to true, and a switch drawn from a guess here would show the wrong position on
     * every cold start.
     */
    private val _solo = MutableStateFlow<Boolean?>(null)
    val solo: StateFlow<Boolean?> = _solo.asStateFlow()

    private val _lastPlay = MutableStateFlow<Play?>(null)
    val lastPlay: StateFlow<Play?> = _lastPlay.asStateFlow()

    /**
     * Search. Blank queries are dropped here rather than sent — the daemon would answer
     * "nothing found for “”", which is a true sentence about a request nobody meant to make.
     */
    fun query(q: String): Boolean {
        val trimmed = q.trim()
        if (trimmed.isEmpty()) return false
        _search.value = Search.Running(trimmed)
        return OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "search")
            put("query", trimmed)
            put("count", COUNT)
        })
    }

    /**
     * Put the tab back to how it was before anything was typed.
     *
     * Held here rather than in the screen for the reason the file header gives about the search state
     * generally: the results survive a tab swipe because they live in this object, so clearing them has to
     * happen here too or a swipe would bring them back after the user dismissed them.
     *
     * A search that is still **running** is cleared as well, and nothing is sent to cancel it: the daemon
     * has no cancel op, it bounds itself at 25 s, and its reply is a broadcast rather than an answer to a
     * request id. So the reply may still land — and when it does, `Search.Idle` is overwritten by results
     * for a query the user has dismissed. Accepted rather than papered over, because the alternative is
     * remembering a dismissed query for 25 s in order to ignore one packet, and because the visible
     * outcome is the results the user asked for a moment ago reappearing once, not a wrong state.
     */
    fun clearSearch() {
        _search.value = Search.Idle
    }

    fun play(id: String): Boolean {
        _lastPlay.value = null
        return OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "play")
            put("id", id)
            // Sent explicitly as false rather than omitted, so the wire says what the UI believes: a
            // new tab is what happens, and it is what was asked for. See the file header.
            put("sameTab", false)
        })
    }

    fun setSolo(on: Boolean): Boolean = OrbitBus.offer(PLUGIN, buildJsonObject {
        put("op", "solo")
        put("on", on)
    })

    /** Ask for `solo`'s current position. */
    fun requestState(): Boolean = OrbitBus.offer(PLUGIN, buildJsonObject { put("op", "get") })

    /**
     * Take the last play outcome, once.
     *
     * The screen shows it as a snackbar, and a snackbar must fire once per event rather than once per
     * composition. Pages in a `HorizontalPager` are disposed when they scroll out of view, so a
     * "have I shown this?" flag remembered in the screen would be thrown away and the message would come
     * back every time the Media tab was swiped onto. Clearing it here is what makes the event an event.
     */
    fun takePlay(): Play? {
        val p = _lastPlay.value
        if (p != null) _lastPlay.value = null
        return p
    }

    /**
     * A search that never got an answer.
     *
     * Called by the screen's watchdog. The daemon bounds its own search at 25 s and always replies, so
     * silence past that means the reply was lost with the link rather than that the search is slow — and
     * a spinner that spins for ever is the failure mode this exists to avoid. Only clears the state if it
     * is still the *same* query, so a reply that arrived late does not get overwritten by the timer.
     */
    fun timedOut(query: String, after: String) {
        val current = _search.value
        if (current is Search.Running && current.query == query) {
            _search.value = Search.Failed(query, "no answer from the laptop in $after")
        }
    }

    /** Inbound. Called from `OrbitService.dispatch` on the reader thread. */
    fun onPacket(body: JsonObject) {
        when (val op = body.str("op")) {
            "results" -> {
                val query = body.str("query").orEmpty()
                val error = body.str("error")
                if (error != null) {
                    _search.value = Search.Failed(query, error)
                    Log.i(TAG, "search '$query' failed: $error")
                    return
                }
                val hits = (body["hits"] as? JsonArray).orEmpty().mapNotNull { hit ->
                    val o = hit as? JsonObject ?: return@mapNotNull null
                    val id = o.str("id")?.takeIf { it.isNotBlank() } ?: return@mapNotNull null
                    val title = o.str("title")?.takeIf { it.isNotBlank() } ?: return@mapNotNull null
                    Hit(
                        id = id,
                        title = title,
                        channel = o.str("channel")?.takeIf { it.isNotBlank() },
                        secs = o.int("secs")?.takeIf { it > 0 },
                    )
                }
                // An empty hit list cannot arrive from this daemon — it answers `error` instead — but a
                // list that arrived and parsed to nothing is a shape mismatch, and calling that "no
                // results" would blame the query for a protocol problem.
                _search.value = if (hits.isEmpty()) {
                    Search.Failed(query, "the laptop's results did not parse — check the daemon's log")
                } else {
                    Search.Done(query, hits)
                }
                Log.i(TAG, "search '$query' returned ${hits.size} hits")
            }
            "playing" -> {
                _lastPlay.value = Play(
                    ok = body.bool("ok") ?: false,
                    url = body.str("url"),
                    error = body.str("error"),
                    sameTabHonoured = body.bool("sameTabHonoured") ?: false,
                )
                Log.i(TAG, "play: ${_lastPlay.value}")
            }
            "state" -> _solo.value = body.bool("solo")
            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    private fun JsonArray?.orEmpty(): JsonArray = this ?: JsonArray(emptyList())

    private const val TAG = "OrbitWatch"
}

/** `m:ss`, for a result's duration. Tabular where it is drawn, like every other figure in the app. */
internal fun runtime(secs: Int): String {
    val h = secs / 3600
    val m = (secs % 3600) / 60
    val s = secs % 60
    return if (h > 0) "%d:%02d:%02d".format(h, m, s) else "%d:%02d".format(m, s)
}
