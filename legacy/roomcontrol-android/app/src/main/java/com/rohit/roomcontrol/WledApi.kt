package com.rohit.roomcontrol

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import java.util.concurrent.TimeUnit

@Serializable
data class WledSeg(
    val fx: Int = 0,
    val sx: Int = 128,
    val ix: Int = 128,
    val pal: Int = 0,
    val col: List<List<Int>> = emptyList()
)

@Serializable
data class WledState(
    val on: Boolean = false,
    val bri: Int = 128,
    /** Live override: 0 = realtime data wins, 1 = ignore until it stops, 2 = until reboot. */
    val lor: Int = 0,
    val seg: List<WledSeg> = emptyList()
) {
    val seg0: WledSeg get() = seg.firstOrNull() ?: WledSeg()
    /** Primary colour as an 0xRRGGBB triple, tolerating RGBW entries. */
    val primary: Triple<Int, Int, Int>
        get() {
            val c = seg0.col.firstOrNull() ?: return Triple(255, 160, 0)
            return Triple(c.getOrElse(0) { 255 }, c.getOrElse(1) { 160 }, c.getOrElse(2) { 0 })
        }
}

@Serializable
data class WledInfoLeds(val count: Int = 0)

@Serializable
data class WledInfo(
    val name: String = "WLED",
    val ver: String = "",
    val arch: String = "",
    val leds: WledInfoLeds = WledInfoLeds(),
    /** True while something (HyperHDR, E1.31, Hyperion…) is streaming realtime pixels. */
    val live: Boolean = false,
    /** Source protocol, e.g. "UDP" / "E1.31". */
    val lm: String = "",
    /** IP of whatever is streaming. */
    val lip: String = ""
)

/** Handy colour presets — WLED itself has no presets saved on this device. */
val WLED_SWATCHES: List<Pair<String, Triple<Int, Int, Int>>> = listOf(
    "Warm" to Triple(255, 160, 0),
    "White" to Triple(255, 255, 255),
    "Red" to Triple(255, 0, 0),
    "Orange" to Triple(255, 80, 0),
    "Yellow" to Triple(255, 255, 0),
    "Gold" to Triple(255, 200, 40),
    "Lime" to Triple(180, 255, 0),
    "Green" to Triple(0, 255, 60),
    "Cyan" to Triple(0, 200, 255),
    "Blue" to Triple(0, 60, 255),
    "Purple" to Triple(170, 0, 255),
    "Pink" to Triple(255, 0, 130)
)

class WledApi(@Volatile var host: String) {

    private val client = OkHttpClient.Builder()
        .connectTimeout(5, TimeUnit.SECONDS)
        .readTimeout(7, TimeUnit.SECONDS)
        .build()

    private val json = Json { ignoreUnknownKeys = true }
    private val JSON_MEDIA = "application/json; charset=utf-8".toMediaType()

    private suspend fun get(path: String): String = withContext(Dispatchers.IO) {
        client.newCall(Request.Builder().url("http://$host$path").build()).execute().use { res ->
            val body = res.body?.string().orEmpty()
            if (!res.isSuccessful) throw ApiError("HTTP ${res.code}")
            body
        }
    }

    /** WLED applies a partial state object and returns the merged result. */
    private suspend fun post(payload: String) = withContext(Dispatchers.IO) {
        val req = Request.Builder()
            .url("http://$host/json/state")
            .post(payload.toRequestBody(JSON_MEDIA))
            .build()
        client.newCall(req).execute().use { res ->
            if (!res.isSuccessful) throw ApiError("HTTP ${res.code}")
        }
    }

    suspend fun state(): WledState = json.decodeFromString(get("/json/state"))
    suspend fun info(): WledInfo = json.decodeFromString(get("/json/info"))

    // Names come from the device so a firmware update never desyncs the lists.
    suspend fun effects(): List<String> = json.decodeFromString(get("/json/eff"))
    suspend fun palettes(): List<String> = json.decodeFromString(get("/json/pal"))

    suspend fun setPower(on: Boolean) = post("""{"on":$on}""")
    suspend fun setBrightness(bri: Int) = post("""{"on":true,"bri":${bri.coerceIn(1, 255)}}""")
    suspend fun setEffect(fx: Int) = post("""{"seg":[{"id":0,"fx":$fx}]}""")
    suspend fun setPalette(pal: Int) = post("""{"seg":[{"id":0,"pal":$pal}]}""")
    suspend fun setSpeed(sx: Int) = post("""{"seg":[{"id":0,"sx":${sx.coerceIn(0, 255)}}]}""")
    suspend fun setIntensity(ix: Int) = post("""{"seg":[{"id":0,"ix":${ix.coerceIn(0, 255)}}]}""")

    suspend fun setColor(r: Int, g: Int, b: Int) =
        post("""{"on":true,"seg":[{"id":0,"col":[[$r,$g,$b]]}]}""")

    /**
     * Live override. While HyperHDR streams pixels, WLED ignores its own state, so
     * every control here would look broken. Mode 1 takes control back until the
     * stream stops; 0 hands it back.
     */
    suspend fun setLiveOverride(mode: Int) = post("""{"lor":${mode.coerceIn(0, 2)}}""")
}
