package dev.orbit.companion

import android.Manifest
import android.bluetooth.BluetoothManager
import android.bluetooth.le.AdvertiseCallback
import android.bluetooth.le.AdvertiseData
import android.bluetooth.le.AdvertiseSettings
import android.bluetooth.le.BluetoothLeAdvertiser
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.ParcelUuid
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Advertise a Bluetooth LE beacon so the laptop can play warmer/colder while someone hunts for this
 * phone.
 *
 * [OrbitFindMe] makes the phone shriek, which says "somewhere near". This is the other half: the
 * laptop measures the strength of this beacon and tells the person which way to walk.
 *
 * ## Why the phone has to do this at all
 *
 * The laptop is already paired to this phone as a hands-free unit, so reading the RSSI of *that* link
 * looks like it should work and would need no phone-side code. Measured on the laptop, 2026-08-19/20,
 * it does not: BlueZ never populates `Device1.RSSI` for a connected device (reading it fails with
 * `No such property`), the phone answers no BR/EDR inquiry because Android is only discoverable while
 * its Bluetooth settings screen is open, and the kernel's `Read_RSSI` needs a privileged mgmt socket
 * that returns `Permission Denied` to the daemon's user. A beacon the laptop can *scan* for is the
 * only version of the feature that works without giving the daemon `CAP_NET_ADMIN`.
 *
 * ## It only advertises while asked
 *
 * Advertising is not free — the radio transmits every ~100 ms at high power — so this runs only
 * between an explicit `on` and `off` from the laptop, and it has a self-stop timer on top. The timer
 * is the important part: if the daemon dies, the laptop sleeps, or the Wi-Fi link drops mid-hunt, the
 * `off` message never arrives, and without the timer the phone would advertise at high power until it
 * was rebooted. [OrbitFindMe] self-stops its ring for the same reason.
 *
 * ## The permission is the likely failure, so it is reported rather than logged
 *
 * `BLUETOOTH_ADVERTISE` is a runtime permission from API 31, and it is separate from the
 * `BLUETOOTH_CONNECT` that call-audio routing already asks for — granting one does not grant the
 * other. An ungranted permission here produces a phone that silently never advertises and a laptop
 * that sits on "listening…" for ever. So every refusal is sent back over the link with a reason the
 * person at the laptop can act on, instead of going into logcat where nobody will see it.
 */
object OrbitBeacon {

    const val PLUGIN = "hunt"
    private const val TAG = "OrbitBeacon"

    /**
     * The service UUID this beacon carries. It is the *only* thing that identifies the phone to the
     * laptop: Android randomises the advertiser's Bluetooth address and rotates it every few minutes,
     * so the laptop cannot match on an address. Must stay in step with `BEACON_UUID` in
     * `daemon/src/integration/btscan.rs`.
     */
    private val BEACON_UUID: ParcelUuid =
        ParcelUuid.fromString("d82d3bc8-ced9-42cb-a474-4f75d7079e64")

    /**
     * How long the beacon runs before switching itself off.
     *
     * Ten minutes is far longer than any real hunt and short enough that a hunt whose `off` never
     * arrives is not a battery bug. Deliberately not Android's own advertising timeout, which caps at
     * 180 s — that is short enough to expire during a genuine search, and it would look exactly like
     * the beacon having failed.
     */
    private const val SELF_STOP_MS = 10 * 60 * 1000L

    /** Own scope: the self-stop timer has to outlive the coroutine that started the beacon. */
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    private var advertiser: BluetoothLeAdvertiser? = null
    private var callback: AdvertiseCallback? = null

    /**
     * Which beacon this is. Incremented per start, so a self-stop timer belonging to a finished beacon
     * cannot switch off a later one — the same generation guard [OrbitFindMe]'s ring uses, and for the
     * same reason: the timer outlives the thing it was created for.
     */
    private var generation = 0

    suspend fun onPacket(ctx: Context, body: JsonObject) {
        when (val op = body.str("op")) {
            "beacon" -> if (body.bool("on") == true) start(ctx) else stop("the laptop asked")
            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    private suspend fun start(ctx: Context) {
        if (Build.VERSION.SDK_INT >= 31 &&
            ctx.checkSelfPermission(Manifest.permission.BLUETOOTH_ADVERTISE) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            // The most likely failure, and invisible from the laptop unless it is said out loud.
            refuse(
                "Orbit does not have the Bluetooth advertise permission on the phone. " +
                    "Open Orbit on the phone and grant it, then hunt again."
            )
            return
        }

        val manager = ctx.getSystemService(BluetoothManager::class.java)
        val adapter = manager?.adapter
        if (adapter == null) {
            refuse("this phone has no Bluetooth adapter")
            return
        }
        if (!adapter.isEnabled) {
            refuse("Bluetooth is switched off on the phone")
            return
        }
        // Distinct from a null advertiser below: this one is a permanent property of the hardware, and
        // telling the user to retry would be a lie.
        if (!adapter.isMultipleAdvertisementSupported) {
            refuse("this phone's Bluetooth hardware cannot advertise, so warmer/colder is not possible on it")
            return
        }
        val adv = adapter.bluetoothLeAdvertiser
        if (adv == null) {
            refuse("the phone's Bluetooth LE advertiser is unavailable right now")
            return
        }

        // Already running: re-arm rather than stacking a second advertiser, which Android would refuse
        // with ADVERTISE_FAILED_ALREADY_STARTED and which would look like the feature being broken.
        if (callback != null) {
            // The laptop repeats this request every ten seconds so the beacon survives this service
            // being killed and restarted, so this is the *common* path, not an anomaly — at Info it
            // would put a line in logcat every ten seconds for the length of every hunt.
            Log.d(TAG, "beacon already advertising; re-arming the self-stop timer")
            armSelfStop(++generation)
            report(ok = true, advertising = true)
            return
        }

        val settings = AdvertiseSettings.Builder()
            // Fast and loud, both on purpose. The laptop's trend window needs several samples per
            // second to be responsive to walking pace, and range matters more than power here because
            // the whole point is hearing the phone from another room. This runs for minutes, not hours.
            .setAdvertiseMode(AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY)
            .setTxPowerLevel(AdvertiseSettings.ADVERTISE_TX_POWER_HIGH)
            // Nothing ever connects to this; it exists to be *heard*. A connectable advertisement would
            // invite strangers' devices to open GATT connections to the phone for no benefit.
            .setConnectable(false)
            // No Android-side timeout — see SELF_STOP_MS for why the timer is ours instead.
            .setTimeout(0)
            .build()

        val data = AdvertiseData.Builder()
            .addServiceUuid(BEACON_UUID)
            // The device name is omitted deliberately. An advertisement is 31 bytes; a 128-bit service
            // UUID plus flags already uses 21 of them, and "Rohit Kumar's A03" would overflow it and
            // fail the whole advertisement with ADVERTISE_FAILED_DATA_TOO_LARGE.
            .setIncludeDeviceName(false)
            .setIncludeTxPowerLevel(true)
            .build()

        val gen = ++generation
        val cb = object : AdvertiseCallback() {
            override fun onStartSuccess(settingsInEffect: AdvertiseSettings?) {
                Log.i(TAG, "beacon advertising (tx=${settingsInEffect?.txPowerLevel})")
                scope.launch { report(ok = true, advertising = true) }
            }

            override fun onStartFailure(errorCode: Int) {
                // Cleared here as well as in stop(): a failed start leaves no advertiser running, and
                // keeping the callback would make every later attempt take the "already advertising"
                // path above and report success for a beacon that does not exist.
                callback = null
                advertiser = null
                val why = when (errorCode) {
                    ADVERTISE_FAILED_DATA_TOO_LARGE -> "the advertisement did not fit in 31 bytes"
                    ADVERTISE_FAILED_TOO_MANY_ADVERTISERS ->
                        "the phone is already running as many Bluetooth advertisers as it can"
                    ADVERTISE_FAILED_ALREADY_STARTED -> "this beacon was already advertising"
                    ADVERTISE_FAILED_INTERNAL_ERROR -> "the phone's Bluetooth stack returned an internal error"
                    ADVERTISE_FAILED_FEATURE_UNSUPPORTED -> "this phone cannot advertise over Bluetooth LE"
                    else -> "the phone refused to advertise (code $errorCode)"
                }
                Log.w(TAG, "beacon failed: $why")
                scope.launch { refuse(why) }
            }
        }

        val started = runCatching { adv.startAdvertising(settings, data, cb) }
        if (started.isFailure) {
            // startAdvertising throws SecurityException if the permission was revoked between the check
            // above and here, which is a real sequence when someone is toggling permissions.
            refuse("the phone could not start advertising: ${started.exceptionOrNull()?.message}")
            return
        }
        advertiser = adv
        callback = cb
        armSelfStop(gen)
    }

    private fun armSelfStop(gen: Int) {
        scope.launch {
            delay(SELF_STOP_MS)
            // Only if this is still the beacon that timer was created for.
            if (generation == gen && callback != null) {
                stop("nothing switched it off within ${SELF_STOP_MS / 60000} minutes")
            }
        }
    }

    /**
     * Stop advertising. Safe to call when nothing is running — the laptop sends `off` on every hunt
     * teardown, including ones that never got as far as starting a beacon.
     */
    fun stop(why: String) {
        val cb = callback ?: return
        val adv = advertiser
        callback = null
        advertiser = null
        generation++
        runCatching { adv?.stopAdvertising(cb) }
            .onFailure { Log.w(TAG, "could not stop advertising: ${it.message}") }
        Log.i(TAG, "beacon stopped: $why")
    }

    /** Called from the service's teardown, so a beacon never outlives the app that started it. */
    fun stopForShutdown() = stop("the Orbit service is shutting down")

    private suspend fun report(ok: Boolean, advertising: Boolean) {
        OrbitBus.send(PLUGIN, buildJsonObject {
            put("op", "beacon"); put("ok", ok); put("advertising", advertising)
        })
    }

    private suspend fun refuse(why: String) {
        Log.w(TAG, "not advertising: $why")
        OrbitBus.send(PLUGIN, buildJsonObject {
            put("op", "beacon"); put("ok", false); put("advertising", false); put("error", why)
        })
    }
}
