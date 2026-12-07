package dev.orbit.lift.data

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import java.time.LocalDate

/**
 * Pushing the log to the hub, so it can be read on something other than this phone.
 *
 * ## One-way, and that is the reliability decision
 *
 * The phone is the source of truth and nothing ever comes back. `POST /sync` replaces the hub's
 * copy wholesale rather than merging, because a partial merge would invent a state neither side
 * had. No merge means no conflict resolution, which means no way to lose a set to one.
 *
 * ## Why it cannot block logging
 *
 * Every call here is explicitly off the main thread and every failure is a returned string, never
 * an exception that escapes. A set is already committed to SQLite before any of this runs — the gym
 * has no Wi-Fi and that has to stay irrelevant. Sync failing is a status line, not an error dialog.
 */
object Sync {

    private const val TAG = "LiftSync"

    /** The hub. Overridable, because an address that is hardcoded in two places will disagree once. */
    fun hubUrl(repo: Repo): String =
        repo.pref("hub_url") ?: "http://192.168.1.10:8773/sync"

    fun setHubUrl(repo: Repo, url: String) = repo.setPref("hub_url", url)

    fun lastSync(repo: Repo): String? = repo.pref("last_sync")

    /** True on Wi-Fi or Ethernet — not on mobile data, where this would be a silent bill. */
    fun onLocalNetwork(ctx: Context): Boolean {
        val cm = ctx.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return false
        val caps = cm.getNetworkCapabilities(cm.activeNetwork) ?: return false
        return caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
               caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) ||
               // A tailnet counts: the hub is reachable over it and it is not metered in the way
               // mobile data is. This is what makes sync work from the gym.
               caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
    }

    /**
     * Build the payload. Reads straight from the database rather than the domain objects, because
     * what the hub wants is the rows, and mapping them through typed models twice would only be a
     * place for the two schemas to drift.
     */
    fun payload(repo: Repo): String {
        val o = JSONObject()

        o.put("exercises", JSONArray().apply {
            repo.exercises().forEach {
                put(JSONObject().put("id", it.id).put("name", it.name).put("muscle", it.muscle))
            }
        })

        val sessions = JSONArray()
        val sets = JSONArray()
        repo.allSessionsForSync().forEach { (id, day, times) ->
            sessions.put(JSONObject().put("id", id).put("day", day)
                .put("started_at", times.first ?: JSONObject.NULL)
                .put("ended_at", times.second ?: JSONObject.NULL))
        }
        repo.allSetsForSync().forEach { s ->
            sets.put(JSONObject()
                .put("id", s.id).put("session_id", s.sessionId).put("exercise_id", s.exerciseId)
                .put("set_no", s.setNo).put("reps", s.reps).put("weight", s.weight)
                .put("note", s.note ?: JSONObject.NULL))
        }
        o.put("sessions", sessions)
        o.put("sets", sets)

        o.put("bodyweight", JSONArray().apply {
            repo.bodyweights().forEach { (d, kg) ->
                put(JSONObject().put("day", d.toString()).put("kg", kg))
            }
        })
        return o.toString()
    }

    /** Push. Returns a short line fit to show the user, whichever way it goes. */
    fun push(ctx: Context, repo: Repo): String {
        val url = hubUrl(repo)
        return try {
            val body = payload(repo).toByteArray()
            val c = (URL(url).openConnection() as HttpURLConnection).apply {
                requestMethod = "POST"
                doOutput = true
                connectTimeout = 8000
                readTimeout = 20000
                setRequestProperty("Content-Type", "application/json")
                setFixedLengthStreamingMode(body.size)
            }
            c.outputStream.use { it.write(body) }
            val code = c.responseCode
            val reply = (if (code in 200..299) c.inputStream else c.errorStream)
                ?.bufferedReader()?.readText().orEmpty()
            c.disconnect()
            if (code in 200..299) {
                val n = runCatching { JSONObject(reply).optInt("sets", -1) }.getOrDefault(-1)
                repo.setPref("last_sync", LocalDate.now().toString())
                Log.i(TAG, "synced $n sets to $url")
                if (n >= 0) "synced $n sets" else "synced"
            } else {
                Log.w(TAG, "hub returned $code")
                "hub said $code"
            }
        } catch (e: Exception) {
            // Named rather than swallowed: "could not reach the hub" and "the hub refused" need
            // different reactions, and a bare "failed" sends you looking in the wrong place.
            Log.w(TAG, "sync failed: ${e.message}")
            "no hub (${e.javaClass.simpleName})"
        }
    }
}
