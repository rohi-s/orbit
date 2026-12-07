package dev.orbit.companion

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.DisplayMetrics
import android.util.Log
import android.view.Surface
import android.view.WindowManager
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.coroutines.coroutineContext

/**
 * Phone screen -> laptop, over the bulk plane. T21.
 *
 * ## Why this is a separate service from [OrbitService]
 *
 * Android 14 enforces foreground-service types strictly, and `mediaProjection` is its own type
 * with its own permission. `OrbitService` is `dataSync` — the honest type for maintaining a link
 * and exchanging small state packets — and screen capture is not that. Declaring both types on one
 * service would work, but it would also mean the persistent connection service inherits the
 * stricter lifecycle rules and the scarier notification text of screen capture, permanently, for a
 * feature used occasionally.
 *
 * ## The consent is taken once and then HELD, not taken per capture
 *
 * Android's grant is per `MediaProjection` *instance*, not per capture: one consented instance can
 * create and release `VirtualDisplay`s as often as it likes. So this service exists in two states.
 * [MirrorConsentActivity] delivers a grant, the service turns it into a `MediaProjection` and then
 * **idles** holding it; from then on [startCapture] and [stopCapture] build and tear down the
 * display and the encoder with no further interaction. That is what makes a laptop-initiated
 * capture possible at all — a background request cannot show a consent dialog, and asking the user
 * to walk over to the phone and tap for every capture makes the feature useless.
 *
 * The previous shape captured immediately and called `stopSelf()` when the stream ended, which
 * destroyed the projection along with the service and so threw the consent away after a single
 * use.
 *
 * This is verified on the target phone, Android 13 / API 33. Android 14 (API 34) added a
 * restriction that a projection may only ever back one capture session and throws on the second
 * `createVirtualDisplay`; reuse there needs a fresh grant per capture and this class would have to
 * change. What is *not* discretionary on any version is [MediaProjection.Callback.onStop]: once
 * the user or the system revokes the token it is dead, so that path releases everything and stops
 * the service rather than pretending it still holds consent.
 *
 * ## Encoder settings, and why they are what they are
 *
 * Measured in Phase 0: the phone's encoder sustains 30 fps at 720x1600 and 1080p30 is its
 * realistic ceiling (RECON: ~4,500 macroblocks at native resolution gives ~54 fps of headroom).
 * The bottleneck is the *link*, not the encoder — around 13 Mbps at home against the 4-8 Mbps a
 * watchable stream needs. So the bitrate is set well under the link budget rather than near the
 * encoder's capability, and the keyframe interval is short enough that a laptop joining late or
 * dropping a frame recovers in about two seconds instead of waiting for a scene change.
 */
class OrbitMirrorService : Service() {

    companion object {
        private const val TAG = "OrbitMirror"
        private const val CHANNEL = "orbit-mirror"
        private const val NOTIF_ID = 2

        /** Set by [MirrorConsentActivity] immediately before starting this service. */
        const val EXTRA_RESULT_CODE = "result_code"
        const val EXTRA_RESULT_DATA = "result_data"

        /** The notification's Stop button. Means a full teardown, not just "stop capturing". */
        const val ACTION_STOP = "dev.orbit.companion.MIRROR_STOP"

        /** Half the measured home-Wi-Fi throughput, leaving room for everything else. */
        private const val BITRATE = 6_000_000
        private const val FPS = 30
        /** A keyframe every two seconds at 30 fps. */
        private const val I_FRAME_INTERVAL_S = 2

        /**
         * The service instance that is holding a projection, or null.
         *
         * A static handle rather than a bound `IBinder` because every caller is in this process and
         * wants a plain function call: [OrbitScreenMirror] starts a capture from a message handler,
         * [OrbitService] stops one when the link drops. Binding would mean an asynchronous connect
         * before either could say anything, and the answer to "can we capture right now?" has to be
         * available synchronously — it is the difference between refusing a laptop's request with a
         * reason and hanging on it.
         *
         * `@Volatile` because it is written from the main thread (service lifecycle) and read from
         * IO workers and the projection callback.
         */
        @Volatile private var held: OrbitMirrorService? = null

        /** Is a consented projection currently held, so a capture can start with no user interaction? */
        val hasProjection: Boolean get() = held?.projection != null

        /**
         * Lend the held projection to another capturer in this process, without giving up ownership.
         *
         * [OrbitAudioService] needs one for `AudioPlaybackCaptureConfiguration`, and Android's grant
         * is per `MediaProjection` *instance* rather than per capture — the same reason this service
         * holds one at all (see the class note). One instance can back an `AudioRecord` and a
         * `VirtualDisplay` at the same time, so screen mirroring and audio sharing genuinely run
         * together rather than one displacing the other. Verified on the target phone, API 33.
         *
         * **The borrower must never call `stop()` on what it gets back.** Stopping the projection
         * kills this service's consent along with it, so audio ending would silently make the next
         * screen capture demand another trip through the system dialog — and the connection between
         * the two would be invisible. Ownership stays here: only [releaseProjection] and `onDestroy`
         * stop it. Returning the raw object is still the right shape, because `AudioRecord.Builder`
         * takes a `MediaProjection` and there is nothing to wrap it in that would not have to expose
         * the same object anyway; the contract is documented and asserted by there being exactly one
         * caller.
         *
         * Null means no consent is held, which is the borrower's cue to send the user through
         * [MirrorConsentActivity] rather than to fail.
         */
        fun borrowProjection(): MediaProjection? = held?.projection

        /** Is a capture running right now? */
        val isCapturing: Boolean get() = held?.capturing == true

        /** The older name for [isCapturing], kept because callers outside this file use it. */
        val running: Boolean get() = isCapturing

        /**
         * Start streaming this screen to the laptop, reusing the held projection.
         * Returns null on success, or a human-readable reason on failure.
         * Safe to call when already capturing (returns null, does nothing).
         */
        suspend fun startCapture(): String? {
            val svc = held ?: return "this phone is not holding screen-capture consent; " +
                "open Orbit and allow mirroring once"
            return svc.beginCapture()
        }

        /** Stop the current capture but KEEP the projection for next time. */
        fun stopCapture() {
            held?.endCapture("stopped on request")
        }

        /**
         * Release the projection too. The next capture will need consent again.
         *
         * The service goes with it: its whole purpose is to hold the grant, and a foreground
         * service left running with a notification saying it is ready — when it is not, and cannot
         * become ready without a trip through the consent dialog — is a lie to the user. `held` is
         * cleared here rather than waiting for `onDestroy`, so [hasProjection] tells the truth
         * immediately instead of for however long it takes the main thread to get to teardown.
         */
        fun releaseProjection() {
            val svc = held ?: return
            held = null
            Log.i(TAG, "releasing the projection on request; consent will be needed again")
            svc.stopSelf()
        }
    }

    /**
     * Outlives an individual capture, unlike [OrbitWebcamService]'s scope, because the service
     * outlives one now. Only `onDestroy` cancels it; a stopped capture cancels its own drain job.
     */
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    // `@Volatile` on all of these, and it is not decoration. They are written on a Dispatchers.IO
    // worker during setup, read and cleared from a drain job's completion handler on a different IO
    // thread, and read again by `onDestroy` on the main thread. Without a happens-before edge,
    // teardown can read a stale null and leave a VirtualDisplay alive — which on this phone means
    // the screen is still being captured with nothing in the app able to point at it.
    @Volatile private var projection: MediaProjection? = null
    @Volatile private var virtualDisplay: VirtualDisplay? = null
    @Volatile private var codec: MediaCodec? = null
    @Volatile private var surface: Surface? = null
    @Volatile private var bulk: OrbitBulk? = null
    @Volatile private var drainJob: Job? = null

    /** True from the first acquisition of a capture until the last release of it. */
    @Volatile private var capturing = false

    /**
     * Set the moment service teardown begins, and checked everywhere that acquires something.
     *
     * `scope.cancel()` is not enough on its own, exactly as in [OrbitWebcamService]. Cancellation
     * is only observed at suspension points and the setup path is nearly all blocking calls —
     * `lastKnownPeer`, `OrbitBulk.open`, `createEncoderByType`, `createVirtualDisplay`. So a stop
     * arriving during setup could not interrupt it: the coroutine ran on and created a
     * VirtualDisplay *after* `onDestroy` had already released nothing, because every field was
     * still null, and the capture continued with no owner left to stop it.
     */
    @Volatile private var stopping = false

    /**
     * The same idea, one level down: this capture has been asked to end.
     *
     * Distinct from [stopping] because a stopped capture is the normal case now — the service and
     * the projection survive it — so the setup path needs a gate that means "abandon this capture"
     * without meaning "the service is dying".
     */
    @Volatile private var captureStopping = false

    /** For the notification text; the laptop's name is only known once a peer is found. */
    @Volatile private var peerName: String? = null

    /** Serialises start against stop, so the two cannot interleave over the resource fields. */
    private val lifecycle = Any()

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // START_NOT_STICKY, unlike OrbitService. Android must NOT restart this on its own: the
        // projection lives in this process, so a restarted service would come back holding
        // nothing, and mirroring resuming by itself would also be a surprise the user did not
        // consent to.
        createChannel()

        // startForeground before anything else on every path, including the Stop one. This service
        // is only ever started with startForegroundService, and the promise made by that call has
        // to be kept even when the answer is "stop immediately" — otherwise the platform kills the
        // process with ForegroundServiceDidNotStartInTimeException instead.
        startForeground(NOTIF_ID, notification(stateText(), virtualDisplay != null))

        if (intent?.action == ACTION_STOP) {
            // A full teardown, not just `stopCapture()`. Someone tapping Stop on a capture
            // notification means "stop capturing me", and keeping a live grant that the laptop
            // could immediately reuse without another tap would defeat exactly that.
            Log.i(TAG, "stopping on request from the notification")
            if (held === this) held = null
            stopSelf()
            return START_NOT_STICKY
        }

        val code = intent?.getIntExtra(EXTRA_RESULT_CODE, 0) ?: 0
        val data: Intent? = if (Build.VERSION.SDK_INT >= 33) {
            intent?.getParcelableExtra(EXTRA_RESULT_DATA, Intent::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent?.getParcelableExtra(EXTRA_RESULT_DATA)
        }
        if (code == 0 || data == null) {
            // A start with no grant is only sensible if one is already held — a redundant tap on
            // "Allow mirroring", say. Tearing down in that case would silently throw away consent
            // the user already gave.
            if (projection != null) {
                Log.i(TAG, "start with no grant, but one is already held; staying as we are")
                return START_NOT_STICKY
            }
            Log.w(TAG, "no projection grant in the start intent and none held; stopping")
            stopSelf()
            return START_NOT_STICKY
        }

        // A second grant while one is held. Adopt the new one and let the old one go, rather than
        // dropping the new grant on the floor: the user just answered the dialog, so refusing here
        // would look like the tap did nothing. The running capture goes first — its VirtualDisplay
        // belongs to the projection about to be stopped.
        if (projection != null) {
            Log.i(TAG, "a fresh grant arrived; replacing the one held")
            endCapture("a fresh consent replaced the held one")
            releaseHeldProjection()
        }

        val mgr = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val proj = try {
            // Must happen after startForeground with the mediaProjection type, or this throws.
            mgr.getMediaProjection(code, data)
        } catch (e: Exception) {
            Log.e(TAG, "getMediaProjection failed: ${e.message}")
            stopSelf()
            return START_NOT_STICKY
        }
        if (proj == null) {
            Log.e(TAG, "the grant produced no projection; stopping")
            stopSelf()
            return START_NOT_STICKY
        }

        // Assigned before the callback is registered, so the identity test inside `onStop` can tell
        // "this is the projection we still hold" from "this is one we stopped ourselves".
        projection = proj
        // The Handler is NOT optional, and passing null is not "use the default".
        //
        // `registerCallback(cb, null)` makes MediaProjection construct a Handler on the *calling*
        // thread. That is the main thread here so it would survive, but this ran on an IO worker
        // before and threw `Can't create handler inside thread ... that has not called
        // Looper.prepare()`, taking the whole process down — including OrbitService's control
        // link, which is why the laptop also showed the session dropping. Naming the looper
        // explicitly makes the call safe from wherever it is made.
        proj.registerCallback(object : MediaProjection.Callback() {
            override fun onStop() {
                // Also fires when *we* stop a projection — during a grant replacement, or in
                // `onDestroy`. Both null the field first, so a mismatch here means the stop was
                // ours and there is nothing to react to. Treating it as a revocation would have
                // the replacement path immediately stop the projection it had just adopted.
                if (projection !== proj) {
                    Log.d(TAG, "ignoring onStop for a projection we released ourselves")
                    return
                }
                // The user revoked capture from the system UI, or the system did. Normal, not an
                // error — but the token is dead and cannot back another VirtualDisplay, so holding
                // the service open would leave `hasProjection` lying to the laptop.
                Log.i(TAG, "the projection was revoked; releasing everything")
                if (held === this@OrbitMirrorService) held = null
                stopSelf()
            }
        }, Handler(Looper.getMainLooper()))

        held = this
        stopping = false

        // A grant that arrived in *this* intent came from the person tapping "Mirror this screen", and that
        // tap means "start now" — so capture starts here rather than waiting to be asked.
        //
        // This is the half that the projection-reuse change lost. Before it, the service captured as soon as
        // it had a grant and stopped when the stream ended; after it, the service holds the grant and idles
        // so the laptop can start and stop mirroring without another dialog. Idling is right for the
        // laptop-initiated case and wrong for this one, and the difference was not made: the button armed
        // mirroring and nothing ever asked, so it looked broken from the phone — consent given, notification
        // shown, no picture on the laptop, nothing in the log but
        // "holding a projection; idle until a capture is asked for".
        Log.i(TAG, "a fresh grant from the app; starting capture")
        updateNotification(stateText())
        scope.launch {
            val err = beginCapture()
            if (err != null) {
                Log.w(TAG, "the requested capture did not start: $err")
                // Said out loud on the phone, because the tap happened on the phone and the reason would
                // otherwise only exist in a log the person tapping cannot read.
                updateNotification("could not start mirroring — $err")
            }
        }
        return START_NOT_STICKY
    }

    /**
     * Acquire everything a capture needs and start draining, or explain why not.
     *
     * The duplicate-start guard is the [OrbitWebcamService] one and it is here for the same reason:
     * every resource lives in a single-valued field, so a second setup would overwrite the first's
     * display, codec, surface and socket, and the release path would then give back only the second
     * set and leak the first. With a laptop and a phone both able to ask for a capture, two starts
     * crossing is a real path rather than a theoretical one.
     */
    private suspend fun beginCapture(): String? {
        val proj = projection
            ?: return "the screen-capture consent is gone; allow mirroring again"
        synchronized(lifecycle) {
            if (capturing) {
                Log.i(TAG, "already capturing; ignoring a duplicate start")
                return null
            }
            // Set before anything is acquired, so a concurrent start is refused rather than raced.
            capturing = true
            captureStopping = false
        }

        val reason = try {
            // Dispatchers.IO explicitly: callers reach this from wherever their message handler
            // happens to run, and every step of setup blocks — `OrbitBulk.open` alone can sit for
            // eight seconds on the connect.
            withContext(Dispatchers.IO) { setUpCapture(proj) }
        } catch (e: CancellationException) {
            // The caller's coroutine went away mid-setup. Whatever was acquired is in the fields
            // and nothing else will ever come back for it.
            releaseCapture("the start was cancelled")
            throw e
        } catch (e: Throwable) {
            // Wrapped, because a foreground service must not be able to take the process down with
            // it. An uncaught throw in here killed OrbitService too — so a mirroring bug also
            // dropped the control link, notifications and clipboard, and the visible symptom was
            // "the app crashed" rather than "mirroring failed".
            Log.e(TAG, "mirroring failed: ${e.message}", e)
            "mirroring failed: ${e.message}"
        }
        if (reason != null) {
            releaseCapture(reason)
            return reason
        }
        return null
    }

    private suspend fun setUpCapture(proj: MediaProjection): String? {
        val client = OrbitClient(applicationContext)

        // Remembered address first, announcement second.
        //
        // Waiting for a broadcast was the original behaviour and it was the reason mirroring
        // appeared to do nothing: the laptop announces periodically, so this sat in "Looking for
        // the laptop…" for most of an interval — and if broadcast is filtered on the network, for
        // the whole timeout. The paired laptop's address is already known from the control link,
        // so there is no reason to rediscover it.
        val found = client.lastKnownPeer()?.also {
            Log.i(TAG, "using the remembered laptop address ${it.second.hostAddress}")
        } ?: run {
            updateNotification("Looking for the laptop…")
            client.awaitAnnouncement(timeoutMs = 30_000)
        }
        if (found == null) {
            Log.w(TAG, "no laptop found by memory or announcement; cannot mirror")
            return "no laptop found"
        }
        val (peer, addr) = found

        // Native panel size, capped so an unusually large display cannot ask the encoder for
        // something it cannot sustain. Width and height are rounded to even numbers because H.264
        // chroma subsampling requires it and the encoder silently produces garbage otherwise.
        val metrics = DisplayMetrics()
        @Suppress("DEPRECATION")
        (getSystemService(Context.WINDOW_SERVICE) as WindowManager).defaultDisplay
            .getRealMetrics(metrics)
        // Budget by total PIXELS, not by the longest edge.
        //
        // Capping the long edge at 1080 was wrong for a portrait phone: this panel is 720x1600, so
        // the rule scaled it to 486x1080 and threw away a third of the resolution for no reason.
        // Phase 0 measured this device sustaining 30 fps at exactly 720x1600 — 1.15 MP, well under
        // the 1080p encode it also manages — so native should pass through untouched.
        //
        // A pixel budget expresses the actual constraint, which is encoder throughput per frame
        // rather than any single dimension. 1920x1080 = 2.07 MP is the ceiling Phase 0 established.
        val srcW = metrics.widthPixels
        val srcH = metrics.heightPixels
        val budget = 1920.0 * 1080.0
        val pixels = srcW.toDouble() * srcH.toDouble()
        val scale = if (pixels > budget) Math.sqrt(budget / pixels) else 1.0
        // `and -2` clears the low bit, making both dimensions even. H.264 chroma is subsampled
        // 2x2, so an odd dimension is not representable — encoders accept it and then produce
        // either a hard failure or a sheared image, depending on the device.
        val w = ((srcW * scale).toInt()) and -2
        val h = ((srcH * scale).toInt()) and -2
        Log.i(TAG, "capturing ${srcW}x$srcH as ${w}x$h (scale ${"%.3f".format(scale)})")
        val dpi = metrics.densityDpi

        // Every gate below tests both flags and returns a reason instead of carrying on. The
        // caller turns a non-null reason into a release, so a stop that lands mid-setup gives back
        // exactly what had been acquired by the time it was noticed.
        if (stopping || captureStopping) return "stopped before the stream opened"

        val link = OrbitBulk.open(client, peer, addr, "mirror-in", w, h, FPS)
            ?: return "the laptop refused the stream"
        bulk = link
        if (stopping || captureStopping) return "stopped while the stream was opening"

        val enc = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        // Assigned before `configure`, not after `start`. Both `configure` and
        // `createInputSurface` can throw on a device that dislikes the format, and a codec that
        // was created but never reached the field is one nothing can release — the native encoder
        // stays allocated for the life of the process and the next capture fails to get one.
        codec = enc
        enc.configure(encoderFormat(w, h), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val inputSurface = enc.createInputSurface()
        surface = inputSurface
        enc.start()
        if (stopping || captureStopping) return "stopped while the encoder was starting"

        virtualDisplay = proj.createVirtualDisplay(
            "OrbitMirror", w, h, dpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            inputSurface, null, null,
        )
        // The last gate. Past here the drain job exists and owns the wind-down.
        if (stopping || captureStopping) return "stopped as the capture was starting"

        peerName = peer.deviceName
        drainJob = scope.launch { drain(enc, link) }
        updateNotification("Presenting this screen to ${peer.deviceName} · ${w}x$h", active = true)
        Log.i(TAG, "capture started to ${peer.deviceName}")
        return null
    }

    private fun encoderFormat(w: Int, h: Int): MediaFormat =
        MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface,
            )
            setInteger(MediaFormat.KEY_BIT_RATE, BITRATE)
            setInteger(MediaFormat.KEY_FRAME_RATE, FPS)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, I_FRAME_INTERVAL_S)
            // Baseline: the laptop decodes anything, but a phone encoder asked for High profile
            // sometimes silently falls back and changes latency characteristics. Baseline also has
            // no B-frames, so there is no reordering delay — which matters more than compression
            // efficiency when the point is interactivity.
            setInteger(
                MediaFormat.KEY_PROFILE,
                MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline,
            )
            if (Build.VERSION.SDK_INT >= 30) {
                // Ask for as little encoder buffering as the device will allow.
                setInteger(MediaFormat.KEY_LATENCY, 1)
            }
            // Realtime rather than best-effort. Without it the encoder is free to batch work for
            // throughput, which is the right trade for saving a file and the wrong one here.
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            // Constant bitrate, because the default variable mode spends its budget in bursts: a scroll
            // produces a spike far above BITRATE, the spike does not fit down the link, and the frames
            // behind it queue. A steady rate is slightly worse-looking and much steadier to deliver,
            // and steadiness is what interactivity is made of.
            setInteger(
                MediaFormat.KEY_BITRATE_MODE,
                MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR,
            )
        }

    /**
     * Move encoded access units onto the wire.
     *
     * `csd-0`/`csd-1` (SPS and PPS) arrive as a `BUFFER_FLAG_CODEC_CONFIG` buffer and are
     * forwarded as an ordinary frame rather than stored: the laptop runs the bytes through
     * `h264parse`, which needs the parameter sets in-band, and re-sending them costs nothing
     * because they appear once.
     *
     * The loop tests this coroutine's own context rather than the service scope, because the scope
     * now outlives a capture: stopping one cancels this job alone and leaves the service holding
     * the projection.
     */
    private suspend fun drain(enc: MediaCodec, link: OrbitBulk) {
        val info = MediaCodec.BufferInfo()
        var frames = 0L
        var lastKeepAlive = System.currentTimeMillis()
        try {
            while (coroutineContext.isActive && !captureStopping && link.isAlive) {
                // 100 ms rather than -1: a blocking wait would never notice the link dying on a
                // completely static screen, and this is also where the keep-alive gets its chance.
                // It doubles as the resolution of a stop — the loop cannot notice one while it is
                // parked in here.
                val idx = enc.dequeueOutputBuffer(info, 100_000)
                if (idx >= 0) {
                    val buf = enc.getOutputBuffer(idx)
                    if (buf != null && info.size > 0) {
                        val bytes = ByteArray(info.size)
                        buf.position(info.offset)
                        buf.limit(info.offset + info.size)
                        buf.get(bytes)
                        if (!link.sendFrame(bytes)) break
                        frames++
                        lastKeepAlive = System.currentTimeMillis()
                    }
                    enc.releaseOutputBuffer(idx, false)
                    if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) break
                } else if (idx == MediaCodec.INFO_TRY_AGAIN_LATER) {
                    // Nothing encoded — a static screen produces no frames at all. Prove the
                    // connection is alive so the laptop does not reap it as stalled.
                    if (System.currentTimeMillis() - lastKeepAlive > 5_000) {
                        if (!link.keepAlive()) break
                        lastKeepAlive = System.currentTimeMillis()
                    }
                }
            }
        } catch (e: Exception) {
            Log.d(TAG, "drain ended: ${e.message}")
        }
        Log.i(TAG, "mirror ended after $frames frames")
        // Back to idle, keeping the projection: no `stopSelf()` here. The stream ending is the
        // laptop closing a window, not the user withdrawing consent, and the old code's stopSelf
        // is exactly what made the next capture need another tap.
        releaseCapture(null)
    }

    /** Stop the capture, keep the projection. */
    private fun endCapture(why: String) {
        if (!capturing) return
        Log.i(TAG, "ending the capture: $why (the projection stays held)")
        releaseCapture(null)
    }

    /**
     * End the capture and give back everything it acquired, in two phases.
     *
     * The split is what keeps a start/stop/start/stop sequence from either leaking or crashing.
     *
     * Phase one runs on whichever thread asked to stop. It raises [captureStopping] — a setup still
     * in flight has almost no suspension point to be cancelled at, so the flag is the only way it
     * hears about the stop — cancels the drain job, and closes the socket. Closing the socket is
     * not tidiness: `soTimeout` is 0 and `sendFrame` blocks indefinitely against a peer that
     * stopped reading, and cancelling a coroutine cannot interrupt a blocking write. Closing the
     * socket is what makes that write throw and the loop exit.
     *
     * Phase two — the display, the codec, its input surface — is deferred to the drain job's
     * *completion* rather than done here. `drain` spends nearly all of its life inside
     * `dequeueOutputBuffer`, which cancellation does not interrupt, so releasing the codec from the
     * stopping thread means releasing it while another thread is in a native call on it: an
     * IllegalStateException from `getOutputBuffer` at best, and on devices where `release()` races
     * the native codec thread, a segfault that takes the process down. A completion handler orders
     * the release strictly after the last codec call without blocking the caller on a join.
     *
     * Every field is nulled as it is released, so the two phases running twice — a stop racing a
     * drain that was ending anyway — releases each resource exactly once.
     */
    private fun releaseCapture(reason: String?) {
        var job: Job? = null
        synchronized(lifecycle) {
            captureStopping = true
            // Read, not taken. Clearing the field here would make a *second* stop — a laptop
            // stopping the capture and then the service being destroyed a moment later — see no
            // job, decide nothing can be inside the codec, and release it inline while the drain
            // job was still parked in `dequeueOutputBuffer`. Leaving it in place means every
            // stopper defers to the same completion. Phase two clears it.
            job = drainJob
            // Before the codec, deliberately: this is what unblocks a stuck `sendFrame` so the
            // drain job can complete and phase two can run at all.
            runCatching { bulk?.close() }
        }
        val pending = job
        if (pending != null && !pending.isCompleted) {
            pending.cancel()
            pending.invokeOnCompletion { releaseCaptureMedia(reason) }
        } else {
            // No drain job ever started — setup failed, or a stop landed during it — so nothing
            // can be inside the codec and releasing inline is safe.
            releaseCaptureMedia(reason)
        }
    }

    private fun releaseCaptureMedia(reason: String?) {
        synchronized(lifecycle) {
            drainJob = null
            // Order matters: stop producing before tearing down what consumes.
            runCatching { virtualDisplay?.release() }
            virtualDisplay = null
            runCatching { codec?.signalEndOfInputStream() }
            runCatching { codec?.stop() }
            runCatching { codec?.release() }
            codec = null
            runCatching { surface?.release() }
            surface = null
            runCatching { bulk?.close() }
            bulk = null
            peerName = null
            // `capturing` last. It is the flag a concurrent `startCapture` tests, so clearing it
            // before the resources are actually back would let the next capture create a second
            // VirtualDisplay against a codec this one is still releasing.
            capturing = false
        }
        if (stopping) return
        if (reason != null) {
            updateNotification("Mirroring stopped: $reason")
            // The failure is worth showing, but not worth keeping: left there, the notification
            // would claim mirroring is broken long after the reason had passed. Reverting says
            // "ready" again once the message has been readable for a few seconds.
            scope.launch {
                delay(4_000)
                if (!capturing && !stopping) updateNotification(stateText())
            }
        } else {
            updateNotification(stateText())
        }
    }

    /**
     * Stop the projection we hold and forget it.
     *
     * The field is nulled *before* the stop, because `stop()` calls our own `MediaProjection.Callback.onStop`
     * and the identity test there uses the field to tell a revocation from a release of our own.
     */
    private fun releaseHeldProjection() {
        val proj = projection
        projection = null
        runCatching { proj?.stop() }
    }

    override fun onDestroy() {
        // `stopping` before anything else, so a setup coroutine still in flight sees it and gives
        // back what it acquires instead of leaking it.
        stopping = true
        if (held === this) held = null
        // Phase two of this lands on the drain job's completion, which is ordered after the job's
        // last codec call — the reason the scope is not cancelled first as it is in
        // OrbitWebcamService. Cancelling the scope here would cancel that job before its completion
        // handler was even registered, and the codec and the VirtualDisplay would survive the
        // service.
        releaseCapture(null)
        releaseHeldProjection()
        scope.cancel()
        Log.i(TAG, "mirror service stopped")
        super.onDestroy()
    }

    private fun createChannel() {
        val ch = NotificationChannel(CHANNEL, "Orbit screen mirroring",
            NotificationManager.IMPORTANCE_LOW)
        ch.setShowBadge(false)
        getSystemService(NotificationManager::class.java).createNotificationChannel(ch)
    }

    /** What the notification should say when nothing more specific is happening. */
    private fun stateText(): String =
        if (virtualDisplay != null) {
            "Presenting this screen to ${peerName ?: "the laptop"}"
        } else {
            "Ready to mirror. Nothing is being captured."
        }

    /**
     * The notification, and it is a safety mechanism rather than a formality.
     *
     * The title carries the word "Orbit" in both states on purpose: Android shows a capture
     * notification for whatever is capturing, so one that does not name Orbit tells the user
     * something *else* has their screen. The Stop action is there in both states too — while
     * capturing it ends the capture, and while idle it hands back the consent — because the only
     * defence against a capture the user did not expect is being able to end it from wherever they
     * noticed it, without hunting through the app.
     */
    private fun notification(text: String, active: Boolean): Notification {
        val stop = PendingIntent.getForegroundService(
            this,
            NOTIF_ID,
            Intent(this, OrbitMirrorService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(this, CHANNEL)
            .setContentTitle(
                if (active) "Orbit — mirroring this screen" else "Orbit — ready to mirror"
            )
            .setContentText(text)
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setOngoing(true)
            .addAction(
                Notification.Action.Builder(
                    android.graphics.drawable.Icon.createWithResource(
                        this, android.R.drawable.ic_menu_close_clear_cancel
                    ),
                    "Stop",
                    stop,
                ).build()
            )
            .build()
    }

    private fun updateNotification(text: String, active: Boolean = virtualDisplay != null) {
        runCatching {
            getSystemService(NotificationManager::class.java)
                .notify(NOTIF_ID, notification(text, active))
        }
    }
}
