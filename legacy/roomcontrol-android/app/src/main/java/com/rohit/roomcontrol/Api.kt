package com.rohit.roomcontrol

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import okhttp3.OkHttpClient
import okhttp3.Request
import java.util.concurrent.TimeUnit

// ---------------------------------------------------------------------------
// Wire model. Field names are the short keys the NodeMCU emits.
// ---------------------------------------------------------------------------

@Serializable
data class LogEvent(val t: String, val s: String, val m: String)

@Serializable
data class Status(
    val t: String = "--:--",
    val sync: Int = 0,
    val min: Int = -1,
    val dow: Int = -1,
    val up: Long = 0,
    val heap: Int = 0,
    val rssi: Int = 0,
    val ip: String = "",
    val stag: Int = 15,
    val boots: Int = 0,
    val rst: String = "",
    val q: Int = 0,
    val log: List<LogEvent> = emptyList()
)

@Serializable
data class Alarm(
    val id: Int,
    val en: Int = 0,
    val h: Int = 0,
    val m: Int = 0,
    val d: Int = 0,
    val ot: Int = 0,
    val a: List<Int> = listOf(0)
) {
    /** A slot is "in use" if anything about it has been configured. */
    val inUse: Boolean get() = en != 0 || d != 0 || h != 0 || m != 0 || a.size > 1 || a.firstOrNull() != 0
    val minuteOfDay: Int get() = h * 60 + m
}

/** Actions the firmware understands, indexed by action id — matches runAction(). */
val ACTIONS = listOf(
    "Wake Laptop", "Main Light ON", "Night Light ON", "Fan ON", "Dim Everything",
    "Main Light OFF", "Night Light OFF", "Fan OFF", "Dim Lights", "Undim",
    "Fan Off", "Fan Speed 1", "Fan Speed 2", "Fan Speed 3", "Fan Speed 4",
    "AC Power", "AC Sweep", "AC Turbo", "AC Temp +", "AC Temp -", "AC Timer",
    "AC Cool", "AC Dry", "AC Fan", "AC Fan Speed", "AC Sleep", "AC Eco"
)

/** The same ids, grouped for the picker — 27 flat entries is unusable. */
val ACTION_GROUPS: List<Pair<String, List<Int>>> = listOf(
    "Lights" to listOf(1, 5, 2, 6),
    "Fan" to listOf(3, 7, 10, 11, 12, 13, 14),
    "Scenes" to listOf(4, 8, 9),
    "Air Conditioner" to listOf(15, 21, 22, 23, 18, 19, 24, 16, 17, 20, 25, 26),
    "System" to listOf(0)
)

val AC_BUTTONS = listOf(
    "Power", "Sweep", "Turbo", "Temp +", "Temp -", "Timer",
    "Cool", "Dry", "Fan", "Fan Spd", "Sleep", "Eco"
)

val DAY_LABELS = listOf("S", "M", "T", "W", "T", "F", "S")
val DAY_NAMES = listOf("Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat")

const val MAX_ACTIONS = 4

// ---------------------------------------------------------------------------

class Api(@Volatile var host: String) {

    private val client = OkHttpClient.Builder()
        // The ESP serves one connection at a time over a link that jitters 13-127ms,
        // so these are deliberately generous.
        .connectTimeout(5, TimeUnit.SECONDS)
        .readTimeout(7, TimeUnit.SECONDS)
        .retryOnConnectionFailure(true)
        .build()

    private val json = Json { ignoreUnknownKeys = true }

    private suspend fun raw(path: String): String = withContext(Dispatchers.IO) {
        val req = Request.Builder().url("http://$host$path").build()
        client.newCall(req).execute().use { res ->
            val body = res.body?.string().orEmpty()
            if (!res.isSuccessful) throw ApiError("HTTP ${res.code}")
            body
        }
    }

    suspend fun status(): Status = json.decodeFromString(raw("/api/status"))

    suspend fun alarms(): List<Alarm> = json.decodeFromString(raw("/api/getAlarms"))

    suspend fun command(path: String) { raw(path) }

    suspend fun saveAlarm(a: Alarm) {
        val acts = a.a.joinToString(",")
        raw("/api/saveAlarm?id=${a.id}&en=${a.en}&h=${a.h}&m=${a.m}&d=${a.d}&ot=${a.ot}&a=$acts")
    }

    suspend fun deleteAlarm(id: Int) { raw("/api/clearAlarm?id=$id") }

    suspend fun clearAllAlarms() { raw("/api/clearAlarms") }

    suspend fun setStagger(ds: Int) { raw("/api/setStagger?ds=$ds") }
}

class ApiError(message: String) : Exception(message)
