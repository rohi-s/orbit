package dev.orbit.companion

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.ImageFormat
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.util.Log
import android.util.Size
import android.view.Surface
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.isActive
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * The phone as a webcam for the laptop.
 *
 * ## Why this is a separate service from mirroring
 *
 * [OrbitMirrorService] and this one are the same shape — H.264 into the encoder's input surface, encoded
 * access units onto the bulk plane — and deliberately not merged. They differ in the two things Android
 * cares most about: the *source* (a `MediaProjection` grant versus an open camera) and the foreground
 * service *type* (`mediaProjection` versus `camera`). A single service would have to declare both types
 * and hold whichever it was not using, which on Android 14+ means asking for a permission it does not
 * need for the job it is doing.
 *
 * Running both at once is also legitimate — mirroring the screen while the camera feeds a call — and one
 * service could not do that.
 *
 * ## Why Camera2 and not CameraX
 *
 * CameraX is the better API for a camera *app*: it manages preview, analysis and capture use cases and
 * papers over device quirks. None of that applies here. This needs exactly one thing — the sensor rendered
 * into a `Surface` the encoder owns — which is Camera2's native shape and about thirty lines. CameraX
 * would add a dependency and a lifecycle to satisfy for no capability gained.
 *
 * ## Orientation is not corrected, and that is stated rather than hidden
 *
 * Frames go from the sensor straight into the encoder, so they arrive in *sensor* orientation. Phone
 * sensors are natively landscape, so held sideways the picture is upright, and held portrait it is
 * rotated. Nothing here rotates it: doing so would mean either an intermediate GL pass (cost and
 * complexity on the phone, which is the battery-constrained end) or `MediaFormat.KEY_ROTATION`, which only
 * writes container metadata that a raw H.264 consumer never sees. The honest place to rotate is the
 * laptop's GStreamer pipeline, which is already transcoding.
 */
class OrbitWebcamService : Service() {

    companion object {
        private const val TAG = "OrbitWebcam"
        private const val CHANNEL = "orbit-webcam"
        private const val NOTIF_ID = 5

        /** `"front"` or `"back"`; anything else means front. */
        const val EXTRA_LENS = "lens"

        const val ACTION_STOP = "dev.orbit.companion.WEBCAM_STOP"

        /**
         * Lower than mirroring's 6 Mbit/s.
         *
         * A webcam is a small moving subject against a mostly static background, which H.264 handles well;
         * a mirrored screen is full of hard edges and text, which it does not. Spending mirroring's budget
         * here would waste phone battery and link capacity for no visible gain.
         */
        private const val BITRATE = 3_000_000
        private const val FPS = 30
        private const val I_FRAME_INTERVAL_S = 2

        /**
         * The resolution to aim for.
         *
         * 1280x720 rather than the panel's native size: this is a webcam, so the consumer is a video call
         * that will scale it down anyway, and 720p is the size every conferencing tool treats as native.
         * The closest size the camera actually offers is chosen — asking for an unsupported one is how a
         * capture session fails with a message about surfaces rather than about resolution.
         */
        private val TARGET = Size(1280, 720)

        @Volatile
        var running = false
            private set

        /**
         * Is there a service instance at all, as opposed to one that has reached the first frame?
         *
         * [running] only becomes true once the camera is delivering, which is one to three seconds after
         * the tap on this device. A Stop pressed inside that window still has to be sent, and deciding
         * with [running] told the user "the webcam is not running" while a camera was mid-open — and left
         * the sensor on.
         */
        @Volatile
        var live = false
            private set

        /** Why the last attempt failed, for the UI to show. */
        @Volatile
        var lastError: String? = null
            private set
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    // `@Volatile` on all of these, and it is not decoration. `camera` and `session` are written on the
    // camera's HandlerThread, the rest on a Dispatchers.IO worker, and `onDestroy` reads every one of them
    // on the main thread. Without a happens-before edge, teardown can read a stale `null` for `camera` and
    // leave the sensor open — which on a phone means the camera indicator stays lit and no other app can
    // use the camera until this process dies.
    @Volatile private var camera: CameraDevice? = null
    @Volatile private var session: CameraCaptureSession? = null
    @Volatile private var codec: MediaCodec? = null
    @Volatile private var surface: Surface? = null
    @Volatile private var bulk: OrbitBulk? = null

    /** Camera2 callbacks need a Looper thread of their own; the IO dispatcher has none. */
    @Volatile private var camThread: HandlerThread? = null

    /**
     * Set the moment teardown begins, and checked everywhere that acquires something.
     *
     * `scope.cancel()` is not enough on its own. Cancellation is only observed at suspension points, and
     * the setup path has none — `lastKnownPeer`, `OrbitBulk.open`, `createEncoderByType` and `openCamera`
     * are all blocking calls. So a Stop arriving during setup could not interrupt it: the coroutine ran on
     * to open the camera *after* `onDestroy` had already released nothing (every field was still null), and
     * the sensor stayed on with no way left to close it.
     *
     * The camera callbacks need the same check for the same reason: `openCamera` returns immediately and
     * `onOpened` lands hundreds of milliseconds later, potentially after the service is gone.
     */
    @Volatile private var stopping = false

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            Log.i(TAG, "stopping on request")
            // `startForeground` before `stopSelf`, even though this instance is about to be destroyed.
            //
            // Every Stop arrives by `startForegroundService` — the notification action has to, since the
            // shade can be pulled down with the app in the background — and that call puts the service
            // under a five-second obligation to promote itself. Returning without doing so is fatal rather
            // than ignored: the framework throws
            // `RemoteServiceException$ForegroundServiceDidNotStartInTimeException` on the main looper and
            // kills the *process*, which also drops OrbitService's control link, the notification mirror
            // and the clipboard. Reproduced on SM-A035F / Android 13 by pressing Stop with no session
            // running; pid 8419 became 8913.
            //
            // When a session is running this is the same instance that already promoted itself, so the
            // call is a cheap no-op. When nothing is running it is the only thing standing between a Stop
            // and a dead process, and it has to be here rather than only in the caller because the session
            // can end by itself — a camera error, or the phone walking out of Wi-Fi — a moment before the
            // tap lands.
            createChannel()
            runCatching { startForeground(NOTIF_ID, notification("Stopping…")) }
            stopSelf()
            return START_NOT_STICKY
        }

        createChannel()

        // Refuse a second start instead of racing the first.
        //
        // Every resource here is held in a single-valued field, so a second `run()` overwrote the first's
        // camera, codec, socket and thread references — and `onDestroy` then released only the second set,
        // leaking the first. Worse, opening the camera again evicts the first client, whose
        // `onDisconnected` runs `camera = null` and so erases the reference to the *live* second camera:
        // the sensor stayed on, the indicator stayed lit, and the UI said the webcam had stopped.
        //
        // Tapping the button twice is entirely normal, so this is a real path rather than a theoretical
        // one, and refusing is both simpler and safer than trying to hand over.
        if (running) {
            Log.i(TAG, "already streaming; ignoring a duplicate start")
            return START_NOT_STICKY
        }

        live = true

        // The `camera` type is declared in the manifest; on Android 14+ this throws if the type is
        // missing or its permission is not held, so it is deliberately the first thing that happens.
        startForeground(NOTIF_ID, notification("Starting the camera…"))

        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            // Cannot be requested from a service — only an activity can ask — so this fails loudly and
            // names the fix rather than silently producing a black stream.
            fail("camera permission is not granted; open Orbit and allow it")
            return START_NOT_STICKY
        }

        val lens = intent?.getStringExtra(EXTRA_LENS) ?: "front"

        // START_NOT_STICKY: Android must not restart this by itself. A camera that switches itself on
        // after the process was killed is exactly the surprise a camera indicator exists to prevent.
        scope.launch {
            try {
                run(lens)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Throwable) {
                Log.e(TAG, "webcam failed: ${e.message}", e)
                fail(e.message ?: "unknown error")
            }
        }
        return START_NOT_STICKY
    }

    /**
     * Give back anything acquired so far and say why.
     *
     * Used on the paths where teardown began while setup was still running. `onDestroy` has already been
     * and gone by then — it released nothing, because none of these fields were set yet — so releasing has
     * to happen here or not at all.
     */
    private fun releaseAndReturn(why: String) {
        Log.i(TAG, why)
        releaseAll()
    }

    private fun fail(why: String) {
        lastError = why
        updateNotification("Webcam failed: $why")
        scope.launch {
            delay(2_500)
            stopSelf()
        }
    }

    private suspend fun run(lens: String) {
        val client = OrbitClient(applicationContext)

        // Remembered address first, exactly as mirroring does and for the same reason: waiting on a
        // broadcast means sitting idle for most of an announce interval, and the paired laptop's address
        // is already known from the control link.
        val found = client.lastKnownPeer()?.also {
            Log.i(TAG, "using the remembered laptop address ${it.second.hostAddress}")
        } ?: run {
            updateNotification("Looking for the laptop…")
            client.awaitAnnouncement(timeoutMs = 30_000)
        }
        if (found == null) {
            fail("no laptop found")
            return
        }
        val (peer, addr) = found

        val mgr = getSystemService(Context.CAMERA_SERVICE) as CameraManager
        val camId = pickCamera(mgr, lens) ?: run {
            fail("no $lens camera on this device")
            return
        }
        val chosen = pickSize(mgr, camId)
        // Rounded to even *before* announcing, not after. The encoder needs even dimensions (H.264 chroma
        // is subsampled 2x2), and the laptop pins whatever it is told into a hard caps filter with no
        // scaler — so announcing an odd size and encoding an even one is a one-pixel disagreement that
        // dies as `not-negotiated`, with nothing in the message about size. Mirroring rounds first for the
        // same reason.
        val size = Size(chosen.width and -2, chosen.height and -2)
        val rotation = uprightRotation(mgr, camId)
        Log.i(
            TAG,
            "using camera $camId at ${size.width}x${size.height}, laptop should rotate $rotation°"
        )

        if (stopping) return releaseAndReturn("stopped before the stream opened")

        val link = OrbitBulk.open(client, peer, addr, "webcam", size.width, size.height, FPS, rotation = rotation)
        if (link == null) {
            fail("the laptop refused the stream")
            return
        }
        bulk = link
        // Checked again: `OrbitBulk.open` blocks for up to eight seconds on the connect alone, which is
        // ample time for a Stop to arrive.
        if (stopping) return releaseAndReturn("stopped while the stream was opening")

        val enc = startEncoder(size)
        val inputSurface = enc.createInputSurface().also { surface = it }
        enc.start()
        codec = enc

        val thread = HandlerThread("orbit-camera").apply { start() }
        camThread = thread
        val handler = Handler(thread.looper)

        // The last gate before the camera is actually opened. Past this point the callbacks take over and
        // they carry their own `stopping` checks.
        if (stopping) return releaseAndReturn("stopped before the camera was opened")
        openCamera(mgr, camId, inputSurface, handler)

        running = true
        lastError = null
        updateNotification("Camera to ${peer.deviceName} · ${size.width}x${size.height}")
        scope.launch { drain(enc, link) }
    }

    /**
     * Degrees the laptop must rotate the frames clockwise for the picture to be upright.
     *
     * Two facts combine. `SENSOR_ORIENTATION` is how far the sensor's output is turned relative to the
     * device's natural orientation — fixed per camera, and typically 270 for a front sensor. The display
     * rotation is how the user is holding the phone right now. Frames go from the sensor straight into the
     * encoder with nothing rotating them, so the total is what the far end has to undo.
     *
     * The signs differ by facing: a front sensor is mirrored relative to a back one, so the device
     * rotation adds rather than subtracts. This is the same arithmetic the platform documents for
     * orienting a camera preview.
     */
    private fun uprightRotation(mgr: CameraManager, camId: String): Int {
        val sensor = runCatching {
            mgr.getCameraCharacteristics(camId).get(CameraCharacteristics.SENSOR_ORIENTATION)
        }.getOrNull() ?: 0
        val facingFront = runCatching {
            mgr.getCameraCharacteristics(camId)
                .get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_FRONT
        }.getOrDefault(true)
        val deviceDeg = when (runCatching { display?.rotation }.getOrNull() ?: Surface.ROTATION_0) {
            Surface.ROTATION_90 -> 90
            Surface.ROTATION_180 -> 180
            Surface.ROTATION_270 -> 270
            else -> 0
        }
        // The front case needs the mirror compensation, and leaving it out is a 180-degree error rather
        // than a subtle one — verified on the real device: `(sensor + device)` gave 270 and produced an
        // upside-down picture; the value below gives 90 and produces an upright one.
        //
        // This is the arithmetic the platform documents for orienting a camera preview: a front sensor's
        // output is mirrored relative to a back one, so the sum has to be reflected rather than used
        // directly.
        val total = if (facingFront) {
            (360 - (sensor + deviceDeg) % 360) % 360
        } else {
            (sensor - deviceDeg + 360) % 360
        }
        Log.i(TAG, "sensor=$sensor° device=$deviceDeg° front=$facingFront -> rotate $total°")
        return total
    }

    /** The first camera facing the requested way, or null. */
    private fun pickCamera(mgr: CameraManager, lens: String): String? {
        val want = if (lens == "back") CameraCharacteristics.LENS_FACING_BACK
        else CameraCharacteristics.LENS_FACING_FRONT
        return runCatching {
            mgr.cameraIdList.firstOrNull { id ->
                mgr.getCameraCharacteristics(id)
                    .get(CameraCharacteristics.LENS_FACING) == want
            }
        }.getOrNull()
    }

    /**
     * The supported size closest to [TARGET], by pixel count.
     *
     * Asking for a size the camera does not offer makes `createCaptureSession` fail with a complaint
     * about the surface, which reads as a bug in the encoder rather than a wrong resolution — so the
     * choice is made from the device's own list.
     */
    private fun pickSize(mgr: CameraManager, camId: String): Size {
        val sizes = runCatching {
            mgr.getCameraCharacteristics(camId)
                .get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
                // The encoder consumes an opaque surface, so the private format is the one whose sizes
                // apply — not JPEG's, which is usually a longer list including stills-only resolutions.
                ?.getOutputSizes(ImageFormat.PRIVATE)
                ?.toList()
        }.getOrNull().orEmpty()
        if (sizes.isEmpty()) return TARGET
        val want = TARGET.width.toLong() * TARGET.height
        return sizes.minByOrNull { s ->
            kotlin.math.abs(s.width.toLong() * s.height - want)
        } ?: TARGET
    }

    private fun startEncoder(size: Size): MediaCodec {
        // Even dimensions: H.264 chroma is subsampled 2x2, so an odd dimension is not representable and
        // encoders either fail outright or shear the image. Camera sizes are almost always even already;
        // this costs nothing and removes a device-specific failure mode.
        val w = size.width and -2
        val h = size.height and -2
        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface,
            )
            setInteger(MediaFormat.KEY_BIT_RATE, BITRATE)
            setInteger(MediaFormat.KEY_FRAME_RATE, FPS)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, I_FRAME_INTERVAL_S)
            // Baseline, as with mirroring: no B-frames means no reordering delay, which matters more than
            // compression ratio when someone is talking on camera.
            setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline)
            if (Build.VERSION.SDK_INT >= 30) {
                setInteger(MediaFormat.KEY_LATENCY, 1)
            }
        }
        val enc = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        enc.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        return enc
    }

    private fun openCamera(
        mgr: CameraManager,
        camId: String,
        target: Surface,
        handler: Handler,
    ) {
        mgr.openCamera(camId, object : CameraDevice.StateCallback() {
            override fun onOpened(device: CameraDevice) {
                // `openCamera` returns immediately and this lands hundreds of milliseconds later, so the
                // service may already be gone — in which case `onDestroy` saw a null `camera` and closed
                // nothing. Closing it here is the only remaining chance; otherwise the sensor stays open
                // for the life of the process.
                if (stopping) {
                    Log.i(TAG, "camera opened after teardown began; closing it again")
                    runCatching { device.close() }
                    return
                }
                camera = device
                startSession(device, target, handler)
            }

            override fun onDisconnected(device: CameraDevice) {
                // Another app took the camera, or it was unplugged. Normal, not an error.
                Log.i(TAG, "camera disconnected")
                device.close()
                camera = null
                stopSelf()
            }

            override fun onError(device: CameraDevice, error: Int) {
                Log.e(TAG, "camera error $error")
                device.close()
                camera = null
                fail("camera error $error")
            }
        }, handler)
    }

    private fun startSession(device: CameraDevice, target: Surface, handler: Handler) {
        val cb = object : CameraCaptureSession.StateCallback() {
            override fun onConfigured(configured: CameraCaptureSession) {
                if (stopping) {
                    Log.i(TAG, "capture session configured after teardown began; closing it")
                    runCatching { configured.close() }
                    runCatching { device.close() }
                    return
                }
                session = configured
                // Inside the `runCatching` below, not outside it. `createCaptureRequest` throws
                // `IllegalStateException` if the device was closed between configuration and this
                // callback — reachable when teardown runs on the main thread while this is already queued
                // on the camera thread. An uncaught throw on a bare HandlerThread reaches the default
                // handler and kills the whole process, which would also drop OrbitService's control link,
                // notifications and clipboard. The mirroring service has a note about exactly this.
                runCatching {
                    val req = device.createCaptureRequest(CameraDevice.TEMPLATE_RECORD).apply {
                        addTarget(target)
                    // A fixed frame-rate range, so the sensor does not drop to 15 fps in dim light and
                    // make the stream look broken. TEMPLATE_RECORD already implies continuous autofocus.
                        set(
                            CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE,
                            android.util.Range(FPS, FPS),
                        )
                    }.build()
                    // Repeating, not a single capture: this is a stream.
                    configured.setRepeatingRequest(req, null, handler)
                }.onFailure {
                    Log.e(TAG, "could not start streaming: ${it.message}")
                    fail("camera would not start streaming")
                }
            }

            override fun onConfigureFailed(configured: CameraCaptureSession) {
                Log.e(TAG, "capture session configuration failed")
                fail("the camera refused this resolution")
            }
        }

        runCatching {
            if (Build.VERSION.SDK_INT >= 28) {
                device.createCaptureSession(
                    SessionConfiguration(
                        SessionConfiguration.SESSION_REGULAR,
                        listOf(OutputConfiguration(target)),
                        { it.run() },
                        cb,
                    )
                )
            } else {
                @Suppress("DEPRECATION")
                device.createCaptureSession(listOf(target), cb, handler)
            }
        }.onFailure {
            Log.e(TAG, "createCaptureSession threw: ${it.message}")
            fail("could not open a capture session")
        }
    }

    /**
     * Move encoded access units onto the wire.
     *
     * Identical in shape to mirroring's drain, including forwarding the codec-config buffer as an ordinary
     * frame: the laptop runs the bytes through `h264parse`, which needs SPS and PPS in-band.
     *
     * The keep-alive matters less here than for mirroring — a camera always produces frames, even pointed
     * at a wall — but it is kept, because a camera that has been covered or has failed silently looks
     * exactly like a static screen.
     */
    private suspend fun drain(enc: MediaCodec, link: OrbitBulk) {
        val info = MediaCodec.BufferInfo()
        var frames = 0L
        var lastKeepAlive = System.currentTimeMillis()
        try {
            while (scope.isActive && link.isAlive) {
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
                    if (System.currentTimeMillis() - lastKeepAlive > 5_000) {
                        if (!link.keepAlive()) break
                        lastKeepAlive = System.currentTimeMillis()
                    }
                }
            }
        } catch (e: Exception) {
            Log.d(TAG, "drain ended: ${e.message}")
        }
        Log.i(TAG, "webcam ended after $frames frames")
        stopSelf()
    }

    override fun onDestroy() {
        // `stopping` before anything else, so a setup coroutine or a camera callback still in flight sees
        // it and gives back what it acquires instead of leaking it.
        stopping = true
        running = false
        live = false
        releaseAll()
        Log.i(TAG, "webcam service stopped")
        super.onDestroy()
    }

    /**
     * Release everything, in the order the framework requires, exactly once per resource.
     *
     * The scope is cancelled *first*, matching [OrbitMirrorService]. `drain` has no suspension points, so
     * cancellation cannot interrupt it mid-call — it is only noticed at the `scope.isActive` test at the top
     * of the loop. Releasing the codec before cancelling therefore guaranteed the loop was still inside
     * `dequeueOutputBuffer` when the codec died, and would then call `getOutputBuffer` on a released codec.
     * That is an `IllegalStateException` at best; on devices where `release()` races the native codec thread
     * it is a segfault that takes the process down.
     *
     * Then: stop the repeating request, close the session, close the device, and only then the encoder.
     * Closing the camera while its session is still active leaves the sensor held on some devices, with the
     * indicator lit and nothing using it.
     */
    private fun releaseAll() {
        scope.cancel()
        runCatching { session?.stopRepeating() }
        runCatching { session?.close() }
        session = null
        runCatching { camera?.close() }
        camera = null
        runCatching { codec?.stop() }
        runCatching { codec?.release() }
        codec = null
        runCatching { surface?.release() }
        surface = null
        runCatching { bulk?.close() }
        bulk = null
        camThread?.quitSafely()
        camThread = null
    }

    private fun createChannel() {
        val ch = NotificationChannel(
            CHANNEL, "Orbit webcam", NotificationManager.IMPORTANCE_LOW
        )
        ch.setShowBadge(false)
        getSystemService(NotificationManager::class.java).createNotificationChannel(ch)
    }

    private fun notification(text: String): Notification {
        val stop = PendingIntent.getForegroundService(
            this,
            NOTIF_ID,
            Intent(this, OrbitWebcamService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(this, CHANNEL)
            .setContentTitle("Orbit — camera in use")
            .setContentText(text)
            .setSmallIcon(android.R.drawable.ic_menu_camera)
            .setOngoing(true)
            // A stop button on the notification, because a live camera must be switchable off from
            // wherever the user notices it, without hunting for the app.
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

    private fun updateNotification(text: String) {
        runCatching {
            getSystemService(NotificationManager::class.java).notify(NOTIF_ID, notification(text))
        }
    }
}
