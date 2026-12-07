package dev.orbit.companion

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.TrafficStats
import android.os.BatteryManager
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.system.Os
import android.system.OsConstants
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import java.io.File
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong

/**
 * `plugin-cost` — T9, PROJECT_PLAN §4.4.
 *
 * This is the plugin that stops §4's performance matrix from being a table of nulls, and
 * it is the one held hardest to §4.2: **every figure here is measured, or absent.** There
 * is no vendor estimate, no model, and no plausible-looking zero anywhere below. When a
 * number cannot be obtained the key is simply not written, because a gap tells the truth
 * and a zero tells a lie that looks like data.
 *
 * Three tiers of trustworthiness, deliberately kept apart:
 *
 * 1. **Counted** — per-plugin bytes and packets, incremented by [countTx]/[countRx] at
 *    the exact point [OrbitLink] hands a line to the socket or lifts one off it. The
 *    plugin id travels with the call, so attribution is *by construction*: there is
 *    nothing to apportion and nothing to guess.
 * 2. **Read** — whole-app `TrafficStats` totals, RSS from `/proc/self/statm`, CPU from
 *    `/proc/self/stat`. Real kernel numbers, but for the whole app rather than per
 *    plugin. Reported alongside the counters rather than instead of them: the difference
 *    between the sum of the counters and the app total *is* the TLS and framing overhead,
 *    and that is worth being able to see.
 * 3. **Measured by controlled A/B** — the `current` block. See [sampleCurrent].
 *
 * ## What survives being killed, and what must not
 *
 * §3.4 says the service will be reaped, so the interesting question for every counter is
 * what it should mean after a restart.
 *
 *  * The **current-sample buckets survive everything**, including reboots. They are the
 *    whole point of the task and they take hours of screen-off time to fill; a
 *    calibration that reset on every kill would never complete, and the report would be
 *    permanently null for the wrong reason.
 *  * The **byte, packet and CPU counters survive a process kill but not a reboot**, and
 *    that asymmetry is forced rather than chosen: `TrafficStats` counters are cumulative
 *    since boot, so a baseline captured before a reboot would produce a negative delta.
 *    Detecting the reboot (see [bootWallMs]) and resetting is the only way to keep
 *    `app.tx_bytes` and the per-plugin counters describing the same window.
 */
object OrbitCost {

    private const val TAG = "OrbitCost"
    const val PLUGIN = "plugin-cost"

    /**
     * Both buckets need this many screen-off samples before a current figure is reported.
     * Matches `MIN_SAMPLES` in `daemon/src/plugin/phone_cost.rs`; if the two ever
     * disagree the daemon's threshold wins, because it is the one that decides whether to
     * publish. Chosen so a single anomalous sample cannot move a mean meaningfully.
     */
    private const val MIN_SAMPLES = 60

    /** How often a report goes out unprompted. PROTOCOL.md: on request and on a timer. */
    const val REPORT_INTERVAL_MS = 15 * 60 * 1000L

    /** How often we *try* to take a current sample. See [sampleCurrent] on why "try". */
    private const val SAMPLE_INTERVAL_MS = 60 * 1000L

    private const val PREFS = "orbit-cost"

    // Identifies the boot. Cumulative kernel counters are only comparable within one.
    private const val K_BOOT_WALL = "boot_wall_ms"
    // Wall clock at the first attach of this boot — the denominator for the per-hour rates.
    private const val K_EPOCH = "epoch_ms"
    private const val K_TX_BASE = "tx_base"
    private const val K_RX_BASE = "rx_base"
    private const val K_CPU_TICKS = "cpu_ticks"
    // Per-plugin counters, prefix + plugin id + suffix.
    private const val K_PLUGIN = "pl_"
    // The A/B buckets. Raw device units, summed; converted only at report time.
    private const val K_CONN_N = "conn_n"
    private const val K_CONN_SUM = "conn_sum"
    private const val K_IDLE_N = "idle_n"
    private const val K_IDLE_SUM = "idle_sum"
    // Largest magnitude ever seen, used to decide whether the device speaks µA or mA.
    private const val K_ABSMAX = "raw_absmax"

    private lateinit var appCtx: Context
    private val started = java.util.concurrent.atomic.AtomicBoolean(false)

    /** Counters, live in memory, seeded from prefs at [attach] and flushed on report. */
    private class Counters {
        val tx = AtomicLong()
        val rx = AtomicLong()
        val packets = AtomicLong()
    }
    private val counters = ConcurrentHashMap<String, Counters>()

    private var epochMs = 0L
    private var txBase = 0L
    private var rxBase = 0L
    private var cpuTicksBase = 0L

    private val prefs get() = appCtx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /**
     * Wall-clock time at which the device booted, to millisecond-ish accuracy.
     *
     * `currentTimeMillis - elapsedRealtime` is constant for the life of a boot and jumps
     * on reboot, which makes it the cheapest available boot identifier — `Build.BOOT_ID`
     * is not public API and `/proc/sys/kernel/random/boot_id` is not readable on this
     * device. NTP corrections move it by a few seconds, hence the tolerance in [attach].
     */
    private fun bootWallMs(): Long = System.currentTimeMillis() - SystemClock.elapsedRealtime()

    // -----------------------------------------------------------------------
    // Lifecycle
    // -----------------------------------------------------------------------

    /**
     * Seed the counters and start the sampler. Idempotent: [OrbitService.onCreate] may
     * run many times in one process life if Android restarts the service without
     * reclaiming the process, and double-seeding would double-count every byte.
     */
    fun attach(ctx: Context, scope: CoroutineScope) {
        appCtx = ctx.applicationContext
        if (!started.compareAndSet(false, true)) return

        val p = prefs
        val boot = bootWallMs()
        val storedBoot = p.getLong(K_BOOT_WALL, Long.MIN_VALUE)
        // 10 s of slack: a clock correction is not a reboot, and treating it as one would
        // silently discard a real measurement window.
        val sameBoot = storedBoot != Long.MIN_VALUE && Math.abs(storedBoot - boot) < 10_000L

        if (sameBoot) {
            // Same boot: pick the counters back up where the previous process life left
            // them. TrafficStats is still counting from the same origin, so the baseline
            // recorded then is still the right one to subtract now.
            epochMs = p.getLong(K_EPOCH, System.currentTimeMillis())
            txBase = p.getLong(K_TX_BASE, uidTx())
            rxBase = p.getLong(K_RX_BASE, uidRx())
            cpuTicksBase = p.getLong(K_CPU_TICKS, 0L)
            for ((k, v) in p.all) {
                if (!k.startsWith(K_PLUGIN)) continue
                val rest = k.removePrefix(K_PLUGIN)
                val dot = rest.lastIndexOf('.')
                if (dot <= 0) continue
                val id = rest.substring(0, dot)
                val n = (v as? Long) ?: continue
                val c = counters.getOrPut(id) { Counters() }
                when (rest.substring(dot + 1)) {
                    "tx" -> c.tx.set(n)
                    "rx" -> c.rx.set(n)
                    "pk" -> c.packets.set(n)
                }
            }
            Log.i(TAG, "resumed cost counters from a previous process life this boot")
        } else {
            // New boot. Everything boot-relative resets — but *not* the A/B buckets,
            // which are the one thing that must span reboots to ever reach 60 samples.
            epochMs = System.currentTimeMillis()
            txBase = uidTx()
            rxBase = uidRx()
            cpuTicksBase = 0L
            val e = p.edit()
            e.putLong(K_BOOT_WALL, boot)
            e.putLong(K_EPOCH, epochMs)
            e.putLong(K_TX_BASE, txBase)
            e.putLong(K_RX_BASE, rxBase)
            e.putLong(K_CPU_TICKS, 0L)
            for (k in p.all.keys) if (k.startsWith(K_PLUGIN)) e.remove(k)
            e.apply()
            Log.i(TAG, "new boot detected: byte/CPU counters reset, A/B buckets kept")
        }

        scope.launch {
            while (isActive) {
                delay(SAMPLE_INTERVAL_MS)
                runCatching { sampleCurrent() }
                    .onFailure { Log.d(TAG, "sample skipped: ${it.message}") }
            }
        }
    }

    /** Called from `onDestroy`. Best-effort: a kill -9 gets no chance to run this. */
    fun detach() {
        if (started.get()) runCatching { flush() }
    }

    // -----------------------------------------------------------------------
    // Tier 1 — counted, attributable by construction
    // -----------------------------------------------------------------------

    fun countTx(plugin: String, bytes: Int) {
        if (!started.get()) return
        val c = counters.getOrPut(plugin) { Counters() }
        c.tx.addAndGet(bytes.toLong())
        c.packets.incrementAndGet()
    }

    fun countRx(plugin: String, bytes: Int) {
        if (!started.get()) return
        val c = counters.getOrPut(plugin) { Counters() }
        c.rx.addAndGet(bytes.toLong())
        // `packets` counts plugin messages in *both* directions, matching the daemon's
        // single `packets` field. A split would need two wire fields the protocol
        // does not define.
        c.packets.incrementAndGet()
    }

    // -----------------------------------------------------------------------
    // Tier 3 — the controlled A/B
    // -----------------------------------------------------------------------

    /**
     * Take one battery-current sample, if this moment qualifies.
     *
     * This is a **controlled A/B, not a model**: sample the real discharge current while
     * the screen is off, bucket by whether the Orbit link happened to be up, and take the
     * difference of the two means at report time. Nothing is estimated; the only
     * arithmetic is a mean and a subtraction.
     *
     * Three gates, each of which throws away samples that would corrupt the comparison
     * rather than letting them dilute it:
     *
     *  * **Screen off.** The display dominates this phone's power draw by an order of
     *    magnitude. A screen-on sample tells you about the panel, not about Orbit, and
     *    mixing the two makes the difference of means meaningless.
     *  * **Not charging.** With a charger attached `CURRENT_NOW` reports charge current
     *    (RECON measured +762 mA on this device while idle-charging). Bucketing that
     *    against a discharge figure would produce an "attributable" current in the
     *    hundreds of mA that is pure artefact.
     *  * **Property actually supported.** `getIntProperty` returns `Integer.MIN_VALUE`
     *    for a property the device does not implement, and a literal zero on some
     *    kernels between updates. Both are discarded, because §4.2's rule is that an
     *    unmeasurable figure is absent, not zero.
     *
     * The sampler runs on an ordinary `delay`, which is not a wakeup timer, so while the
     * phone is in deep sleep it simply does not fire. That is deliberate: a plugin whose
     * job is to measure battery cost must not be a battery cost itself, and the price is
     * that accumulating 60 samples per bucket takes considerably longer than 60 minutes
     * of screen-off time. Absent-until-calibrated is the honest state in the meantime.
     */
    fun sampleCurrent() {
        val pm = appCtx.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return
        if (pm.isInteractive) return

        val bm = appCtx.getSystemService(Context.BATTERY_SERVICE) as? BatteryManager ?: return
        // The sticky broadcast is a cheap read with no receiver registered; `isCharging`
        // alone misses the "plugged in but full" case, which is also not a discharge.
        val status = appCtx.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val plugged = status?.getIntExtra(BatteryManager.EXTRA_PLUGGED, -1) ?: -1
        if (plugged != 0) return

        val raw = bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CURRENT_NOW)
        if (raw == Int.MIN_VALUE || raw == 0) return

        val connected = OrbitBus.linkUp.value
        val p = prefs
        val absMax = Math.max(p.getLong(K_ABSMAX, 0L), Math.abs(raw.toLong()))
        val nKey = if (connected) K_CONN_N else K_IDLE_N
        val sKey = if (connected) K_CONN_SUM else K_IDLE_SUM
        // Written on every sample rather than batched: a sample held in memory is a
        // sample lost to the next kill, and §3.4 says the kill is the normal case.
        // `apply()` is asynchronous and coalescing, so once a minute costs nothing.
        p.edit()
            .putInt(nKey, p.getInt(nKey, 0) + 1)
            .putLong(sKey, p.getLong(sKey, 0L) + raw.toLong())
            .putLong(K_ABSMAX, absMax)
            .apply()
    }

    /**
     * The divisor that turns a raw `CURRENT_NOW` reading into milliamps.
     *
     * `BATTERY_PROPERTY_CURRENT_NOW` is documented as microamperes, and several vendors
     * report milliamperes instead. This is a *unit determination from the data*, not an
     * estimate of the value: a phone discharging in single-digit-thousands of raw units
     * is reporting mA (nothing draws 3 A while its screen is off), while one reporting
     * hundreds of thousands is reporting µA. RECON measured 762 mA on this exact handset,
     * so the µA branch is the expected one here and the mA branch is insurance against a
     * different device.
     */
    private fun rawToMilliamps(absMax: Long): Double = if (absMax >= 10_000L) 1000.0 else 1.0

    /**
     * The `current` block, or null.
     *
     * Null until **both** buckets hold ≥ [MIN_SAMPLES]. PROTOCOL.md: "until then every
     * field is absent and the daemon reports `phone_ma: null`". Emitting partial buckets,
     * or zeros, or a difference computed from three samples, is the exact failure mode
     * §4.2 exists to prevent — it would look like a measurement and be a coin flip.
     */
    private fun currentBlock(): JsonObject? {
        val p = prefs
        val cn = p.getInt(K_CONN_N, 0)
        val idn = p.getInt(K_IDLE_N, 0)
        if (cn < MIN_SAMPLES || idn < MIN_SAMPLES) return null

        val div = rawToMilliamps(p.getLong(K_ABSMAX, 0L))
        val connMa = (p.getLong(K_CONN_SUM, 0L).toDouble() / cn) / div
        val idleMa = (p.getLong(K_IDLE_SUM, 0L).toDouble() / idn) / div

        return buildJsonObject {
            // Reported with the device's own sign convention intact, so the daemon can
            // see which convention this handset uses rather than having to trust us.
            put("connected_ma", connMa)
            put("connected_samples", cn)
            put("idle_ma", idleMa)
            put("idle_samples", idn)
            // Magnitudes, not signed values. Discharge is negative on this device and
            // positive on others; subtracting magnitudes makes "extra drain attributable
            // to Orbit" come out positive under either convention, which is what the
            // daemon's apportionment expects.
            put("attributable_ma", Math.abs(connMa) - Math.abs(idleMa))
        }
    }

    /** Human-readable calibration state, for the status screen. Never fabricates. */
    fun calibrationLine(ctx: Context): String {
        val p = ctx.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val cn = p.getInt(K_CONN_N, 0)
        val idn = p.getInt(K_IDLE_N, 0)
        return if (cn >= MIN_SAMPLES && idn >= MIN_SAMPLES)
            "calibrated ($cn linked / $idn unlinked screen-off samples)"
        else
            "calibrating — $cn/$MIN_SAMPLES samples with the link up, " +
                "$idn/$MIN_SAMPLES with it down. Screen-off and on battery only; " +
                "no current figure is reported until both are full."
    }

    // -----------------------------------------------------------------------
    // Tier 2 — read from the kernel
    // -----------------------------------------------------------------------

    /**
     * `TrafficStats` for our own UID needs no permission at all — that is the entire
     * reason this is the app-level figure rather than something from `NetworkStatsManager`,
     * which would need `PACKAGE_USAGE_STATS` and a user tap.
     *
     * Returns -1 (`UNSUPPORTED`) on devices that do not track per-UID bytes, which is why
     * every caller checks before subtracting.
     */
    private fun uidTx(): Long = TrafficStats.getUidTxBytes(Process.myUid())
    private fun uidRx(): Long = TrafficStats.getUidRxBytes(Process.myUid())

    /** Resident set size, from field 2 of `/proc/self/statm` (resident pages). */
    private fun rssBytes(): Long? = try {
        val fields = File("/proc/self/statm").readText().trim().split(' ')
        val pages = fields[1].toLong()
        pages * Os.sysconf(OsConstants._SC_PAGESIZE)
    } catch (e: Exception) {
        // A missing or unreadable procfs entry is unknown, not zero.
        null
    }

    /**
     * CPU seconds burned by this process, from `utime + stime` in `/proc/self/stat`.
     *
     * The parse skips past the last `)` before splitting. Field 2 is the executable name
     * in parentheses and it may contain spaces and parentheses of its own, so splitting
     * the whole line on whitespace is the classic way to read the wrong two numbers.
     */
    private fun procCpuTicks(): Long? = try {
        val line = File("/proc/self/stat").readText()
        val after = line.substring(line.lastIndexOf(')') + 1).trim()
        val f = after.split(' ')
        // After the comm field, index 0 is `state`, so utime/stime (fields 14/15 of the
        // whole line) land at 11 and 12 here.
        f[11].toLong() + f[12].toLong()
    } catch (e: Exception) {
        null
    }

    private fun clockTicksPerSec(): Long =
        Os.sysconf(OsConstants._SC_CLK_TCK).takeIf { it > 0 } ?: 100L

    // -----------------------------------------------------------------------
    // The report
    // -----------------------------------------------------------------------

    /**
     * Build a `plugin-cost` `report` body exactly as PROTOCOL.md specifies.
     *
     * Also flushes the counters, because the report is the natural once-per-15-minutes
     * moment to write them and writing them on every packet would put SharedPreferences
     * in the path of a file transfer.
     */
    fun report(): JsonObject {
        val uptimeMs = (System.currentTimeMillis() - epochMs).coerceAtLeast(0L)
        val uptimeSecs = uptimeMs / 1000

        val tx = uidTx()
        val rx = uidRx()
        val cpuTicks = procCpuTicks()

        val app = buildJsonObject {
            if (tx >= 0 && txBase >= 0) {
                val d = (tx - txBase).coerceAtLeast(0L)
                put("tx_bytes", d)
                // Rates only once the window is long enough to mean something. A byte
                // count divided by four seconds of uptime is an extrapolation, and §4.2
                // does not accept extrapolations dressed as measurements.
                if (uptimeSecs >= 60) put("tx_bytes_per_hour", d * 3600 / uptimeSecs)
            }
            if (rx >= 0 && rxBase >= 0) {
                val d = (rx - rxBase).coerceAtLeast(0L)
                put("rx_bytes", d)
                if (uptimeSecs >= 60) put("rx_bytes_per_hour", d * 3600 / uptimeSecs)
            }
            rssBytes()?.let { put("rss_bytes", it) }
            cpuTicks?.let {
                put("cpu_secs", (cpuTicksBase + it).toDouble() / clockTicksPerSec())
            }
            // A genuine measured zero, not a placeholder: Orbit acquires no `WakeLock`
            // anywhere, and holds no `WAKE_LOCK` permission with which to acquire one.
            // The foreground service keeps the *process* alive, which is not a wakelock.
            put("wakelock_secs", 0)
        }

        val plugins = buildJsonObject {
            for ((id, c) in counters) {
                val t = c.tx.get(); val r = c.rx.get(); val pk = c.packets.get()
                if (t == 0L && r == 0L && pk == 0L) continue
                put(id, buildJsonObject {
                    put("tx_bytes", t)
                    put("rx_bytes", r)
                    put("packets", pk)
                    put("wakelock_secs", 0)
                })
            }
        }

        val body = buildJsonObject {
            put("op", "report")
            put("uptime_secs", uptimeSecs)
            put("app", app)
            put("plugins", plugins)
            // Omitted entirely until calibrated. Not zeroed, not partially filled.
            currentBlock()?.let { put("current", it) }
        }

        runCatching { flush(cpuTicks) }
        return body
    }

    private fun flush(cpuTicks: Long? = procCpuTicks()) {
        val e = prefs.edit()
        for ((id, c) in counters) {
            e.putLong("$K_PLUGIN$id.tx", c.tx.get())
            e.putLong("$K_PLUGIN$id.rx", c.rx.get())
            e.putLong("$K_PLUGIN$id.pk", c.packets.get())
        }
        cpuTicks?.let { e.putLong(K_CPU_TICKS, cpuTicksBase + it) }
        e.apply()
    }
}
