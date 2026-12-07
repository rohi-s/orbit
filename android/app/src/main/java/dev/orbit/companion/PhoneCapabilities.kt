package dev.orbit.companion

import android.content.Context
import android.hardware.Sensor
import android.hardware.SensorManager
import android.media.MediaCodecList
import android.os.Build
import kotlinx.serialization.json.*

/**
 * Phone-side capability manifest (§3.1) — probed at runtime, never assumed.
 *
 * This exists because the laptop must be able to *reason* about the phone rather than
 * guess. RECON established, for example, that this device has no gyroscope and no
 * magnetometer, and that its camera is `LIMITED` level: features depending on those
 * must show as unavailable-with-reason rather than failing mysteriously.
 */
object PhoneCapabilities {

    fun probe(ctx: Context): JsonObject = buildJsonObject {
        put("device", buildJsonObject {
            put("manufacturer", Build.MANUFACTURER)
            put("model", Build.MODEL)
            put("android_release", Build.VERSION.RELEASE)
            put("sdk_int", Build.VERSION.SDK_INT)
            put("soc", if (Build.VERSION.SDK_INT >= 31) Build.SOC_MODEL else "unknown")
        })
        put("sensors", sensors(ctx))
        put("codecs", codecs())
        put("memory", memory(ctx))
        put("grants", grants(ctx))
    }

    /**
     * Which user-granted permissions Orbit actually holds.
     *
     * This is here rather than on the wire as a plugin `op` because §3.1 makes the
     * capability manifest free-form for exactly this reason: the laptop needs to be able
     * to *reason* about the phone, and "notification sync is off because the user has not
     * granted listener access" is not something any of the `notification` or `media` ops
     * in PROTOCOL.md can express. Inventing an op for it would be a protocol change; this
     * is a new field in a manifest that is documented to grow.
     *
     * Re-probed on every connect, because `ourIdentity()` is called per link — so a grant
     * the user gave five minutes ago is reflected without restarting anything.
     */
    private fun grants(ctx: Context): JsonObject = buildJsonObject {
        // One grant, two features: MediaSessionManager.getActiveSessions() is gated on
        // notification-listener access, so this single boolean decides both T6 and T7.
        val listener = OrbitNotificationListener.isGranted(ctx)
        put("notification_listener", listener)
        put("notification_sync", listener)
        put("media_sessions", listener)
        // Receiving files needs MediaStore.Downloads (API 29+) and no permission at all.
        put("file_receive", OrbitFileTransfer.receiveSupported)
        put("post_notifications", if (Build.VERSION.SDK_INT >= 33)
            ctx.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) ==
                android.content.pm.PackageManager.PERMISSION_GRANTED
        else true)
    }

    private fun sensors(ctx: Context): JsonObject {
        val sm = ctx.getSystemService(Context.SENSOR_SERVICE) as SensorManager
        fun has(type: Int) = sm.getDefaultSensor(type) != null
        return buildJsonObject {
            put("accelerometer", has(Sensor.TYPE_ACCELEROMETER))
            // Both absent on this device. The laptop uses these to grey out air-mouse
            // and compass features with a stated reason rather than silently omitting.
            put("gyroscope", has(Sensor.TYPE_GYROSCOPE))
            put("magnetometer", has(Sensor.TYPE_MAGNETIC_FIELD))
            put("proximity", has(Sensor.TYPE_PROXIMITY))
            put("light", has(Sensor.TYPE_LIGHT))
            put("step_counter", has(Sensor.TYPE_STEP_COUNTER))
            put("significant_motion", has(Sensor.TYPE_SIGNIFICANT_MOTION))
            put("rotation_vector", has(Sensor.TYPE_ROTATION_VECTOR))
        }
    }

    /** Hardware encoders/decoders with their real max resolutions. */
    private fun codecs(): JsonObject {
        val enc = mutableMapOf<String, JsonElement>()
        val dec = mutableMapOf<String, JsonElement>()
        try {
            for (info in MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos) {
                if (Build.VERSION.SDK_INT >= 29 && !info.isHardwareAccelerated) continue
                for (mime in info.supportedTypes) {
                    if (!mime.startsWith("video/")) continue
                    val caps = try { info.getCapabilitiesForType(mime) } catch (_: Exception) { continue }
                    val v = caps.videoCapabilities ?: continue
                    val entry = buildJsonObject {
                        put("max_width", v.supportedWidths.upper)
                        put("max_height", v.supportedHeights.upper)
                        put("max_fps", v.supportedFrameRates.upper)
                        put("max_bitrate", caps.videoCapabilities.bitrateRange.upper)
                    }
                    if (info.isEncoder) enc[mime] = entry else dec[mime] = entry
                }
            }
        } catch (_: Exception) { /* a partial matrix is better than none */ }
        return buildJsonObject {
            put("encoders", JsonObject(enc))
            put("decoders", JsonObject(dec))
        }
    }

    private fun memory(ctx: Context): JsonObject {
        val am = ctx.getSystemService(Context.ACTIVITY_SERVICE) as android.app.ActivityManager
        val mi = android.app.ActivityManager.MemoryInfo().also { am.getMemoryInfo(it) }
        return buildJsonObject {
            put("total_bytes", mi.totalMem)
            put("available_bytes", mi.availMem)
            put("low_memory", mi.lowMemory)
            // The laptop uses this to expect being killed rather than treat it as error.
            put("class_mb", am.memoryClass)
        }
    }
}
