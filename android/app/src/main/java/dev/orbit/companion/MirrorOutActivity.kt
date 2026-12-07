package dev.orbit.companion

import android.app.Activity
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.StateListDrawable
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import androidx.annotation.RequiresApi
import android.util.DisplayMetrics
import android.util.Log
import android.view.Gravity
import android.view.InputDevice
import android.view.Surface
import android.view.SurfaceHolder
import android.view.MotionEvent
import android.view.SurfaceView
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import java.nio.ByteBuffer
import java.util.Locale
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/**
 * The laptop's screen, shown here. The receive half of `mirror-out`.
 *
 * ## Why an Activity and not a service
 *
 * The other three streams are services because they have a source that must keep producing while
 * the user is elsewhere. This one has a *destination* — a Surface — and a Surface only exists
 * while a window is visible. A service holding a decoder with nowhere to render would burn the
 * radio and the laptop's encoder to produce pixels nobody can see, so the stream deliberately
 * lives and dies with this screen: opened in `onResume`, torn down in `onPause`.
 *
 * That does mean leaving the app and coming back costs a new TLS handshake and a new pipeline on
 * the laptop, about a second. The alternative — keeping the socket open across a pause — would
 * mean either buffering frames that cannot be decoded (pure latency, see below) or reading and
 * discarding them, which is the same cost with the laptop still encoding. Stopping is honest.
 *
 * ## Aspect ratio: letterboxed, not stretched
 *
 * The laptop is landscape and this phone is portrait, so the picture cannot fill the screen
 * without lying about the geometry. This **letterboxes**: the SurfaceView is laid out at the
 * decoded frame's aspect ratio inside a black parent, so a 16:9 desktop on a 9:20 panel occupies
 * a band across the middle with black above and below. Stretching to fill would make circles into
 * ovals and text unreadable, and the laptop side already learned that lesson the hard way — see
 * the note in `daemon/src/stream/pipeline.rs::mirror_out` about a desktop squeezed into an
 * unreadable column by a caps filter that pinned both axes.
 *
 * The consequence, stated plainly rather than hidden: held portrait, the laptop's screen is small.
 * Turning the phone sideways fills it, and because rotation does not restart anything here (see
 * `android:configChanges` in the manifest) that is a smooth transition rather than a black gap.
 *
 * ## What size we ask the laptop for
 *
 * With no `target`, the daemon *creates* a virtual monitor at the size requested here — the
 * phone-as-second-monitor case. It is asked for in **landscape** with the phone's own pixel counts
 * swapped, so a 720x1600 panel asks for 1600x720: a desktop laid out in portrait is a bad desktop
 * (docks, dialogs and window management all assume landscape), and this way the image is
 * pixel-exact when the phone is turned sideways and letterboxed when it is not. Pass
 * [EXTRA_TARGET] with a connector name such as `eDP-1` to mirror an existing screen instead, in
 * which case the daemon encodes it at its native size and the size asked for here is ignored —
 * which is fine, because the decoder takes its real dimensions from the stream's SPS regardless.
 *
 * ## A mouse paired to the phone
 *
 * Handled as its own kind of input rather than as a strange finger, because Android delivers almost
 * none of it through the touch listener this screen was built around: no plain movement, no wheel,
 * and every button flattened into the left one. See [onMouse] for the diagnosis and
 * [updatePointerCapture] for the one consequence a user can see.
 */
class MirrorOutActivity : Activity(), SurfaceHolder.Callback {

    companion object {
        private const val TAG = "OrbitMirrorOut"

        // evdev button codes, the same ones the trackpad screen sends. The laptop's injector takes these
        // straight through, so they are not ours to renumber.
        private const val BTN_LEFT = 0x110
        private const val BTN_RIGHT = 0x111
        private const val BTN_MIDDLE = 0x112

        /**
         * How often coalesced mouse motion is flushed, at most.
         *
         * A Bluetooth HID mouse reports at 100-125 Hz and a wired one can reach 1000, against the
         * laptop's ceiling of 500 events/s (`MAX_EVENTS_PER_SEC`) — past which the daemon does not
         * slow down, it *drops*, so a fast mouse would arrive as jitter rather than as lag. Summing
         * the deltas between flushes loses nothing, because relative motion is additive: one 16 ms
         * packet moves the laptop's pointer exactly as far as the samples it replaces. Same constant
         * and same argument as `TrackpadActivity.MOTION_INTERVAL_MS`.
         */
        private const val MOUSE_MOTION_INTERVAL_MS = 16L

        /** Side of the joystick, in dp. Big enough for a thumb, small enough to spare the picture. */
        private const val STICK_DP = 96f

        /**
         * View pixels of pointer travel per tick at full deflection, before [mouseGain].
         *
         * 14 at 16 ms is about 875 view px/s, which crosses a phone-width mirror in roughly a second.
         * Gain then scales it into laptop pixels, so the *apparent* speed is the same whatever the
         * laptop's resolution — which is the whole reason this is expressed in view pixels.
         */
        private const val STICK_PX_PER_TICK = 14.0

        /**
         * Wheel notches per tick at full deflection.
         *
         * 0.35 at 16 ms is about 22 notches a second, close to a firm flick of a real wheel held down.
         * Fractions accumulate rather than round away — see [onStick].
         */
        private const val STICK_NOTCHES_PER_TICK = 0.35f

        /** View pixels of pan per tick at full deflection. Slower than the pointer: framing is aimed. */
        private const val STICK_PAN_PX_PER_TICK = 9f

        /**
         * Deepest zoom. 4× turns a 1920-wide laptop into 480 px of visible width on the phone, which is
         * about where a picture stops being a view of a desktop and starts being a magnifier.
         */
        private const val ZOOM_MAX = 4f

        /** One press of + or −. 1.5 reaches 4× in three presses and is coarse enough to feel decisive. */
        private const val ZOOM_STEP = 1.5f

        // ── The chrome ──────────────────────────────────────────────────────────
        //
        // Colours rather than a theme lookup, because this activity has no Compose tree and no styled
        // context to ask: it is a SurfaceView on black, built in code. The palette is the same one the
        // rest of the app uses, so the mirror view does not look like a different application.

        /** Margin from the screen edge, and the gap between the bar and the stick. One value, so they line up. */
        private const val CHROME_MARGIN_DP = 12f

        /** Corner of a cell. Softer than the bar's, so a cell reads as being *in* the bar. */
        private const val CELL_RADIUS_DP = 8f

        /** Opacity at rest, and the whisper it settles to after [CHROME_IDLE_MS]. See [nudgeChrome]. */
        private const val CHROME_ALPHA = 0.92f
        private const val CHROME_ALPHA_IDLE = 0.30f

        /**
         * How long the chrome stays up after the last interaction.
         *
         * Long enough to press a second control without the first fading under your thumb — pressing
         * zoom three times is one interaction, not three — and short enough that a picture left alone
         * is a picture.
         */
        private const val CHROME_IDLE_MS = 4_000L

        /**
         * The bar's plate: dark and translucent, not opaque.
         *
         * The Deck gets away with no fill at all because it sits in a popup that already has one. Here
         * the background is arbitrary video, where a hairline edge and white text are both invisible
         * over anything bright. This is the minimum that makes the edge readable everywhere.
         */
        private val CHROME_FILL = Color.argb(150, 14, 14, 18)

        /** The hairline. A fifth opacity, which is the only thing separating the bar from the picture. */
        private val CHROME_EDGE = Color.argb(56, 255, 255, 255)

        private val CHROME_FG = Color.argb(236, 255, 255, 255)

        /** For a reading rather than a control: present, not competing with what it annotates. */
        private val CHROME_DIM_FG = Color.argb(160, 255, 255, 255)

        /** The one Orbit accent, dark-surface variant — the same violet as `ui/Theme.kt` and the panel. */
        private val CHROME_ACCENT = Color.argb(255, 0xA7, 0x8B, 0xFA)
        private val CHROME_ON_ACCENT = Color.argb(255, 0x17, 0x15, 0x1B)

        /**
         * End's red.
         *
         * Deliberately not the accent, for the reason the extension's status lights are not accent
         * either: the accent means "this is on", which is a statement about state. End is not a state,
         * and the one control that stops a live capture should not look like a mode that happens to be
         * switched off.
         */
        private val CHROME_END = Color.argb(255, 0xFF, 0x8B, 0x8B)

        /**
         * A connector name (`eDP-1`, `HDMI-1`) to mirror that screen, or absent for a new virtual
         * monitor. Not offered in the UI because the phone has no list of the laptop's connectors
         * — the capability manifest has one, but it is not persisted here — so a text box would be
         * a guessing game. The daemon refuses an unknown name with the real list in its journal.
         */
        const val EXTRA_TARGET = "target"

        /** Matches the laptop's `key-int-max=60`, which assumes 30 fps. */
        private const val FPS = 30

        /**
         * How long to wait for a decoder input buffer before giving up on a frame.
         *
         * Bounded rather than -1 on purpose. An infinite wait would park this thread inside the
         * codec with the socket unread, so the kernel receive buffer would fill, the laptop would
         * block on its write, and the stream would end up seconds behind with no way back. A
         * dropped frame costs one glitch until the next IDR, two seconds at worst.
         */
        private const val INPUT_TIMEOUT_US = 10_000L

        /**
         * How long teardown waits for the decode thread to finish.
         *
         * Exists to honour the `surfaceDestroyed` contract — the renderer must have stopped before
         * that call returns — without being able to hang the main thread if the thread is wedged.
         * The wait is normally microseconds: closing the socket unblocks the read immediately.
         */
        private const val TEARDOWN_WAIT_MS = 400L

        // H.264 NAL types this code has to tell apart. Everything else — SEI, access-unit
        // delimiters, filler — is held back and prepended to the next picture.
        private const val NAL_SLICE = 1
        private const val NAL_IDR = 5
        private const val NAL_SPS = 7
        private const val NAL_PPS = 8

        /**
         * A ceiling on the non-picture units held back waiting for a picture.
         *
         * Generous: an SEI is tens of bytes. It exists only so that a stream which somehow stops
         * producing pictures cannot grow this list until the process is killed, which would look
         * like a memory leak rather than like a stream that stopped sending pictures.
         */
        private const val MAX_PREFIX_BYTES = 64 * 1024

        /** Spelled out once, because `0.toByte()` four times per comparison reads as noise. */
        private const val Z: Byte = 0
    }

    /**
     * One attempt at a stream, and everything that attempt owns.
     *
     * Bundled into an object rather than held in activity fields so that a restart cannot be
     * confused with the thing it replaced. A single `stopping` field on the activity would be set
     * true by `onPause` and then false again by the next `onResume`, at which point a setup
     * coroutine from the *previous* session — still blocked in a socket connect, which no
     * cancellation can interrupt — would see `stopping == false`, decide it was still wanted, and
     * open a second decoder against the new session's Surface. Per-session state makes that
     * impossible: the old session's flag stays true forever.
     */
    private class Session(val target: String) {
        /**
         * Set the moment teardown begins, and checked at every point that acquires something.
         *
         * `scope.cancel()` is not sufficient and this is the same trap [OrbitWebcamService]
         * documents: cancellation is only observed at suspension points, and the setup path here
         * has none that matter — `lastKnownPeer`, `OrbitBulk.open` (up to eight seconds on the
         * connect alone) and `createDecoderByType` all block. Without this flag a stream opened
         * after the activity was gone, with nothing left to close it.
         */
        @Volatile var stopping = false

        @Volatile var bulk: OrbitBulk? = null

        val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

        /** Counted down when the decode coroutine has finished and released the codec. */
        val finished = CountDownLatch(1)
    }

    private lateinit var root: FrameLayout
    private lateinit var stick: MirrorStick

    // ── Floating trackpad and keyboard (2026-09-28) ──────────────────────────────
    //
    // *"it needs to have floating trackpad and or keyboard."* Both float over the picture, both are
    // opened from the small column above the stick, and both reuse `TrackpadPad` rather than
    // rebuilding its rules here — the double-tap drag, the Hold latch, the scroll strip and the
    // critical-path key sends are the parts that took longest to get right, and the mirror already
    // sends on the same `input` plugin, so nothing new goes on the wire.
    private lateinit var pad: TrackpadPad
    private lateinit var padFloat: LinearLayout
    private lateinit var keysFloat: LinearLayout
    private lateinit var keysEntry: android.widget.EditText
    private lateinit var tools: LinearLayout
    private lateinit var padToggle: TextView
    private lateinit var keysToggle: TextView

    /**
     * The control cluster: one bar of cells, with the joystick beside it.
     *
     * Held as fields because three things reach in after it is built — the zoom state, the mode label
     * and the idle fade. The bar itself is a field only for the fade, which animates it as one thing;
     * that is the point of it being one thing.
     */
    private lateinit var chrome: LinearLayout
    private lateinit var zoomIn: TextView
    private lateinit var zoomOut: TextView
    private lateinit var zoomLevel: TextView

    private var chromeDim = false
    private var chromeLastNudge = 0L

    /**
     * Magnification of the mirrored picture, 1× meaning "the whole laptop screen, letterboxed to fit".
     *
     * Applied as a **view transform** (`scaleX`/`scaleY` plus a translation) rather than by changing the
     * letterbox layout, and that choice carries the whole feature: Android inverts a view's transform
     * when it dispatches touches to it, so `ev.getX()` inside the listener stays in the *untransformed*
     * view's coordinate space. Which means `sx()`/`sy()` — the view-pixels-to-stream-pixels mapping the
     * whole input path depends on — needed no change at all. Doing it by resizing the view would have
     * made every one of those mappings wrong in a way that only shows up as clicks landing somewhere
     * else.
     */
    private var zoom = 1f
    private var panX = 0f
    private var panY = 0f
    /** Sub-notch scroll travel from the joystick. See [onStick]. */
    private var stickScrollAccum = 0f
    private var stickScrollAccumH = 0f
    private lateinit var video: SurfaceView
    private lateinit var status: TextView

    /**
     * The Surface to decode into, or null when there is none.
     *
     * Written on the main thread by the SurfaceHolder callbacks and read on the decode thread, so
     * `@Volatile` is load-bearing: without it the decode thread can keep reading a cached null
     * long after the surface exists, and the screen stays black with frames arriving normally.
     */
    @Volatile private var surface: Surface? = null

    @Volatile private var session: Session? = null

    /** The decoded frame size, for the letterbox arithmetic. Zero until the decoder reports it. */
    @Volatile private var videoW = 0
    @Volatile private var videoH = 0

    /**
     * Forward a touch to the laptop as a virtual touchscreen event.
     *
     * The laptop's input plugin already speaks `touch` with slots and down/motion/up, and the portal's
     * `NotifyTouchDown` takes coordinates in the *stream's* pixel space — which is exactly the decoded
     * frame size this view is laid out against. So the mapping is a scale, with no letterbox correction
     * needed: the SurfaceView is sized to the frame's aspect, so every point inside it is on the laptop's
     * screen. That is the reason the letterbox was done by resizing the view rather than by drawing bars
     * inside a full-bleed one.
     *
     * Multi-touch is passed through by slot, because the laptop side is a real touchscreen device and a
     * two-finger scroll is worth having. A touch is *not* translated into a mouse click: the laptop has a
     * touch interface available, and pretending a finger is a pointer loses the distinction that makes
     * gestures work.
     *
     * Returns true always, so the view keeps receiving the rest of the gesture. Returning false on the
     * initial DOWN would silently drop every subsequent MOVE and UP.
     */
    /**
     * How a finger on this screen reaches the laptop.
     *
     * Two modes exist because one is not enough, and the reason is what the laptop does with each. TOUCH
     * injects a virtual touchscreen, which only apps that *handle touch* respond to — Electron and GTK
     * apps do, so a chat window scrolls and taps beautifully, while a native toolkit that only ever
     * expected a mouse ignores the whole gesture. That is the difference between "works fine on the Claude
     * chat but the other screen doesn't act so well": not lag or accuracy, but whether the app under the
     * finger speaks touch at all.
     *
     * POINTER warps the laptop's actual mouse to the tapped spot and clicks there. Every app understands a
     * mouse, so this one works everywhere, at the cost of feeling less direct — no multi-touch, and
     * scrolling is a two-finger gesture translated into wheel notches rather than the app's own kinetic
     * scroll.
     *
     * A mouse attached to the phone is deliberately *not* one of these choices. The switch exists
     * because a fingertip is genuinely ambiguous between a touch and a pointer; a mouse is not
     * ambiguous at all, so it drives the laptop's pointer under both TOUCH and POINTER. OFF still
     * silences it, because View only has to mean view only — see [onMouse].
     */
    private enum class Control {
        /** Virtual touchscreen. Direct and multi-touch, but only in apps that handle touch. */
        TOUCH,

        /** Absolute mouse warp plus buttons. Works in every app. */
        POINTER,

        /** Look, do not touch. */
        OFF,
    }

    private var control = Control.POINTER

    // Pointer-mode gesture state. Main thread only, like the touch path above it.
    private var ptrDown = false
    private var ptrScrolling = false
    private var ptrScrollRefY = 0f
    private var ptrScrollRefX = 0f
    private var ptrDownAtMs = 0L
    private var ptrDownX = 0f
    private var ptrDownY = 0f

    /** One wheel notch per this many view pixels of two-finger travel. */
    private val scrollNotchPx get() = 24f * resources.displayMetrics.density

    private fun onVideoTouch(ev: MotionEvent): Boolean {
        // Any touch on the picture wakes the chrome, and that is all it does here: the event carries on
        // to the laptop exactly as it would have. Nothing is swallowed to pay for the fade, which is the
        // whole constraint — see [nudgeChrome].
        if (ev.actionMasked == MotionEvent.ACTION_DOWN) nudgeChrome()
        // A mouse on the phone arrives here too and must not be read as a finger: Android delivers a
        // mouse *button* press as ACTION_DOWN/MOVE/UP with SOURCE_MOUSE, so without this the finger
        // path warped the laptop's pointer to wherever the phone's cursor happened to be and pressed
        // BTN_LEFT — whichever physical button had actually gone down. See [onMouse].
        if (isMouse(ev)) return onMouse(ev)
        if (control == Control.OFF) return true
        val w = videoW
        val h = videoH
        if (w <= 0 || h <= 0) return true
        val vw = video.width.toFloat()
        val vh = video.height.toFloat()
        if (vw <= 0f || vh <= 0f) return true

        // View pixels to stream pixels. Clamped, because a finger can slide a few pixels outside the
        // view's bounds during a drag and the portal rejects out-of-range coordinates outright — which
        // would abort the gesture rather than clip it.
        fun sx(x: Float) = ((x / vw) * w).toDouble().coerceIn(0.0, (w - 1).toDouble())
        fun sy(y: Float) = ((y / vh) * h).toDouble().coerceIn(0.0, (h - 1).toDouble())

        if (control == Control.POINTER) return pointerTouch(ev, ::sx, ::sy)

        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val i = ev.actionIndex
                sendTouch("down", ev.getPointerId(i), sx(ev.getX(i)), sy(ev.getY(i)))
            }
            MotionEvent.ACTION_MOVE -> {
                // Every pointer moves in one MOVE event, so all of them are reported.
                for (i in 0 until ev.pointerCount) {
                    sendTouch("motion", ev.getPointerId(i), sx(ev.getX(i)), sy(ev.getY(i)))
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
                val i = ev.actionIndex
                sendTouch("up", ev.getPointerId(i), null, null)
            }
            MotionEvent.ACTION_CANCEL -> {
                // A cancel means the gesture was taken away — by a system gesture, or the window losing
                // focus. Every pointer must be lifted, or the laptop is left with a finger held down on
                // its screen and no way to know otherwise.
                for (i in 0 until ev.pointerCount) {
                    sendTouch("up", ev.getPointerId(i), null, null)
                }
            }
        }
        return true
    }

    /**
     * Drives the laptop's real mouse from a finger.
     *
     * The button goes down on ACTION_DOWN rather than on release, so a press-and-drag selects text and
     * moves windows — the gesture people actually reach for, and the one a tap-then-click design cannot
     * express. The warp is sent *before* the press on the way down, because clicking at the pointer's
     * previous position is worse than not clicking at all.
     */
    private fun pointerTouch(ev: MotionEvent, sx: (Float) -> Double, sy: (Float) -> Double): Boolean {
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                ptrDownAtMs = ev.eventTime
                ptrDownX = ev.x; ptrDownY = ev.y
                sendPointerAbs(sx(ev.x), sy(ev.y))
                sendButton(BTN_LEFT, true)
                ptrDown = true
            }

            MotionEvent.ACTION_POINTER_DOWN -> {
                // A second finger means scroll, and a scroll with the button held would drag instead. The
                // press is undone rather than ignored: the laptop has already had it.
                if (ptrDown) { sendButton(BTN_LEFT, false); ptrDown = false }
                if (ev.pointerCount == 2) {
                    ptrScrolling = true
                    ptrScrollRefY = centroidY(ev)
                    ptrScrollRefX = centroidX(ev)
                }
            }

            MotionEvent.ACTION_MOVE -> {
                if (ptrScrolling && ev.pointerCount >= 2) {
                    val cy = centroidY(ev)
                    val cx = centroidX(ev)
                    // Vertical wins ties: mixed diagonal scrolling on a phone-sized surface reads as
                    // jitter, and every scrollable thing on a desktop scrolls vertically first.
                    val dy = cy - ptrScrollRefY
                    val dx = cx - ptrScrollRefX
                    if (kotlin.math.abs(dy) >= scrollNotchPx) {
                        val notches = (dy / scrollNotchPx).toInt()
                        // Negated: dragging the content down means scrolling up.
                        sendScroll(axis = 0, steps = -notches)
                        ptrScrollRefY += notches * scrollNotchPx
                    } else if (kotlin.math.abs(dx) >= scrollNotchPx) {
                        val notches = (dx / scrollNotchPx).toInt()
                        sendScroll(axis = 1, steps = -notches)
                        ptrScrollRefX += notches * scrollNotchPx
                    }
                } else if (ev.pointerCount == 1) {
                    sendPointerAbs(sx(ev.x), sy(ev.y))
                }
            }

            MotionEvent.ACTION_POINTER_UP -> {
                // Two fingers, briefly, that never travelled a notch: a right click, same as a desktop
                // trackpad. Checked here because both finger positions are still reported.
                val quick = ev.eventTime - ptrDownAtMs < 250L
                val still = kotlin.math.hypot(
                    (centroidX(ev) - ptrScrollRefX).toDouble(),
                    (centroidY(ev) - ptrScrollRefY).toDouble(),
                ) < scrollNotchPx
                if (ptrScrolling && quick && still) {
                    sendButton(BTN_RIGHT, true)
                    sendButton(BTN_RIGHT, false)
                }
                ptrScrolling = false
            }

            MotionEvent.ACTION_UP -> {
                if (ptrDown) { sendButton(BTN_LEFT, false); ptrDown = false }
                ptrScrolling = false
            }

            MotionEvent.ACTION_CANCEL -> {
                // Same reasoning as the touch path: a button left down on the laptop cannot be released
                // from here once this window is gone.
                if (ptrDown) { sendButton(BTN_LEFT, false); ptrDown = false }
                ptrScrolling = false
            }
        }
        return true
    }

    // ---- a mouse attached to the phone ---------------------------------------------------------

    /** Set once a real mouse has been seen, so the log line and the capture request happen once. */
    private var mouseSeen = false

    /** Whether Android has granted pointer capture right now — set from [onPointerCaptureChanged]. */
    private var mouseCaptured = false

    /** So the explanation below is offered once a session and not on every regain of focus. */
    private var captureExplained = false

    /**
     * The button mask as of the last mouse event, so presses and releases can be read as *edges*.
     *
     * Taken from `getButtonState()` rather than from ACTION_BUTTON_PRESS/RELEASE because the mask
     * rides on every mouse event — hover, captured motion, scroll and the touch-shaped ones alike —
     * so the edge is found whichever of the four listeners below delivered it. It is also
     * self-correcting: a sample lost to a full outbound buffer leaves the *next* one to notice the
     * difference, where a missed ACTION_BUTTON_RELEASE would leave the laptop's button held down
     * with nothing on this phone able to lift it.
     */
    private var mouseButtons = 0

    /** Last uncaptured pointer position, for differencing. NaN when there is no usable previous one. */
    private var mouseLastX = Float.NaN
    private var mouseLastY = Float.NaN

    /** Coalesced relative motion in laptop pixels, awaiting [flushMouseMotion]. */
    private var mouseDx = 0.0
    private var mouseDy = 0.0
    private var mouseFlushQueued = false

    /** Wheel travel not yet worth a whole notch. A high-resolution wheel reports fractions of one. */
    private var wheelAccumV = 0f
    private var wheelAccumH = 0f

    private fun isMouse(ev: MotionEvent) =
        ev.isFromSource(InputDevice.SOURCE_MOUSE) ||
            ev.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE)

    private val flushMouseMotion = Runnable {
        mouseFlushQueued = false
        val dx = mouseDx
        val dy = mouseDy
        mouseDx = 0.0
        mouseDy = 0.0
        if (dx == 0.0 && dy == 0.0) return@Runnable
        // `offer`, not `send`: this is the main thread, and a motion sample lost to a congested link
        // is invisible where a stalled UI thread would not be.
        OrbitBus.offer("input", buildJsonObject {
            put("op", "pointer"); put("mode", "relative"); put("dx", dx); put("dy", dy)
        })
    }

    private fun queueMouseMotion(dx: Double, dy: Double) {
        mouseDx += dx
        mouseDy += dy
        if (!mouseFlushQueued) {
            mouseFlushQueued = true
            video.postDelayed(flushMouseMotion, MOUSE_MOTION_INTERVAL_MS)
        }
    }

    /**
     * How many laptop pixels one pixel of mouse travel on this screen is worth, or null if the frame
     * size or the layout is not known yet.
     *
     * Deliberately not 1:1. The hand is being guided by the *mirrored picture*, so a movement across
     * a third of the picture should carry the laptop's pointer a third of the way across the laptop's
     * screen. At 1:1, an eDP-1 at 1920x1200 letterboxed onto a 720-wide panel would need 2.7x the
     * hand travel the picture implies, which reads as a heavy, badly-tracking pointer rather than as
     * a scale factor. Motion is dropped rather than sent unscaled while this is unknown, because a
     * burst at the wrong gain is worse than a moment of nothing.
     */
    /**
     * One tick of joystick deflection.
     *
     * `fx`/`fy` are −1..1 and already curved by the stick. Turning them into motion is the host's job
     * because only the host knows the frame scale: the same deflection has to cross a 1080p laptop and a
     * 4K one at the same apparent speed, and [mouseGain] is the factor that already answers that for the
     * physical-mouse path.
     *
     * Motion is queued, not sent: `queueMouseMotion` coalesces to one packet per frame, so a stick held
     * for ten seconds is ~600 packets rather than one per tick of whatever this view's frame rate is.
     */
    private fun onStick(fx: Float, fy: Float, mode: MirrorStick.Mode) {
        // Before the OFF check: the stick is being held, so the chrome is in use whether or not this
        // deflection is allowed to reach the laptop.
        nudgeChrome()
        if (control == Control.OFF) return
        when (mode) {
            MirrorStick.Mode.POINTER -> {
                val (gx, gy) = mouseGain() ?: return
                queueMouseMotion(fx * STICK_PX_PER_TICK * gx, fy * STICK_PX_PER_TICK * gy)
            }
            MirrorStick.Mode.PAN -> {
                // Moves the window onto the picture, not the pointer. Inverted, because pushing the
                // stick right should move the *view* right — which means sliding the picture left.
                panX -= fx * STICK_PAN_PX_PER_TICK
                panY -= fy * STICK_PAN_PX_PER_TICK
                applyZoom()
            }
            MirrorStick.Mode.SCROLL -> {
                // Accumulated, because a notch is the smallest thing the wheel can say and a gentle
                // deflection is worth a fraction of one per tick. Dropping the fraction instead would
                // make small deflections do nothing at all, which reads as a dead zone that is far
                // wider than the real one.
                stickScrollAccum += fy * STICK_NOTCHES_PER_TICK
                val whole = stickScrollAccum.toInt()
                if (whole != 0) {
                    stickScrollAccum -= whole
                    // Negated to match the two-finger gesture: pushing up scrolls the content up, which
                    // is the direction the existing path already chose.
                    sendScroll(axis = 0, steps = -whole)
                }
                // Horizontal too, so a wide table can be reached. Same accumulator rule.
                stickScrollAccumH += fx * STICK_NOTCHES_PER_TICK
                val wholeH = stickScrollAccumH.toInt()
                if (wholeH != 0) {
                    stickScrollAccumH -= wholeH
                    sendScroll(axis = 1, steps = -wholeH)
                }
            }
        }
    }

    /**
     * Push [zoom]/[panX]/[panY] onto the view, clamping the pan so the picture cannot be dragged off.
     *
     * The clamp is the part worth stating: with the pivot at the centre, a view scaled by `z` overhangs
     * its layout box by `w*(z-1)/2` on each side, and that is exactly how far it may be translated before
     * black appears at an edge. At 1× the range is zero, so pan is pinned to centre without needing a
     * special case.
     */
    private fun applyZoom() {
        val w = video.width.toFloat()
        val h = video.height.toFloat()
        val maxX = (w * (zoom - 1f)) / 2f
        val maxY = (h * (zoom - 1f)) / 2f
        panX = panX.coerceIn(-maxX, maxX)
        panY = panY.coerceIn(-maxY, maxY)
        video.pivotX = w / 2f
        video.pivotY = h / 2f
        video.scaleX = zoom
        video.scaleY = zoom
        video.translationX = panX
        video.translationY = panY

        // Pan is only a mode while there is something to pan. See [MirrorStick.modes].
        stick.modes = if (zoom > 1.001f) {
            listOf(MirrorStick.Mode.POINTER, MirrorStick.Mode.SCROLL, MirrorStick.Mode.PAN)
        } else {
            listOf(MirrorStick.Mode.POINTER, MirrorStick.Mode.SCROLL)
        }
        setCellEnabled(zoomOut, zoom > 1.001f)
        setCellEnabled(zoomIn, zoom < ZOOM_MAX - 0.001f)
        // The reading is the third part of the zoom control, and the reason the old pair of buttons
        // needed rebuilding rather than only moving: two steppers with nothing between them cannot say
        // how deep you already are, so the only way to find out was to press one and watch.
        zoomLevel.text = String.format(Locale.US, "%.1f×", zoom)
    }

    /**
     * Step the zoom, keeping the centre of the visible region where it was.
     *
     * Without the pan rescale the picture appears to lurch as it grows: the translation that framed one
     * corner at 2× frames a different part of the picture at 3×. Scaling the pan by the same factor keeps
     * whatever you were looking at in the middle, which is what makes stepped zoom usable at all.
     */
    private fun stepZoom(factor: Float) {
        val next = (zoom * factor).coerceIn(1f, ZOOM_MAX)
        if (next == zoom) return
        val ratio = next / zoom
        panX *= ratio
        panY *= ratio
        zoom = next
        if (zoom <= 1.001f) {
            // Snapped rather than left near-centre, so returning to 1× is exactly the original framing
            // and not one pixel off it.
            panX = 0f
            panY = 0f
        }
        applyZoom()
    }

    private fun mouseGain(): Pair<Double, Double>? {
        val w = videoW
        val h = videoH
        if (w <= 0 || h <= 0) return null
        val vw = video.width.toFloat()
        val vh = video.height.toFloat()
        if (vw <= 0f || vh <= 0f) return null
        return Pair(w / vw.toDouble(), h / vh.toDouble())
    }

    /**
     * Everything a physical mouse on the phone does, in one place.
     *
     * ## What was actually wrong
     *
     * Diagnosed from what Android delivers rather than from what the touch path expected. All four
     * were live at once, which is why "the bluetooth mouse doesn't work well" was the honest
     * description:
     *
     * 1. **Plain movement never arrived at all.** A mouse with no button held produces
     *    ACTION_HOVER_MOVE, and hover events are dispatched to `onHoverEvent`/`OnHoverListener` —
     *    never to the `OnTouchListener` this screen was built around. So the laptop's pointer did not
     *    move until a button went down, and then jumped to wherever the phone's cursor had got to.
     * 2. **Every button was the left button.** A press *does* arrive as ACTION_DOWN with
     *    SOURCE_MOUSE, and `pointerTouch` sends BTN_LEFT unconditionally without consulting
     *    `getButtonState()`. Right-click and middle-click on the phone's mouse both left-clicked on
     *    the laptop, so there was no way to open a context menu at all.
     * 3. **The wheel did nothing.** ACTION_SCROLL with AXIS_VSCROLL is delivered to
     *    `onGenericMotionEvent`, which nothing here overrode.
     * 4. **In TOUCH mode a click became a fingertip**, so the laptop was handed a virtual touchscreen
     *    tap from a device that is unambiguously a mouse — losing the right button and the wheel for
     *    no gain, and doing nothing whatever in an app that ignores touch.
     *
     * ## What it does instead
     *
     * Relative motion, not absolute, and that is the substantive change rather than a preference.
     * Warping to the phone's cursor position confines the laptop's pointer to the mirrored picture
     * and stops dead at the panel's edge; and under pointer capture there is no phone cursor left to
     * follow. Relative deltas scaled into picture space ([mouseGain]) behave like a mouse plugged
     * into the laptop itself.
     *
     * Handled *orthogonally to [Control]*, for the reason that enum's own note gives, so a mouse
     * works in TOUCH mode as well as POINTER. `OFF` silences it.
     */
    private fun onMouse(ev: MotionEvent): Boolean {
        if (!mouseSeen) {
            mouseSeen = true
            // Logged once, and worth logging: "the mouse does nothing" and "the mouse is not reaching
            // this activity" look identical from the outside, and this is the line that separates them.
            Log.i(
                TAG,
                "a physical mouse is driving the laptop: ${ev.device?.name} " +
                    "(source 0x${Integer.toHexString(ev.source)})"
            )
            updatePointerCapture()
        }

        if (control == Control.OFF) {
            // Through the mask rather than by resetting it, so a button that was held when the mode
            // changed is *released* on the laptop instead of stranded there.
            applyMouseButtons(0)
            return true
        }

        when (ev.actionMasked) {
            MotionEvent.ACTION_SCROLL -> {
                // The laptop honours the step count exactly and linearly — measured 1/5/10 steps
                // producing 105.3/526.3/1052.6 px in a GTK ScrolledWindow, and five 1-step events
                // producing the same 526.4 px as one 5-step event — so one notch is one step, and a
                // fast spin is one event carrying N rather than N events carrying one.
                wheelAccumV += ev.getAxisValue(MotionEvent.AXIS_VSCROLL)
                wheelAccumH += ev.getAxisValue(MotionEvent.AXIS_HSCROLL)
                val v = wheelAccumV.toInt()
                val h = wheelAccumH.toInt()
                if (v != 0) {
                    wheelAccumV -= v
                    // Negated: AXIS_VSCROLL is positive away from the user, where the laptop's
                    // NotifyPointerAxisDiscrete takes positive as downward.
                    sendScroll(axis = 0, steps = -v)
                }
                if (h != 0) {
                    wheelAccumH -= h
                    sendScroll(axis = 1, steps = h)
                }
            }

            // Not continuous with whatever comes next, so forget where the cursor was: differencing
            // across the gap would send one large bogus jump.
            MotionEvent.ACTION_HOVER_EXIT, MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                mouseLastX = Float.NaN
                mouseLastY = Float.NaN
            }

            else -> mouseMotionFrom(ev)
        }

        // Forced to zero on the last event of a gesture rather than trusted. `getButtonState()` is
        // documented as the state *after* the action and is 0 on ACTION_UP in practice, but a button
        // left down on the laptop cannot be released from this phone afterwards, and that asymmetry
        // is not worth resting on a document.
        applyMouseButtons(
            when (ev.actionMasked) {
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_HOVER_EXIT -> 0
                else -> ev.buttonState
            }
        )
        return true
    }

    /**
     * One motion sample, in whichever shape Android delivered it.
     *
     * Captured events carry true relative deltas in AXIS_RELATIVE_X/Y — that is what pointer capture
     * is *for*. Uncaptured ones carry only a position, so they are differenced, and that works right
     * up until the phone's own cursor reaches the edge of the panel and stops. Which is exactly why
     * capture is asked for and why this is the fallback rather than the plan.
     */
    private fun mouseMotionFrom(ev: MotionEvent) {
        val (gx, gy) = mouseGain() ?: return
        if (ev.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE)) {
            queueMouseMotion(
                ev.getAxisValue(MotionEvent.AXIS_RELATIVE_X) * gx,
                ev.getAxisValue(MotionEvent.AXIS_RELATIVE_Y) * gy,
            )
            return
        }
        val x = ev.x
        val y = ev.y
        if (!mouseLastX.isNaN()) queueMouseMotion((x - mouseLastX) * gx, (y - mouseLastY) * gy)
        mouseLastX = x
        mouseLastY = y
    }

    /**
     * Turn a button mask into presses and releases on the laptop.
     *
     * Only the three buttons `stream::input` names exist here. BUTTON_BACK and BUTTON_FORWARD are
     * dropped rather than guessed at: there is no evdev code for them on the laptop side, and
     * inventing one would press something unexpected in whatever window has focus.
     */
    private fun applyMouseButtons(state: Int) {
        val changed = state xor mouseButtons
        if (changed == 0) return
        // Stored before the sends, so a send that throws cannot leave the mask still claiming a
        // button is down and swallow the release that follows.
        mouseButtons = state
        if (changed and MotionEvent.BUTTON_PRIMARY != 0) {
            sendButton(BTN_LEFT, state and MotionEvent.BUTTON_PRIMARY != 0)
        }
        if (changed and MotionEvent.BUTTON_SECONDARY != 0) {
            sendButton(BTN_RIGHT, state and MotionEvent.BUTTON_SECONDARY != 0)
        }
        if (changed and MotionEvent.BUTTON_TERTIARY != 0) {
            sendButton(BTN_MIDDLE, state and MotionEvent.BUTTON_TERTIARY != 0)
        }
    }

    /**
     * Ask for, or give up, exclusive relative mouse input.
     *
     * Capture is what makes a mouse on the phone usable rather than merely present: it hides the
     * phone's own cursor and turns the stream into SOURCE_MOUSE_RELATIVE deltas that keep coming when
     * the cursor would have run into the edge of the panel. Without it the laptop's pointer stops at
     * the border of the picture, which is the ceiling the differencing fallback cannot get past.
     *
     * The cost is stated plainly because a user will see it: while capture holds there is no phone
     * cursor, so the mode button cannot be clicked *with the mouse*. A finger still works — capture
     * takes the mouse and nothing else — and switching to View only releases it, which is the way
     * back to the phone's own UI. Both are true of every app that captures a pointer.
     *
     * Capture requires window focus, so this is called again from [onWindowFocusChanged]: asking
     * while unfocused is refused silently and would leave the mouse doing nothing at all.
     */
    private fun updatePointerCapture() {
        val want = mouseSeen && control != Control.OFF && hasWindowFocus()
        if (want == mouseCaptured) return
        if (want) video.requestPointerCapture() else video.releasePointerCapture()
    }

    private var controlButton: TextView? = null
    /**
     * Stealth: blank the monitor in the room while this screen keeps showing.
     *
     * Lives on the mirror's own chrome rather than the home screen because it is only meaningful
     * while something is watching remotely — and because it must be one tap away from the person who
     * can see both screens at once.
     */
    private var stealthButton: TextView? = null
    private var stealthOn = false

    /**
     * The mode cell's label and state, in the Deck's terms.
     *
     * Accent means "this is driving the laptop" — exactly the statement `setChecked` makes on a Deck
     * button, and the reason the accent is not spent on anything else in this bar. View only is the
     * unchecked state and gets the hairline instead, so "the laptop is not being touched" is visible
     * without reading the word.
     *
     * It keeps a word where the zoom steppers are glyphs because there is no glyph for three states
     * that is faster to recognise than the word: a hand, an arrow and an eye all have to be learned,
     * and the mode is the one control here whose meaning is not guessable from the picture.
     *
     * Rebuilding the background rather than restyling one costs nothing — this runs on a tap — and
     * keeps the checked/unchecked pair described in one place instead of two.
     */
    private fun refreshControlLabel() {
        val cell = controlButton ?: return
        cell.text = when (control) {
            Control.POINTER -> "MOUSE"
            Control.TOUCH -> "TOUCH"
            Control.OFF -> "VIEW"
        }
        val live = control != Control.OFF
        cell.background = plate(
            if (live) CHROME_ACCENT else Color.TRANSPARENT,
            if (live) null else CHROME_EDGE,
            CELL_RADIUS_DP,
        )
        cell.setTextColor(if (live) CHROME_ON_ACCENT else CHROME_DIM_FG)
    }

    /**
     * Lets go of everything the laptop might still think is held.
     *
     * Called when the mode changes and when the screen goes away. Both modes are covered unconditionally
     * rather than only the active one: a stuck button or a stuck finger on the laptop cannot be cleared
     * from this phone afterwards, and sending a release for something that was never pressed is harmless.
     */
    private fun releaseEverything() {
        if (ptrDown) { sendButton(BTN_LEFT, false); ptrDown = false }
        ptrScrolling = false
        // The mouse's buttons for the same reason: only this phone's mouse could lift them again,
        // and after a mode change or a teardown it will not be asked to.
        applyMouseButtons(0)
        // Coalesced motion is dropped rather than flushed — it belongs to the mode or the session
        // that is ending — and the reference point goes with it, so the next sample does not
        // difference against a position from before the gap.
        video.removeCallbacks(flushMouseMotion)
        mouseFlushQueued = false
        mouseDx = 0.0
        mouseDy = 0.0
        mouseLastX = Float.NaN
        mouseLastY = Float.NaN
        for (slot in 0 until 10) sendTouch("up", slot, null, null)
    }

    /**
     * End the mirror — the laptop's capture, not just this view of it.
     *
     * The laptop is *told*, on the control plane, before the socket closes. Closing the socket alone does
     * eventually stop it, but only once the bulk plane notices the peer is gone, and on a still desktop
     * that is the three-second keep-alive in the daemon's `pump_raw_to_frames` — three seconds in which
     * Mutter is still recording the screen and GNOME still shows the screen-sharing indicator. Someone who
     * pressed End has already decided; they should not then watch their laptop go on presenting.
     *
     * `offer` rather than `send` because this runs on the main thread. A dropped message is survivable
     * here in a way it is not for a button release: the socket close behind it stops the laptop anyway,
     * just later. It is logged, because "later" is the whole complaint this button answers.
     */
    private fun endMirroring() {
        // Held things go first, exactly as in `onPause` and for the same reason: a button or a finger
        // released after the laptop has torn its input session down is refused as an invalid touch
        // point, and stays held.
        releaseEverything()
        stopSession("End was pressed")
        // Finish rather than just stopping the stream. A screen showing a frozen last frame with an End
        // button that has already been pressed is a screen that looks broken, and `onResume` would open a
        // new stream the moment the user came back to it — which is exactly what End meant not to do.
        finish()
    }

    private fun centroidX(ev: MotionEvent): Float {
        var t = 0f
        for (i in 0 until ev.pointerCount) t += ev.getX(i)
        return t / ev.pointerCount
    }

    private fun centroidY(ev: MotionEvent): Float {
        var t = 0f
        for (i in 0 until ev.pointerCount) t += ev.getY(i)
        return t / ev.pointerCount
    }

    private fun sendPointerAbs(x: Double, y: Double) {
        OrbitBus.offer("input", buildJsonObject {
            put("op", "pointer"); put("mode", "absolute"); put("x", x); put("y", y)
        })
    }

    private fun sendButton(button: Int, pressed: Boolean) {
        // `offer` like the rest of this path, but a lost button is not survivable the way a lost motion
        // sample is — a dropped release leaves the laptop's button stuck down — so it is logged.
        if (!OrbitBus.offer("input", buildJsonObject {
                put("op", "button"); put("button", button); put("pressed", pressed)
            })
        ) {
            Log.w(TAG, "dropped a button ${if (pressed) "press" else "release"}: outbound buffer full")
        }
    }

    private fun sendScroll(axis: Int, steps: Int) {
        if (steps == 0) return
        OrbitBus.offer("input", buildJsonObject {
            put("op", "scroll"); put("axis", axis); put("steps", steps)
        })
    }

    private fun sendTouch(action: String, slot: Int, x: Double?, y: Double?) {
        // `offer`, not `send`: this runs on the main thread from a touch callback, and suspending the UI
        // thread for buffer space would stutter the very gesture being reported. A dropped motion event
        // is invisible; a dropped `up` would not be, which is why `up` carries no coordinates and is
        // cheap enough to never be the one that fills the buffer.
        val queued = OrbitBus.offer("input", buildJsonObject {
            put("op", "touch")
            put("action", action)
            put("slot", slot)
            if (x != null) put("x", x)
            if (y != null) put("y", y)
        })
        if (!queued && action != "motion") {
            Log.w(TAG, "dropped a touch $action: the outbound buffer is full")
        }
    }

    // ---- the chrome ---------------------------------------------------------------------------

    private fun dp(v: Float) = v * resources.displayMetrics.density
    private fun dpInt(v: Float) = dp(v).toInt()

    /**
     * A rounded rectangle: translucent fill, optional hairline edge, nothing else.
     *
     * Every piece of the chrome is one of these. That is the Deck's rule restated for a Canvas-less
     * Android view — *"geometry and a hairline edge only"* — and it is why there is no nine-patch, no
     * elevation and no gradient anywhere in this file.
     */
    private fun plate(fill: Int, edge: Int?, radiusDp: Float): GradientDrawable =
        GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = dp(radiusDp)
            setColor(fill)
            if (edge != null) setStroke(maxOf(1, dpInt(1f)), edge)
        }

    /**
     * One control in the bar.
     *
     * A TextView rather than a Button, and that single choice is most of the rebuild: a platform Button
     * arrives with a filled background, a 48 dp minimum height, all-caps text and an elevation, which is
     * exactly what made four small controls look like four widgets dropped onto a video. Everything a
     * button is actually needed for here — a tap target, a pressed state, an insensitive state — is four
     * lines.
     *
     * `isClickable` is set even when `onTap` is null. A view that does not consume its own touch hands it
     * to the SurfaceView underneath, and that view sends clicks to the laptop: without this, tapping the
     * zoom *reading* would click whatever is under it on the desktop.
     */
    private fun cell(
        text: String,
        sizeSp: Float,
        fg: Int,
        edge: Int?,
        minWidthDp: Float,
        onTap: (() -> Unit)?,
    ): TextView = TextView(this).apply {
        this.text = text
        textSize = sizeSp
        setTextColor(fg)
        gravity = Gravity.CENTER
        isSingleLine = true
        // Every cell here is one line of one of three things — a glyph, a word, a number — and the
        // font's ascent padding is not the same for the three, so leaving it in makes cells of the same
        // padding sit at different heights in the same row. The padding below decides the height instead.
        includeFontPadding = false
        minimumWidth = dpInt(minWidthDp)
        // Tight across, generous down, and the asymmetry is a width budget rather than a taste. Across:
        // the bar has to fit beside the joystick, five cells of text come to roughly 200 dp, and the
        // budget is whatever the narrowest phone leaves — so padding is the part that gives, and a system
        // font scale above 1 is what spends the margin. Down: 20 dp of it puts a ~35 dp tap target under
        // a thumb, which is as small as End may get.
        setPadding(dpInt(7f), dpInt(10f), dpInt(7f), dpInt(10f))
        background = if (onTap == null) {
            plate(Color.TRANSPARENT, edge, CELL_RADIUS_DP)
        } else {
            // Drawn by hand because a TextView has no ripple, and a control floating over video that
            // does not acknowledge a press reads as one that did not register it — there is no
            // surrounding surface to give any other feedback.
            StateListDrawable().apply {
                addState(
                    intArrayOf(android.R.attr.state_pressed),
                    plate(Color.argb(46, 255, 255, 255), edge, CELL_RADIUS_DP),
                )
                addState(intArrayOf(), plate(Color.TRANSPARENT, edge, CELL_RADIUS_DP))
            }
        }
        isClickable = true
        if (onTap != null) setOnClickListener { onTap() }
    }

    /** Disabled cells dim. `.orbit-deck-btn:insensitive` is opacity 0.4 and this is the same statement. */
    private fun setCellEnabled(cell: TextView, on: Boolean) {
        cell.isEnabled = on
        cell.alpha = if (on) 1f else 0.4f
    }

    /**
     * The chrome settles to a whisper after [CHROME_IDLE_MS] and comes back on the next touch.
     *
     * **Dimmed, deliberately not hidden**, and this is the one decision in the rebuild that had a way to
     * break mirroring rather than merely look wrong. The SurfaceView underneath is what drives the
     * laptop, and `sx()`/`sy()` map *its* pixels; anything over it that consumes a touch is a tap the
     * laptop never receives. So:
     *
     * * **No new view over the picture.** The only children above the video are the bar and the stick,
     *   and both are exactly as wide as their content, as before. A full-width strip to catch the
     *   wake-up tap would have been the obvious way to do this and would have swallowed every tap along
     *   the bottom of the laptop's screen — its taskbar, in other words.
     * * **Opacity only.** `alpha` takes no part in hit testing, so which taps reach the video is
     *   identical at 0.92 and at 0.30: the fade cannot change input routing at all. Animating to
     *   INVISIBLE *would* have changed it — the bar's area would start reaching the laptop, and the tap
     *   that brought the chrome back would also click the desktop.
     * * A control that has vanished is the wrong answer for **End** anyway; see where it is built.
     *
     * Waking is read off the video's existing touch listener rather than a new one, so the touch that
     * wakes the chrome is forwarded to the laptop exactly as it would have been. Nothing is swallowed.
     */
    private fun nudgeChrome() {
        // The joystick calls this on every tick it is held — sixty times a second. Restarting the timer
        // that often is cheap but pointless; only the wake has to happen immediately.
        val now = SystemClock.uptimeMillis()
        if (!chromeDim && now - chromeLastNudge < 250L) return
        chromeLastNudge = now
        if (chromeDim) {
            chromeDim = false
            fadeChrome(CHROME_ALPHA, 120L)
        }
        root.removeCallbacks(chromeIdle)
        root.postDelayed(chromeIdle, CHROME_IDLE_MS)
    }

    private val chromeIdle = Runnable {
        chromeDim = true
        // Slower going than coming: a control that leaves quickly looks like it broke, and one that
        // arrives slowly looks like it was not sure you meant it.
        fadeChrome(CHROME_ALPHA_IDLE, 500L)
    }

    private fun fadeChrome(to: Float, ms: Long) {
        // The bar and the stick as one set, on the same curve, because the whole point of the layout is
        // that they are one set.
        chrome.animate().alpha(to).setDuration(ms).start()
        stick.animate().alpha(to).setDuration(ms).start()
        // The column above the stick is part of the same set. The panels it opens are not: a trackpad
        // that faded to 30% while a finger was on it would read as one that had stopped working.
        if (::tools.isInitialized) tools.animate().alpha(to).setDuration(ms).start()
    }

    /**
     * The floating trackpad, the floating keyboard, and the two cells that open them.
     *
     * ## Where the buttons went
     *
     * Above the stick, in a column of their own, not in the bar. The bar is already sized against the
     * stick's reserved width (see the margin note where it is added), and two more cells there would
     * squeeze the zoom group off its end on a narrow phone. The column also puts both where the right
     * thumb already is.
     *
     * ## The trackpad
     *
     * A real `TrackpadPad` with its own joystick stood aside (`joystickHosted`), because the mirror's
     * stick is already on screen. Dragged by its handle, never by the pad — the pad's surface is the
     * trackpad and a drag there must move the laptop's pointer. Clamped inside the screen, so it cannot
     * be thrown off an edge and lost.
     *
     * ## The keyboard
     *
     * A line to type and send, not per-keystroke forwarding, for the reason `TypePanel` gives in the
     * app: the phone's keyboard rewrites what has already been typed (autocorrect, predictions), and
     * forwarding each key would send words the laptop then has to un-type. Unlike the app's panel it
     * **stays open** after sending, because in front of a mirrored screen the next line usually follows.
     * Esc, Tab, Backspace and the arrows are one tap each, underneath.
     *
     * While it is open the window resizes to the phone's keyboard, so the picture letterboxes into the
     * space left above it — the whole laptop screen stays visible while typing, rather than the keyboard
     * covering the half with the cursor in it.
     */
    private fun buildFloats(margin: Int) {
        window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)

        pad = TrackpadPad(this).apply {
            joystickHosted = true
            onDarkSurface = true
        }

        // ── The trackpad float ──────────────────────────────────────────────────
        val handle = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dpInt(10f), 0, dpInt(2f), 0)
        }
        val grip = TextView(this).apply {
            text = "Trackpad · drag here to move"
            textSize = 10.5f
            setTextColor(CHROME_DIM_FG)
            isSingleLine = true
        }
        handle.addView(grip, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        handle.addView(cell("✕", 13f, CHROME_FG, null, 34f) { showPad(false) })

        padFloat = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = plate(Color.argb(210, 14, 14, 18), CHROME_EDGE, 18f)
            setPadding(dpInt(4f), dpInt(2f), dpInt(4f), dpInt(6f))
            // Consumes its own touches: a tap on the plate's edge must not fall through and click the
            // laptop, the same rule the bar follows.
            isClickable = true
            visibility = android.view.View.GONE
            addView(handle, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dpInt(34f)))
            addView(pad, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        }
        dragBy(handle, padFloat)

        // Sized against the *smaller* screen dimension so it fits in either orientation without being
        // rebuilt — this activity handles rotation itself (`configChanges`) and is not recreated.
        val shortSide = minOf(resources.displayMetrics.widthPixels, resources.displayMetrics.heightPixels)
        val padW = minOf(dpInt(280f), shortSide - 2 * margin)
        root.addView(
            padFloat,
            FrameLayout.LayoutParams(padW, dpInt(230f), Gravity.BOTTOM or Gravity.START).apply {
                // Above the bar, and left of the stick: the stick column starts STICK_DP + margin in from
                // the right, and a 280 dp pad from the left edge stays clear of it on a 411 dp phone.
                setMargins(margin, margin, margin, dpInt(64f))
            },
        )

        // ── The keyboard float ──────────────────────────────────────────────────
        keysEntry = android.widget.EditText(this).apply {
            hint = "type on the laptop"
            setHintTextColor(CHROME_DIM_FG)
            setTextColor(CHROME_FG)
            textSize = 14f
            isSingleLine = true
            inputType = android.text.InputType.TYPE_CLASS_TEXT
            imeOptions = android.view.inputmethod.EditorInfo.IME_ACTION_SEND or
                android.view.inputmethod.EditorInfo.IME_FLAG_NO_FULLSCREEN
            background = plate(Color.argb(30, 255, 255, 255), null, CELL_RADIUS_DP)
            setPadding(dpInt(12f), dpInt(9f), dpInt(12f), dpInt(9f))
            setOnEditorActionListener { _, action, _ ->
                if (action == android.view.inputmethod.EditorInfo.IME_ACTION_SEND) {
                    sendTyped(withReturn = false); true
                } else false
            }
        }
        fun small(label: String, keysym: Int) =
            cell(label, 12f, CHROME_FG, null, 36f) { pad.tapKeySym(keysym) }
        val entryRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(keysEntry, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            addView(cell("Send", 12f, CHROME_ACCENT, null, 44f) { sendTyped(withReturn = false) })
            // Larger than its neighbours: the arrow glyph sits small in most fonts, and at 14 sp it
            // read as a stray mark on the device rather than as the Return key.
            addView(cell("↵", 19f, CHROME_FG, null, 40f) { sendTyped(withReturn = true) })
            addView(cell("✕", 13f, CHROME_FG, null, 34f) { showKeys(false) })
        }
        val keyRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            for ((label, sym) in listOf(
                "Esc" to TrackpadPad.KS_ESCAPE,
                "Tab" to TrackpadPad.KS_TAB,
                "⌫" to TrackpadPad.KS_BACKSPACE,
                "←" to TrackpadPad.KS_LEFT,
                "↑" to TrackpadPad.KS_UP,
                "↓" to TrackpadPad.KS_DOWN,
                "→" to TrackpadPad.KS_RIGHT,
            )) {
                addView(small(label, sym), LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            }
        }
        keysFloat = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = plate(Color.argb(225, 14, 14, 18), CHROME_EDGE, 18f)
            setPadding(dpInt(8f), dpInt(8f), dpInt(8f), dpInt(6f))
            isClickable = true
            visibility = android.view.View.GONE
            addView(entryRow)
            addView(keyRow, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                topMargin = dpInt(4f)
            })
        }
        root.addView(
            keysFloat,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM,
            ).apply { setMargins(margin, margin, margin, margin) },
        )

        // ── The two buttons, above the stick ────────────────────────────────────
        padToggle = cell("Pad", 11f, CHROME_FG, null, 46f) { nudgeChrome(); showPad(padFloat.visibility != android.view.View.VISIBLE) }
        keysToggle = cell("Keys", 11f, CHROME_FG, null, 46f) { nudgeChrome(); showKeys(keysFloat.visibility != android.view.View.VISIBLE) }
        padToggle.contentDescription = "Floating trackpad"
        keysToggle.contentDescription = "Floating keyboard"
        tools = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            background = plate(CHROME_FILL, CHROME_EDGE, 16f)
            setPadding(dpInt(4f), dpInt(4f), dpInt(4f), dpInt(4f))
            alpha = CHROME_ALPHA
            isClickable = true
            addView(keysToggle)
            addView(padToggle, LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dpInt(4f) })
        }
        root.addView(
            tools,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM or Gravity.END,
            ).apply {
                // Centred over the stick: its column is STICK_DP wide at the same end margin.
                setMargins(margin, margin, margin + dpInt((STICK_DP - 54f) / 2f), dpInt(STICK_DP) + margin * 2)
            },
        )
    }

    private fun showPad(on: Boolean) {
        padFloat.visibility = if (on) android.view.View.VISIBLE else android.view.View.GONE
        if (!on) pad.releaseAll()
        padToggle.setTextColor(if (on) CHROME_ACCENT else CHROME_FG)
    }

    private fun showKeys(on: Boolean) {
        val imm = getSystemService(android.view.inputmethod.InputMethodManager::class.java)
        keysFloat.visibility = if (on) android.view.View.VISIBLE else android.view.View.GONE
        keysToggle.setTextColor(if (on) CHROME_ACCENT else CHROME_FG)
        // The bar, the stick and their column sit where the keyboard panel does. While typing they are
        // out of the way; they come back the moment the panel closes.
        val rest = if (on) android.view.View.INVISIBLE else android.view.View.VISIBLE
        chrome.visibility = rest
        stick.visibility = rest
        tools.visibility = rest
        if (on) {
            keysEntry.requestFocus()
            keysEntry.post { imm?.showSoftInput(keysEntry, android.view.inputmethod.InputMethodManager.SHOW_IMPLICIT) }
        } else {
            imm?.hideSoftInputFromWindow(keysEntry.windowToken, 0)
            // Focus back on the video, which is the only view pointer capture can be granted to.
            video.requestFocus()
        }
    }

    private fun sendTyped(withReturn: Boolean) {
        val text = keysEntry.text?.toString().orEmpty()
        if (text.isNotEmpty() && pad.sendText(text)) keysEntry.setText("")
        // Send, then Return — two ops, because `type_text` carries no newline. An empty field with ↵ is
        // simply Return, which is the key most often wanted on its own.
        if (withReturn) pad.tapKeySym(TrackpadPad.KS_RETURN)
    }

    /** Move [target] by dragging [handle], kept inside the root so it can never be lost off an edge. */
    private fun dragBy(handle: android.view.View, target: android.view.View) {
        var lastX = 0f
        var lastY = 0f
        handle.setOnTouchListener { _, ev ->
            when (ev.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    lastX = ev.rawX; lastY = ev.rawY
                    handle.parent?.requestDisallowInterceptTouchEvent(true)
                }
                MotionEvent.ACTION_MOVE -> {
                    val nx = target.translationX + (ev.rawX - lastX)
                    val ny = target.translationY + (ev.rawY - lastY)
                    lastX = ev.rawX; lastY = ev.rawY
                    // Translation is relative to the laid-out position, so the limits are too.
                    val minX = -target.left.toFloat()
                    val maxX = (root.width - target.right).toFloat()
                    val minY = -target.top.toFloat()
                    val maxY = (root.height - target.bottom).toFloat()
                    target.translationX = nx.coerceIn(minX, maxX)
                    target.translationY = ny.coerceIn(minY, maxY)
                }
            }
            true
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Built in code rather than as a layout resource: the whole screen is a SurfaceView, a
        // status line and a black background, and an XML file for that would be indirection with
        // nothing in it. The rest of the app has exactly one layout-free activity pattern already.
        root = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }

        video = SurfaceView(this).apply {
            // A video window that dims and sleeps while it is showing video is a bug, not a
            // battery saving. Scoped to this view, so it lapses when the screen goes away.
            keepScreenOn = true
            setOnTouchListener { _, ev -> onVideoTouch(ev) }
            // Three more listeners, because a mouse on the phone reaches almost none of the touch
            // one. Hover and generic are both set and both routed to the same place: an unconsumed
            // hover event does fall through to the generic listener on a view that is not clickable,
            // but that is a detail of `View.dispatchHoverEvent` rather than a contract, and the
            // mouse working at all is not worth resting on it. Non-mouse sources are handed back
            // unconsumed so nothing else changes behaviour.
            setOnHoverListener { _, ev -> isMouse(ev) && onMouse(ev) }
            setOnGenericMotionListener { _, ev -> isMouse(ev) && onMouse(ev) }
            // Captured motion is delivered nowhere else at all.
            setOnCapturedPointerListener { _, ev -> isMouse(ev) && onMouse(ev) }
            // Pointer capture is only granted to a focused view.
            isFocusableInTouchMode = true
        }
        root.addView(
            video,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
                Gravity.CENTER,
            )
        )

        status = TextView(this).apply {
            setTextColor(Color.WHITE)
            setPadding(40, 40, 40, 40)
            text = "Connecting to the laptop…"
        }
        root.addView(
            status,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.TOP,
            )
        )

        // ── One cluster, not four corners ───────────────────────────────────────
        //
        // What was here: End bottom-left, two zoom buttons bottom-centre, the mode switch bottom-right
        // with the joystick sitting over it. Four controls at three gravities, each put where there
        // happened to be room — *"the ui still needs rebuulding"*. Nothing about the behaviour was wrong,
        // and none of it changes here; what changes is that they are now one bar plus the stick, sharing
        // a bottom edge so they read as a single row of controls rather than as four accretions.
        //
        // The idiom is the popup Deck's, which came from roomcontrol: geometry and a hairline edge, no
        // heavy fill, state carried by the accent, nothing labelled that a glyph can say, one group
        // instead of several. Over video it needs the one thing the Deck does not — a translucent plate —
        // because both a hairline edge and white text vanish against a bright frame, and there is no
        // window behind this to supply a background.

        // ── End ─────────────────────────────────────────────────────────────────
        //
        // First in the bar, still a word, still red.
        //
        // On screen rather than left to the back gesture, which is what there was before: leaving the
        // activity does stop the stream, but nothing about a full-screen picture with no controls says so,
        // and the laptop's own screen-sharing indicator stayed up long enough afterwards to make it look
        // like it had not worked. A button that says End is the only version of this that can be trusted
        // by looking at it.
        //
        // That sentence is also what settles two decisions in this rebuild: End is the one cell that
        // keeps a label while zoom becomes glyphs, and the idle fade dims the chrome instead of hiding
        // it. A control you have to discover by tapping the screen is not one you can trust by looking.
        val endCell = cell("End", 12.5f, CHROME_END, CHROME_END, 40f) { endMirroring() }

        // ── The control-mode switch ─────────────────────────────────────────────
        //
        // A switch rather than one fixed behaviour because neither mode is right everywhere: the virtual
        // touchscreen is the nicer gesture but is simply ignored by apps that do not handle touch, and the
        // pointer works in all of them while feeling less direct. Which one is better depends on the window
        // under the finger, so it is the person holding the phone who should decide, not this file.
        //
        // Still one cell that cycles, not three that select. Three would be a better control and a
        // different one; this task was the layout.
        controlButton = cell("", 11f, CHROME_FG, null, 46f) {
            control = when (control) {
                Control.POINTER -> Control.TOUCH
                Control.TOUCH -> Control.OFF
                Control.OFF -> Control.POINTER
            }
            // Anything half-done in the old mode has to be undone in the old mode's terms, or the
            // laptop keeps a held button or a pressed finger forever.
            releaseEverything()
            refreshControlLabel()
            // View only releases the mouse, and coming back out of it takes it again. This is
            // the only way back to the phone's own cursor while a mouse is attached.
            updatePointerCapture()
            nudgeChrome()
        }
        refreshControlLabel()

        // ── Zoom, as one control rather than two buttons ────────────────────────
        //
        // Pinch is already taken, and by two things: in POINTER mode two fingers are a scroll wheel, and
        // in TOUCH mode they are passed through to the laptop as real multi-touch. Stealing that gesture
        // for zoom would break a two-finger scroll on the laptop, which is a working feature, to add one
        // that has a perfectly good button.
        //
        // The two buttons stay, and gain the thing they were missing: the current magnification, between
        // them, inside one plate of their own. A stepper pair with nothing between it can only be read by
        // pressing it, and the group's own fill is what says these three are one control and not three
        // more cells in the bar. No second hairline on the group — an edge inside an edge draws a box
        // around a box, which is precisely the look this is getting away from.
        zoomOut = cell("−", 17f, CHROME_FG, null, 30f) { nudgeChrome(); stepZoom(1f / ZOOM_STEP) }
        zoomLevel = cell("1.0×", 10.5f, CHROME_DIM_FG, null, 34f, null)
        zoomIn = cell("+", 17f, CHROME_FG, null, 30f) { nudgeChrome(); stepZoom(ZOOM_STEP) }
        // A glyph says nothing to a screen reader, which is the same argument the extension's status
        // lights make about colour: the cheap half of "nothing labelled that a glyph can say" is the
        // label going somewhere a reader can still find it.
        zoomOut.contentDescription = "Zoom out"
        zoomIn.contentDescription = "Zoom in"
        val zoomGroup = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = plate(Color.argb(26, 255, 255, 255), null, CELL_RADIUS_DP + 1f)
            addView(zoomOut)
            addView(zoomLevel)
            addView(zoomIn)
        }

        // ── The bar ─────────────────────────────────────────────────────────────
        chrome = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = plate(CHROME_FILL, CHROME_EDGE, 20f)
            setPadding(dpInt(5f), dpInt(4f), dpInt(5f), dpInt(4f))
            alpha = CHROME_ALPHA
            // The bar consumes its own touches. Without this a tap on the plate itself — the padding, the
            // gap between two cells — falls straight through to the SurfaceView underneath and clicks the
            // laptop, because a LinearLayout that is not clickable consumes nothing. The cells each do the
            // same for their own area; this covers what is left.
            isClickable = true
        }
        fun slot(gapDp: Float) = LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.WRAP_CONTENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply { marginStart = dpInt(gapDp) }
        // HIDE / SHOW. The label names what the *next* tap does, like the rest of this bar.
        stealthButton = cell("HIDE", 11f, CHROME_FG, null, 46f) {
            stealthOn = !stealthOn
            OrbitBus.offer(
                OrbitScreenMirror.PLUGIN,
                buildJsonObject {
                    put("op", "stealth")
                    put("on", stealthOn)
                },
            )
            stealthButton?.text = if (stealthOn) "SHOW" else "HIDE"
        }

        chrome.addView(endCell, slot(0f))
        chrome.addView(stealthButton, slot(6f))
        chrome.addView(controlButton, slot(6f))
        chrome.addView(zoomGroup, slot(6f))

        // ── The joystick ────────────────────────────────────────────────────────
        //
        // Still bottom-right, and for a better reason than the room being free: it is the one control a
        // thumb has to find without looking, and a right thumb is already there. Everything else moved to
        // the bar, which now ends where the stick begins.
        //
        // It exists because POINTER mode *warps* — it puts the pointer where you tapped, which is fine for
        // hitting a button and useless for nudging a slider once a 1920-wide screen is scaled into a
        // phone. See [MirrorStick] for why a stick rather than a pad.
        //
        // Reuses the two paths a physical mouse already uses: `queueMouseMotion`, which coalesces to one
        // packet per frame, and `sendScroll`. Nothing new goes on the wire, which is also why this can be
        // trusted without a laptop-side change.
        stick = MirrorStick(this).apply {
            alpha = CHROME_ALPHA
            onDeflect = { fx, fy, m -> onStick(fx, fy, m) }
            onModeChange = { m ->
                nudgeChrome()
                // Said out loud once per change. The letter on the knob is the persistent indicator, but
                // a mode switch you cannot feel needs confirming the first few times.
                android.widget.Toast.makeText(
                    this@MirrorOutActivity,
                    when (m) {
                        MirrorStick.Mode.POINTER -> "Joystick: pointer"
                        MirrorStick.Mode.SCROLL -> "Joystick: scroll"
                        MirrorStick.Mode.PAN -> "Joystick: pan the zoomed view"
                    },
                    android.widget.Toast.LENGTH_SHORT,
                ).show()
            }
        }

        val margin = dpInt(CHROME_MARGIN_DP)
        root.addView(
            chrome,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM or Gravity.START,
            ).apply {
                setMargins(margin, margin, margin, margin)
                // The stick's width is reserved rather than hoped for. FrameLayout measures a
                // wrap-content child against the parent minus its margins, so this is what guarantees
                // the bar can never grow under the joystick — where the two would overlap and neither
                // would be usable. This phone in portrait is 411 dp wide — 720 px at its
                // 280 dpi override, not the 360 dp a 720 px panel is usually assumed to be — which
                // leaves the bar 411 − 12 − 120 = 279 dp against an estimated 200 dp of content, at a
                // font scale of 0.8. A 360 dp phone at scale 1.25 is the case that would actually
                // squeeze, and a squeeze clips the far end of the zoom group: End is the first cell.
                marginEnd = dpInt(STICK_DP + CHROME_MARGIN_DP * 2f)
            }
        )
        root.addView(
            stick,
            FrameLayout.LayoutParams(
                dpInt(STICK_DP),
                dpInt(STICK_DP),
                Gravity.BOTTOM or Gravity.END,
            ).apply { setMargins(margin, margin, margin, margin) }
        )

        buildFloats(margin)

        setContentView(root)
        // Once, after the tree exists: this is what sets the stick's initial mode list and the zoom
        // buttons' enabled state. Without it the − button starts enabled at 1×, which is a control that
        // says it can do something it cannot.
        applyZoom()
        // Starts the idle countdown as well as showing the chrome, so a view that is never touched
        // fades on its own rather than waiting for a first interaction that may not come.
        nudgeChrome()
        // After the view is in the tree, which is the earliest a focus request can succeed. Focus is
        // what lets [updatePointerCapture] work later; touch and clicks never needed it.
        video.requestFocus()
        video.holder.addCallback(this)

        // Re-fit whenever the window changes size, which covers rotation, multi-window and the
        // first layout pass — the frame size often arrives before the parent has been measured,
        // and computing a fit against a zero-sized parent silently produces a zero-sized view.
        root.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> applyLetterbox() }
    }

    override fun onResume() {
        super.onResume()
        // The chrome comes back up with the screen. The idle timer from the previous visit has long
        // since fired, and returning to a picture whose controls are already faded looks like a view
        // that did not finish loading.
        nudgeChrome()
        startSession()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        // Capture needs focus and Android drops it silently on focus loss, so a notification shade
        // pulled down and dismissed would otherwise leave an attached mouse inert for good.
        updatePointerCapture()
    }

    override fun onPointerCaptureChanged(hasCapture: Boolean) {
        super.onPointerCaptureChanged(hasCapture)
        mouseCaptured = hasCapture
        // Differencing across the transition is meaningless — captured events carry deltas and
        // uncaptured ones carry a position — so the previous sample is dropped rather than
        // subtracted from one in the other coordinate system.
        mouseLastX = Float.NaN
        mouseLastY = Float.NaN
        Log.i(TAG, "pointer capture ${if (hasCapture) "granted" else "released"}")
        // Said out loud, once, because the phone's own cursor vanishing is alarming and there is
        // nothing on screen that explains it. The button it names is reachable with a finger, which
        // is the whole point: capture takes the mouse and leaves touch alone.
        if (hasCapture && !captureExplained) {
            captureExplained = true
            Toast.makeText(
                this,
                "The mouse now drives the laptop. Tap View only to get this phone's cursor back.",
                Toast.LENGTH_LONG,
            ).show()
        }
    }

    override fun onPause() {
        // Before anything else: whatever was held has to be let go while the link is still up.
        releaseEverything()
        // The floating pad's own held button and latched modifiers, which `releaseEverything` does not
        // know about — they belong to the pad, not to this activity's pointer state.
        if (::pad.isInitialized) pad.releaseAll()
        // Released explicitly rather than left to the framework. Returning to a screen whose stream
        // has been torn down and whose cursor is still hidden looks broken, and `onResume` cannot
        // tell the difference.
        video.releasePointerCapture()
        // Before super, so the stream is already going away while the window still exists. The
        // decoder renders into a Surface the framework is about to take back.
        stopSession("the screen was left")
        super.onPause()
    }

    override fun onDestroy() {
        // Belt and braces. The daemon restores the monitor when a mirror session stops, but leaving
        // the room's screen dark is the one failure this feature must not have, so the side that
        // knows the viewer is closing says so too. Harmless when it was never hidden.
        if (stealthOn) {
            OrbitBus.offer(
                OrbitScreenMirror.PLUGIN,
                buildJsonObject {
                    put("op", "stealth")
                    put("on", false)
                },
            )
            stealthOn = false
        }
        // Idempotent — onPause has almost always run first — and kept because "almost always" is
        // not a lifecycle guarantee worth betting a live socket on.
        stopSession("the screen was closed")
        super.onDestroy()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        // Nothing to rebuild: the point of handling this configuration change ourselves is that
        // the decoder, the socket and the Surface all survive a rotation untouched. Only the fit
        // changes, and the layout listener above will also fire — this is belt and braces for
        // devices that report the configuration change without a window resize.
        applyLetterbox()
    }

    // ---- SurfaceHolder ----------------------------------------------------------------------

    override fun surfaceCreated(holder: SurfaceHolder) {
        surface = holder.surface
        // Not a trigger for anything: the decode loop is already running and picks this up on the
        // next frame that carries parameter sets. Starting the stream from here instead would tie
        // the network setup to a callback whose timing is the framework's business.
        Log.i(TAG, "surface ready")
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        // The surface can be resized under a running decoder — that is exactly what the letterbox
        // does — and MediaCodec scales into whatever the Surface currently is. Nothing to do.
        surface = holder.surface
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        // The contract is that nothing may touch this Surface after this returns, and the decoder
        // renders into it from another thread. So the decode thread has to be *stopped*, not just
        // asked to stop; `stopSession` waits for it, with a bound so a wedged thread becomes a
        // dropped frame rather than an ANR.
        surface = null
        stopSession("the surface was destroyed")
    }

    // ---- session ----------------------------------------------------------------------------

    private fun startSession() {
        // Refuse a second start rather than racing the first, for the reason OrbitWebcamService
        // gives: every resource lives in one field per session, so two sessions would each leave
        // the other's socket and decoder unreferenced and therefore unreleasable.
        if (session != null) {
            Log.i(TAG, "already receiving; ignoring a duplicate start")
            return
        }
        // Defaults to the laptop's *current* screen, not a new virtual monitor.
        //
        // An empty target asks for a virtual monitor, and a virtual monitor is blank — nothing is drawn on
        // it until a window is dragged there, so the stream stays at zero bytes and looks broken. Measured
        // exactly that: `pipeline=running`, `0 KiB`, no frames, no error anywhere. "Show the laptop's
        // screen" should show the screen that exists; the second-display mode is a separate intent away.
        val s = Session(intent?.getStringExtra(EXTRA_TARGET) ?: "primary")
        session = s
        s.scope.launch {
            try {
                run(s)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Throwable) {
                Log.e(TAG, "mirror-out failed: ${e.message}", e)
                setStatus("Failed: ${e.message}")
            } finally {
                // The codec is released inside `decodeLoop`; the socket is closed here because
                // the paths that never reach the loop own one too.
                runCatching { s.bulk?.close() }
                s.bulk = null
                s.finished.countDown()
            }
        }
    }

    private fun stopSession(why: String) {
        val s = session ?: return
        session = null
        s.stopping = true
        Log.i(TAG, "stopping: $why")

        // Tell the laptop, on the control plane, before closing anything.
        //
        // Not redundant with closing the socket, which is what it looks like. The laptop cannot see
        // this socket close until a write to it fails, and a write only fails once TCP gives up
        // retransmitting — measured at 2m16s on this pair when the phone's FIN never arrived, with
        // the laptop still encoding, still holding a Mutter screencast session and still showing
        // GNOME's screen-sharing indicator for all of it. This message travels on a socket that is
        // already established and alive, so the laptop stops in about twenty milliseconds instead.
        //
        // Sent from here rather than only from the End button so that every way of leaving — End,
        // the back gesture, home, the screen going off — ends the laptop's capture and not just this
        // view of it.
        //
        // The pause/resume race is real and lands the safe way round: leaving and immediately coming
        // back sends a stop and then opens a fresh stream, and the stop is a 40-byte line on a live
        // socket while the reopen needs a peer lookup, a TLS handshake and a screencast — a second at
        // best. If it ever did arrive late the new stream would die and the button would still be
        // there; the alternative is a laptop that presents to nobody for two minutes.
        if (!OrbitBus.offer(OrbitScreenMirror.PLUGIN, buildJsonObject { put("op", "stop") })) {
            Log.w(TAG, "could not tell the laptop to stop: outbound buffer full")
        }

        // Closing the socket next, and it is what actually stops the decode thread. That
        // thread is blocked in a socket read with no timeout (a still laptop screen sends nothing
        // for seconds and that must not read as a dead link), which no amount of coroutine
        // cancellation can interrupt — closing the socket makes the read throw and the loop exit.
        runCatching { s.bulk?.close() }
        s.scope.cancel()

        // Then wait, so the decoder has actually stopped rendering before the caller — usually
        // `surfaceDestroyed` — hands the Surface back to the framework. Rendering into a released
        // Surface is a native-side crash on some devices rather than an exception to catch.
        if (!s.finished.await(TEARDOWN_WAIT_MS, TimeUnit.MILLISECONDS)) {
            Log.w(TAG, "the decode thread did not finish within ${TEARDOWN_WAIT_MS}ms")
        }
        videoW = 0
        videoH = 0
    }

    private suspend fun run(s: Session) {
        val client = OrbitClient(applicationContext)

        // Remembered address first, announcement second — the same order and the same reason as
        // the two sending services: the announce is periodic, so waiting for one means sitting
        // idle for most of an interval, and on a network that filters broadcast it never arrives.
        val found = client.lastKnownPeer()?.also {
            Log.i(TAG, "using the remembered laptop address ${it.second.hostAddress}")
        } ?: run {
            setStatus("Looking for the laptop…")
            client.awaitAnnouncement(timeoutMs = 30_000)
        }
        if (found == null) {
            setStatus("No laptop found. Pair one first, and check that orbitd is running.")
            return
        }
        if (s.stopping) return
        val (peer, addr) = found

        val (reqW, reqH) = requestedSize()
        setStatus("Asking ${peer.deviceName} for its screen…")
        val link = OrbitBulk.open(client, peer, addr, "mirror-out", reqW, reqH, FPS, target = s.target)
        if (link == null) {
            setStatus(
                "The laptop refused the stream. The reason is in its journal — mirroring is not " +
                    "enabled by default there."
            )
            return
        }
        s.bulk = link
        // Checked again because `open` blocks for up to eight seconds on the connect alone, which
        // is more than enough time for the user to leave the screen.
        if (s.stopping) {
            Log.i(TAG, "stopped while the stream was opening")
            return
        }

        setStatus("Waiting for the first frame…")
        decodeLoop(s, link)
    }

    /**
     * Read units off the wire, decode them, render them. Owns the decoder for its whole life.
     *
     * The decoder is created *and* released on this one thread, and nowhere else. The alternative —
     * releasing it from `onPause` on the main thread — is the race [OrbitWebcamService] describes:
     * this loop has no suspension points, so it can be sitting inside `dequeueOutputBuffer` when
     * the codec is released underneath it, and the next `releaseOutputBuffer` call is then an
     * IllegalStateException at best and a segfault on devices where `release()` races the native
     * codec thread. Single-threaded ownership removes the race instead of guarding it.
     *
     * ## One frame on the wire is one NAL unit, not one picture
     *
     * This is the thing to know before changing anything here, and it is not what the framing
     * comments elsewhere imply. The daemon's `pump_raw_to_frames` cuts the byte stream at *every*
     * Annex-B start code (see `next_unit_start` and the bug its doc comment describes), so an SPS,
     * a PPS, an SEI and a slice each arrive as their own frame. A keyframe is therefore three or
     * four frames, not one.
     *
     * That matters because MediaCodec wants configuration and picture data distinguished. So:
     *
     * * Parameter sets are recognised on their own and handed over as configuration — as `csd-0`
     *   and `csd-1` when they arrive before the decoder exists, and as `BUFFER_FLAG_CODEC_CONFIG`
     *   buffers when they arrive again later, which they do ahead of every IDR.
     * * Everything that is not a picture and not a parameter set (SEI, access-unit delimiters) is
     *   held back and prepended to the next slice, so one input buffer is one picture. Submitting
     *   an SEI on its own is legal but not universally handled; submitting a picture without the
     *   SEI that qualifies it is worse.
     * * Nothing is fed at all until an IDR has been seen. A decoder started on a P-frame has no
     *   reference to decode against and produces green blocks or a hard error depending on the
     *   vendor. The laptop's `key-int-max=60` bounds the wait at sixty *encoded* pictures, not two
     *   seconds — a still desktop produces frames only when it changes, so an idle screen can be
     *   many seconds between keyframes. That is only ever paid once, at the start of a stream, and
     *   the parameter sets that arrive with the first IDR are remembered rather than dropped.
     *
     * A frame that is *not* a single NAL — several NALs, or no start code at all — is passed
     * through as picture data. That path exists so that a change to the daemon's framing degrades
     * to "in-band parameter sets", which decoders accept, rather than to a permanently black
     * screen while every frame is misclassified.
     */
    private fun decodeLoop(s: Session, link: OrbitBulk) {
        var dec: MediaCodec? = null
        val info = MediaCodec.BufferInfo()
        var sps: ByteArray? = null
        var pps: ByteArray? = null
        // Non-picture NALs waiting for the picture they belong to.
        val prefix = ArrayList<ByteArray>(4)
        var prefixBytes = 0
        var pictures = 0L
        var dropped = 0L
        var sawKeyframe = false
        var shown = false
        try {
            while (!s.stopping && link.isAlive) {
                val unit = link.readFrame() ?: break
                // Zero length is the sender's keep-alive for a screen that is not changing. It is
                // not video and must not reach the decoder.
                if (unit.isEmpty()) continue

                // -1 for anything that is not exactly one start-code-led NAL. See the class note.
                val type = singleNalType(unit)
                if (type == NAL_SPS) sps = unit
                if (type == NAL_PPS) pps = unit

                var codec = dec
                if (codec == null) {
                    // Two conditions, neither of them ours to control: the Surface has to exist,
                    // and the stream has to have told us how it is coded. Until both hold, frames
                    // are *dropped rather than queued* — a queue of undecodable pictures is not a
                    // head start, it is latency, and every one of them is superseded by the next
                    // IDR two seconds away.
                    val target = surface
                    // Both parameter sets, not one. The daemon frames every NAL separately, so
                    // `containsNal(unit, NAL_SPS)` was true on the SPS frame *itself* and started the
                    // decoder one frame early, with `pps == null` — which skipped the `csd-0`/`csd-1`
                    // block below and configured a bare format. The in-band clause keeps the fallback
                    // for a framing that delivers composite units, where the parameter sets travel
                    // inside the first buffer instead of ahead of it.
                    val haveParams = sps != null && pps != null
                    val inBand = type == -1 &&
                        containsNal(unit, NAL_SPS) && containsNal(unit, NAL_PPS)
                    if (target == null || !(haveParams || inBand)) {
                        dropped++
                        continue
                    }
                    codec = startDecoder(target, sps, pps)
                    dec = codec
                    Log.i(TAG, "decoder started, $dropped unit(s) dropped waiting for it")
                }

                if (type == NAL_SPS || type == NAL_PPS) {
                    // A repeat of the parameter sets, which the laptop sends ahead of every IDR.
                    // Queued as configuration rather than as data: this is also the path that
                    // carries a *changed* resolution, which happens when the laptop's monitor mode
                    // changes mid-stream, and the decoder reconfigures itself from it.
                    if (!feed(codec, unit, 0L, config = true)) break
                    continue
                }

                if (!sawKeyframe) {
                    val isKey = type == NAL_IDR || (type == -1 && containsNal(unit, NAL_IDR))
                    if (!isKey) {
                        dropped++
                        continue
                    }
                    sawKeyframe = true
                }

                if (type == NAL_SLICE || type == NAL_IDR || type == -1) {
                    val payload = if (prefix.isEmpty()) unit else join(prefix, unit)
                    prefix.clear()
                    prefixBytes = 0
                    if (!feed(codec, payload, pictures, config = false)) break
                    pictures++
                    if (!drain(codec, info)) break
                    if (!shown && videoW > 0) {
                        shown = true
                        setStatus(null)
                    }
                } else if (prefixBytes + unit.size <= MAX_PREFIX_BYTES) {
                    prefix.add(unit)
                    prefixBytes += unit.size
                } else {
                    // A cap, because holding these is only ever meant to bridge to the next
                    // picture. A stream of nothing but non-picture NALs would otherwise grow this
                    // list until the process died, and it would look like a memory leak rather
                    // than a stream that had stopped sending pictures.
                    Log.w(TAG, "dropping a non-picture unit: nothing to attach it to")
                    dropped++
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "decode loop ended: ${e.message}")
            setStatus("Stream ended: ${e.message}")
        } finally {
            runCatching { dec?.stop() }
            runCatching { dec?.release() }
            Log.i(TAG, "mirror-out ended after $pictures pictures, $dropped units dropped")
        }
    }

    /**
     * Configure a decoder against [target], with the parameter sets and the stream's own geometry.
     *
     * The width and height come from the SPS, not from what was asked for: the daemon encodes a
     * physical monitor at its *native* size and ignores the request, so this phone asks for 1600x720
     * and gets 1920x1080. A format that declares the wrong size is what a decoder allocates its
     * buffers from, so the number that matters is the stream's. `INFO_OUTPUT_FORMAT_CHANGED` still
     * has the last word — the crop rectangle there is what the letterbox uses — but only after the
     * decoder has already been configured and started, which is too late to be the only source.
     *
     * `csd-0` and `csd-1` are the SPS and PPS with their start codes, which is exactly the form they
     * arrive in. When they are not known — the fallback path for a framing that delivers composite
     * units — the format is left without them and the decoder takes them in-band from the first
     * buffer instead, which works but gives a device with a strict decoder no second chance.
     */
    private fun startDecoder(target: Surface, sps: ByteArray?, pps: ByteArray?): MediaCodec {
        // Created before the format, because one key in the format depends on what this particular
        // decoder supports.
        val dec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        val coded = sps?.let { spsFrameSize(it) }
        val (w, h) = coded ?: requestedSize()
        if (coded == null) {
            Log.w(TAG, "no readable SPS; configuring at the requested ${w}x$h instead")
        } else {
            Log.i(TAG, "the stream's SPS codes ${w}x$h")
        }
        val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h)
        if (sps != null && pps != null) {
            fmt.setByteBuffer("csd-0", ByteBuffer.wrap(sps))
            fmt.setByteBuffer("csd-1", ByteBuffer.wrap(pps))
        }
        // Ask the decoder not to buffer ahead. Mirroring is interactive, so a decoder holding three
        // pictures to smooth playback is trading away the only thing that matters here.
        //
        // Asked for only when the decoder advertises it, because the key is not a hint a decoder may
        // ignore. This phone's OMX.sprd.h264.decoder fails the OMX set — "decoder can not set
        // low-latency to 1 (err -1010)" — ACodec turns that into a configure error, and `configure`
        // throws CodecException ERROR_UNSUPPORTED (0xfffffc0e). That was this screen never showing a
        // single picture: the whole stream lost at setup for an optional latency hint.
        if (Build.VERSION.SDK_INT >= 30 && supportsLowLatency(dec)) {
            fmt.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }
        dec.configure(fmt, target, null, 0)
        dec.start()
        return dec
    }

    /** Whether [dec] actually implements low-latency mode, rather than rejecting the request. */
    @RequiresApi(30)
    private fun supportsLowLatency(dec: MediaCodec): Boolean = runCatching {
        dec.codecInfo.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC)
            .isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
    }.getOrDefault(false)

    /**
     * The coded frame size from an SPS NAL, or null if it cannot be parsed.
     *
     * Needed because the daemon encodes a physical monitor at its *native* size and ignores the size
     * asked for, so the requested geometry is not the stream's geometry — configuring a decoder
     * against the wrong one is what this reads the stream to avoid.
     */
    private fun spsFrameSize(sps: ByteArray): Pair<Int, Int>? = runCatching {
        val lead = when {
            sps.size >= 4 && sps[0] == Z && sps[1] == Z && sps[2] == Z && sps[3] == 1.toByte() -> 4
            sps.size >= 3 && sps[0] == Z && sps[1] == Z && sps[2] == 1.toByte() -> 3
            else -> 0
        }
        // Past the start code and the one-byte NAL header.
        val body = sps.copyOfRange(lead + 1, sps.size)
        // Undo emulation prevention: `00 00 03` in the byte stream is `00 00` in the RBSP. Skipping
        // this makes every field after the first such sequence come out wrong, which for an SPS means
        // a plausible-looking but incorrect size rather than an obvious failure.
        val rbsp = ByteArray(body.size)
        var n = 0
        var i = 0
        while (i < body.size) {
            if (i + 2 < body.size && body[i] == Z && body[i + 1] == Z && body[i + 2] == 3.toByte()) {
                rbsp[n++] = 0; rbsp[n++] = 0
                i += 3
            } else {
                rbsp[n++] = body[i]
                i++
            }
        }
        val r = BitReader(rbsp, n)
        val profile = r.u(8)
        r.u(8)
        r.u(8)
        r.ue()
        var chroma = 1
        if (profile in intArrayOf(100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135)) {
            chroma = r.ue()
            if (chroma == 3) r.u(1)
            r.ue()
            r.ue()
            r.u(1)
            if (r.u(1) == 1) {
                // Scaling lists have to be *read*, not skipped by a fixed width: each is a
                // variable-length run of se(v).
                val lists = if (chroma != 3) 8 else 12
                for (l in 0 until lists) {
                    if (r.u(1) == 1) {
                        var last = 8
                        var next = 8
                        val size = if (l < 6) 16 else 64
                        for (j in 0 until size) {
                            if (next != 0) next = (last + r.se() + 256) % 256
                            if (next != 0) last = next
                        }
                    }
                }
            }
        }
        r.ue()
        val poc = r.ue()
        if (poc == 0) {
            r.ue()
        } else if (poc == 1) {
            r.u(1)
            r.se()
            r.se()
            val cycle = r.ue()
            for (j in 0 until cycle) r.se()
        }
        r.ue()
        r.u(1)
        val wMbs = r.ue() + 1
        val hUnits = r.ue() + 1
        val frameMbsOnly = r.u(1)
        if (frameMbsOnly == 0) r.u(1)
        r.u(1)
        var cl = 0; var cr = 0; var ct = 0; var cb = 0
        if (r.u(1) == 1) {
            cl = r.ue(); cr = r.ue(); ct = r.ue(); cb = r.ue()
        }
        // Crop is counted in chroma samples for a subsampled format, which 4:2:0 is — the 1080 of a
        // 1920x1080 stream is 68 macroblock rows cropped by 4, and getting the units wrong yields 1088.
        val sx = if (chroma == 0) 1 else if (chroma == 3) 1 else 2
        val sy = if (chroma == 1) 2 else 1
        val cropX = if (chroma == 0) 1 else sx
        val cropY = (if (chroma == 0) 1 else sy) * (2 - frameMbsOnly)
        val w = wMbs * 16 - (cl + cr) * cropX
        val h = hUnits * 16 * (2 - frameMbsOnly) - (ct + cb) * cropY
        if (w in 16..8192 && h in 16..8192) w to h else null
    }.getOrNull()

    /** Just enough of a bit reader for the SPS fields above: fixed-width, ue(v) and se(v). */
    private class BitReader(private val b: ByteArray, private val len: Int) {
        private var at = 0
        private fun bit(): Int {
            if (at >= len * 8) throw IndexOutOfBoundsException("ran off the end of the SPS")
            val v = (b[at shr 3].toInt() shr (7 - (at and 7))) and 1
            at++
            return v
        }
        fun u(n: Int): Int {
            var v = 0
            for (i in 0 until n) v = (v shl 1) or bit()
            return v
        }
        fun ue(): Int {
            var zeros = 0
            while (bit() == 0) {
                zeros++
                // A run this long is not a legal codeword; it means the parse has desynchronised and
                // would otherwise spin to the end of the buffer.
                if (zeros > 31) throw IllegalStateException("malformed exp-Golomb code")
            }
            return if (zeros == 0) 0 else (1 shl zeros) - 1 + u(zeros)
        }
        fun se(): Int {
            val k = ue()
            return if (k % 2 == 1) (k + 1) / 2 else -(k / 2)
        }
    }

    /** False means the codec is unusable and the loop should end. */
    private fun feed(dec: MediaCodec, payload: ByteArray, index: Long, config: Boolean): Boolean {
        return try {
            val idx = dec.dequeueInputBuffer(INPUT_TIMEOUT_US)
            if (idx < 0) {
                // No input buffer within the timeout: the decoder is behind. Dropping is the
                // correct answer — see INPUT_TIMEOUT_US — and the picture recovers at the next
                // IDR. Losing a *configuration* buffer this way costs more, but not the stream:
                // the laptop repeats the parameter sets ahead of every IDR, so the next copy is
                // two seconds away. Worth a warning rather than a debug line, because if it
                // happens repeatedly the decoder is not consuming at all.
                if (config) {
                    Log.w(TAG, "no input buffer for the parameter sets")
                } else {
                    Log.d(TAG, "no input buffer; dropping a picture")
                }
                return true
            }
            val buf = dec.getInputBuffer(idx) ?: return true
            buf.clear()
            if (payload.size > buf.remaining()) {
                // Dropped rather than allowed to throw. A decoder sizes its input buffers from the
                // format, and this stream's real frame size comes from the laptop's monitor rather
                // than from anything declared here — so an unusually large keyframe on a large
                // screen can exceed it. `put` would throw BufferOverflowException, which this
                // function reports as a dead codec, ending a stream that was merely oversized for
                // one picture.
                Log.w(TAG, "a ${payload.size}-byte unit does not fit a ${buf.remaining()}-byte " +
                    "input buffer; dropping it")
                dec.queueInputBuffer(idx, 0, 0, 0, 0)
                return true
            }
            buf.put(payload)
            // A synthesised presentation timestamp. The wire carries none — framing is a length
            // and bytes, nothing else — and none is needed: there is no audio to synchronise
            // against and every picture is rendered as soon as it decodes. It does have to
            // increase, though, because a decoder handed a constant timestamp may treat pictures
            // as duplicates and drop them.
            val flags = if (config) MediaCodec.BUFFER_FLAG_CODEC_CONFIG else 0
            dec.queueInputBuffer(idx, 0, payload.size, index * 1_000_000L / FPS, flags)
            true
        } catch (e: Exception) {
            Log.w(TAG, "feeding the decoder failed: ${e.message}")
            false
        }
    }

    /** Render everything the decoder has ready. False means the codec is unusable. */
    private fun drain(dec: MediaCodec, info: MediaCodec.BufferInfo): Boolean {
        try {
            while (true) {
                val idx = dec.dequeueOutputBuffer(info, 0)
                if (idx >= 0) {
                    // `true` renders it into the Surface. There is no copy and no bitmap: the
                    // decoder writes straight into the SurfaceView's buffer, which is the whole
                    // reason a SurfaceView is used here rather than a TextureView.
                    dec.releaseOutputBuffer(idx, true)
                    continue
                }
                if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    onOutputFormat(dec.outputFormat)
                    continue
                }
                // Everything else — INFO_TRY_AGAIN_LATER, or the deprecated buffers-changed code
                // that no platform this app runs on still returns — means there is nothing to
                // render. Stop draining rather than spin: the next frame off the socket comes back
                // through here anyway.
                break
            }
        } catch (e: Exception) {
            Log.w(TAG, "draining the decoder failed: ${e.message}")
            return false
        }
        return true
    }

    /**
     * Take the real frame geometry from the decoder.
     *
     * The *crop* rectangle is used in preference to width and height, because a decoder reports
     * its buffer size, which is aligned up to the codec's macroblock grid — a 1920x1080 stream is
     * commonly reported as 1920x1088. Using that for the aspect ratio is an 0.7% error, which is
     * small but pointless when the correct numbers are right there.
     */
    private fun onOutputFormat(fmt: MediaFormat) {
        // Fetched by raw key name and defensively: the constants for these are API 33, this app
        // supports 26, and a decoder is allowed to omit them entirely.
        val cropW = runCatching { fmt.getInteger("crop-right") - fmt.getInteger("crop-left") + 1 }
            .getOrNull()
        val cropH = runCatching { fmt.getInteger("crop-bottom") - fmt.getInteger("crop-top") + 1 }
            .getOrNull()
        val w = cropW?.takeIf { it > 0 } ?: runCatching { fmt.getInteger(MediaFormat.KEY_WIDTH) }
            .getOrDefault(0)
        val h = cropH?.takeIf { it > 0 } ?: runCatching { fmt.getInteger(MediaFormat.KEY_HEIGHT) }
            .getOrDefault(0)
        if (w <= 0 || h <= 0) return
        if (w == videoW && h == videoH) return
        videoW = w
        videoH = h
        Log.i(TAG, "the laptop is sending ${w}x$h")
        runOnUiThread { applyLetterbox() }
    }

    /**
     * Size the SurfaceView to the frame's aspect ratio inside the black parent.
     *
     * This is the letterbox promised in the class note. The largest rectangle with the video's
     * aspect ratio that fits the window, centred; the leftover is the parent's black background.
     */
    private fun applyLetterbox() {
        val vw = videoW
        val vh = videoH
        if (vw <= 0 || vh <= 0) return
        val pw = root.width
        val ph = root.height
        // Before the first layout pass the parent has no size. Nothing to do: this runs again from
        // the layout listener, which is why the listener exists.
        if (pw <= 0 || ph <= 0) return

        val scale = minOf(pw.toDouble() / vw, ph.toDouble() / vh)
        val w = (vw * scale).toInt().coerceAtLeast(1)
        val h = (vh * scale).toInt().coerceAtLeast(1)

        val lp = video.layoutParams as FrameLayout.LayoutParams
        // Only assign when something actually changed. `setLayoutParams` requests a layout pass,
        // the layout pass calls the listener that calls this, and without this guard that is an
        // infinite loop that pegs the main thread.
        if (lp.width == w && lp.height == h) return
        lp.width = w
        lp.height = h
        lp.gravity = Gravity.CENTER
        // The pan clamp is expressed in view pixels, so a new letterbox size invalidates it. Re-applied
        // after the layout lands rather than here, because the view's width is still the old one at this
        // point — clamping against it would let the pan sit outside the new bounds until the next nudge.
        video.post { if (::stick.isInitialized) applyZoom() }
        video.layoutParams = lp
    }

    /**
     * The frame size to ask the laptop for: this panel's pixels, in landscape.
     *
     * Capped by total pixels rather than by the longest edge, the same budget and the same
     * reasoning as [OrbitMirrorService] — the constraint is throughput per frame, not any single
     * dimension. Both values are made even because H.264 chroma is subsampled 2x2 and an odd
     * dimension is not representable; for a virtual monitor the daemon pins both axes to exactly
     * what is asked for, so an odd number here becomes a negotiation failure there.
     */
    private fun requestedSize(): Pair<Int, Int> {
        val metrics = DisplayMetrics()
        @Suppress("DEPRECATION")
        (getSystemService(WINDOW_SERVICE) as WindowManager).defaultDisplay.getRealMetrics(metrics)
        val longEdge = maxOf(metrics.widthPixels, metrics.heightPixels)
        val shortEdge = minOf(metrics.widthPixels, metrics.heightPixels)
        val budget = 1920.0 * 1080.0
        val pixels = longEdge.toDouble() * shortEdge.toDouble()
        val scale = if (pixels > budget) Math.sqrt(budget / pixels) else 1.0
        val w = ((longEdge * scale).toInt() and -2).coerceAtLeast(2)
        val h = ((shortEdge * scale).toInt() and -2).coerceAtLeast(2)
        return w to h
    }

    /**
     * The NAL type of [unit] if it is exactly one start-code-led NAL, or -1.
     *
     * The single-NAL test is what makes the misclassification impossible. Returning type 7 for a
     * composite unit that merely *begins* with an SPS would put a whole access unit — parameter
     * sets, SEI and a picture — into `csd-0`, and a decoder handed that either refuses to
     * configure or configures and then renders nothing. Better to call such a unit unclassified
     * and let it through as picture data.
     */
    private fun singleNalType(unit: ByteArray): Int {
        val lead = when {
            unit.size >= 4 && unit[0] == Z && unit[1] == Z && unit[2] == Z && unit[3] == 1.toByte() -> 4
            unit.size >= 3 && unit[0] == Z && unit[1] == Z && unit[2] == 1.toByte() -> 3
            else -> return -1
        }
        if (unit.size <= lead) return -1
        // Any further start code means more than one NAL in here.
        if (findStartCode(unit, lead) >= 0) return -1
        return unit[lead].toInt() and 0x1f
    }

    /** Whether [unit] contains a NAL of [type] anywhere in it. */
    private fun containsNal(unit: ByteArray, type: Int): Boolean {
        var at = findStartCode(unit, 0)
        while (at >= 0) {
            // `at` is the index of the first zero; the type byte follows `00 00 01`.
            val payload = at + 3
            if (payload < unit.size && (unit[payload].toInt() and 0x1f) == type) return true
            at = findStartCode(unit, payload)
        }
        return false
    }

    /**
     * Index of the first `00 00 01` at or after [from], or -1.
     *
     * Deliberately matching the three-byte form only. A four-byte start code *contains* a
     * three-byte one, so this finds both, and the extra leading zero is never the byte anything
     * here cares about — the type byte is always the one after `00 00 01`. The daemon's scanner
     * had to be more careful because it was cutting the stream at these boundaries and a
     * one-byte-off cut produced 8-byte frames; nothing here cuts anything.
     */
    private fun findStartCode(unit: ByteArray, from: Int): Int {
        var i = maxOf(from, 0)
        while (i + 2 < unit.size) {
            if (unit[i] == Z && unit[i + 1] == Z && unit[i + 2] == 1.toByte()) return i
            i++
        }
        return -1
    }

    /** One buffer out of the held-back units and the picture they belong in front of. */
    private fun join(prefix: List<ByteArray>, last: ByteArray): ByteArray {
        val out = ByteArray(prefix.sumOf { it.size } + last.size)
        var at = 0
        for (part in prefix) {
            part.copyInto(out, at)
            at += part.size
        }
        last.copyInto(out, at)
        return out
    }

    /** Null hides the line, for once there is a picture to look at instead. */
    private fun setStatus(text: String?) {
        runOnUiThread {
            if (text == null) {
                status.visibility = android.view.View.GONE
            } else {
                status.visibility = android.view.View.VISIBLE
                status.text = text
            }
        }
    }
}
