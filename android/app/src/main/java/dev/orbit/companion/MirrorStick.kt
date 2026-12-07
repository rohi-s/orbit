package dev.orbit.companion

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.view.MotionEvent
import android.view.View
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.sign

/**
 * The joystick on the mirroring view.
 *
 * ## Why a stick and not a pad
 *
 * *"for the mirroring, its for the pointer to move around. it can be trackpad as well, but that would
 * take a lot of space."* The mirror view is showing the laptop's whole screen; anything that takes a
 * third of it to hold a finger is competing with the thing you came to look at. A stick occupies a
 * corner and never needs to be bigger, because deflection — not travel — is what it reports.
 *
 * ## Why it is needed at all, when POINTER mode already exists
 *
 * That mode *warps*: it puts the laptop's pointer wherever you tapped. Excellent for hitting a button,
 * useless for the things a pointer is otherwise for — nudging a slider, resting on a menu, dragging a
 * selection edge — because the target is smaller than a fingertip once a 1920-wide screen is scaled into
 * a phone. This sends **relative** motion, so the pointer moves rather than jumps, and precision comes
 * from time instead of from touch accuracy.
 *
 * ## The three modes
 *
 * Pointer and scroll always; **pan only while the view is zoomed**, because at 1× the picture already
 * shows the whole laptop screen and there is nothing to pan — see [modes], which the host narrows and
 * widens as the zoom changes. Scroll was not in the original specification and needed nothing new: the
 * wheel path was already built for the two-finger gesture, and the spec allowed it — *"or aanythign else
 * that if we find anything suitable"*.
 *
 * ## Why it looks like the bar next to it
 *
 * The colours here are the mirror view's chrome palette, not this view's own: a dark translucent plate, a
 * hairline edge, and the accent on the knob. Before the chrome rebuild the stick was a white disc with a
 * white knob, which was the only thing on that screen that looked like that. The accent carries the same
 * meaning as it does on the mode cell in the bar — this control is live — and the knob is the one part
 * that moves, so it is the part that should be coloured.
 *
 * ## Deflection, not travel
 *
 * The knob reports a fraction of its radius, and the *host* turns that into motion once per frame. That
 * is the difference between a stick and a pad: a pad's output is how far the finger moved, so it stops
 * when the finger stops; a stick's output is where the finger is being held, so a corner of this view
 * can drive the pointer across the whole laptop screen. It is also why the dead zone matters — without
 * one, a thumb resting on the knob creeps.
 */
class MirrorStick(context: Context) : View(context) {

    enum class Mode { POINTER, SCROLL, PAN }

    /**
     * Which modes the tap cycles through, set by the host.
     *
     * A list rather than the whole enum, because **PAN only exists when the view is zoomed** — at 1× the
     * picture already shows the whole laptop screen and there is nothing to pan. Offering a mode that
     * visibly does nothing is worse than not offering it, which is the same reason pan was left out
     * entirely until zoom existed. The host adds and removes it as the zoom changes.
     */
    var modes: List<Mode> = listOf(Mode.POINTER, Mode.SCROLL)
        set(value) {
            field = if (value.isEmpty()) listOf(Mode.POINTER) else value
            // If the current mode just disappeared — zoom went back to 1× while panning — fall back
            // rather than keep reporting a mode the host no longer honours.
            if (mode !in field) {
                mode = field.first()
                onModeChange?.invoke(mode)
            }
            invalidate()
        }

    var mode = Mode.POINTER
        private set

    /**
     * Called every [tickMs] while the knob is held away from centre.
     *
     * `x` and `y` are −1..1 fractions of the knob's travel, already dead-zoned and eased. The host
     * decides what a deflection is worth, because only the host knows the frame scale.
     */
    var onDeflect: ((x: Float, y: Float, mode: Mode) -> Unit)? = null

    /** Called when the mode changes, so the host can relabel anything outside this view. */
    var onModeChange: ((Mode) -> Unit)? = null

    private val density = context.resources.displayMetrics.density
    private val tickMs = 16L

    private var knobX = 0f
    private var knobY = 0f
    private var held = false
    /** Ring radius in pixels, set at layout. */
    private var ring = 0f

    // The same four values the bar next to this uses, spelled again rather than shared: a Paint wants
    // a colour, and reaching into the activity's companion from a view it is drawn beside would tie a
    // reusable control to one screen for the sake of four constants.
    private val base = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.FILL
        color = Color.argb(150, 14, 14, 18)
    }
    private val edge = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        // A hairline, where this used to be 1.5 dp of half-opaque white. The ring is a boundary, not a
        // frame — the same rule the popup's Deck states for its buttons.
        strokeWidth = 1f * density
        color = Color.argb(56, 255, 255, 255)
    }
    private val knob = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.FILL
        // The one Orbit accent, dark-surface variant, as in `ui/Theme.kt` and the panel.
        color = Color.argb(255, 0xA7, 0x8B, 0xFA)
    }
    private val label = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.argb(255, 0x17, 0x15, 0x1B)
        textAlign = Paint.Align.CENTER
        textSize = 9f * density
        isFakeBoldText = true
    }

    private val tick = object : Runnable {
        override fun run() {
            if (!held) return
            val (fx, fy) = eased()
            if (fx != 0f || fy != 0f) onDeflect?.invoke(fx, fy, mode)
            postDelayed(this, tickMs)
        }
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        // The knob travels inside the ring, so the usable radius is the ring minus the knob.
        ring = (minOf(w, h) / 2f) - (KNOB_DP * density)
    }

    /**
     * The deflection, dead-zoned and squared.
     *
     * Squared rather than linear because one stick has to serve two jobs: placing a pointer within a
     * few pixels, and crossing a 1920-wide screen. A linear response makes the first impossible at any
     * gain that makes the second bearable. Squaring keeps the small deflections small and leaves the
     * top of the range as fast as before — the standard curve for exactly this reason.
     *
     * The dead zone is not politeness either: a thumb resting on the knob reads a few pixels off centre,
     * and without a floor the pointer creeps whenever the stick is touched and not moved.
     */
    private fun eased(): Pair<Float, Float> {
        val r = hypot(knobX, knobY)
        if (ring <= 0f || r <= 0f) return 0f to 0f
        val n = (r / ring).coerceIn(0f, 1f)
        if (n < DEAD_ZONE) return 0f to 0f
        // Re-scaled so the dead zone does not cost range: just past the floor is just above zero.
        val live = ((n - DEAD_ZONE) / (1f - DEAD_ZONE)).coerceIn(0f, 1f)
        val curved = live * live
        // Direction from the raw offsets, magnitude from the curve.
        return (knobX / r) * curved to (knobY / r) * curved
    }

    /**
     * Where the finger went down, and whether this touch could still turn out to be the mode tap.
     *
     * ## The bug this replaced
     *
     * *"only works well when clicked on outer circle, sliding from inner circle just presses the
     * button."* ACTION_DOWN inside [CENTRE_DP] used to cycle the mode and return at once, so that touch
     * never grabbed the stick — and the centre is exactly where the knob sits and where a thumb lands.
     * Pressing the outer ring worked only because it skipped that branch.
     *
     * Now a touch that starts in the centre is **undecided**: it becomes a drag the moment it travels
     * past the platform's touch slop, and a mode tap only if it lifts without having done so. The stick
     * does not deflect while undecided, so a tap cannot nudge the pointer on its way to changing mode.
     * A touch that starts on the ring deflects immediately, as before.
     */
    private var downX = 0f
    private var downY = 0f
    private var maybeTap = false
    private val slop = android.view.ViewConfiguration.get(context).scaledTouchSlop.toFloat()

    override fun onTouchEvent(ev: MotionEvent): Boolean {
        val cx = width / 2f
        val cy = height / 2f
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                // The parent is the mirror surface, which turns a touch into a tap on the laptop. Without
                // this the stick would drive the pointer and click at the same time.
                parent?.requestDisallowInterceptTouchEvent(true)
                downX = ev.x
                downY = ev.y
                maybeTap = hypot(ev.x - cx, ev.y - cy) < CENTRE_DP * density
                if (!maybeTap) startHold(ev.x - cx, ev.y - cy)
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                if (maybeTap && hypot(ev.x - downX, ev.y - downY) > slop) {
                    // It was a drag from the knob after all. Grabbing at the current point, not the down
                    // point, so the knob does not jump back to where the finger started.
                    maybeTap = false
                    startHold(ev.x - cx, ev.y - cy)
                } else if (held) {
                    grab(ev.x - cx, ev.y - cy)
                }
                return true
            }
            MotionEvent.ACTION_UP -> {
                if (maybeTap) {
                    // A tap on the knob: the one gesture left for changing mode, and it no longer costs
                    // the stick its most natural starting point.
                    maybeTap = false
                    val i = modes.indexOf(mode)
                    mode = modes[(if (i < 0) 0 else i + 1) % modes.size]
                    onModeChange?.invoke(mode)
                    performClick()
                }
                letGo()
                return true
            }
            MotionEvent.ACTION_CANCEL -> {
                maybeTap = false
                letGo()
                return true
            }
        }
        return true
    }

    override fun performClick(): Boolean {
        super.performClick()
        return true
    }

    private fun startHold(dx: Float, dy: Float) {
        held = true
        grab(dx, dy)
        removeCallbacks(tick)
        post(tick)
    }

    private fun letGo() {
        held = false
        removeCallbacks(tick)
        knobX = 0f
        knobY = 0f
        invalidate()
    }

    /** Clamp the knob inside the ring. */
    private fun grab(dx: Float, dy: Float) {
        val r = hypot(dx, dy)
        if (ring > 0f && r > ring) {
            knobX = dx / r * ring
            knobY = dy / r * ring
        } else {
            knobX = dx
            knobY = dy
        }
        invalidate()
    }

    override fun onDetachedFromWindow() {
        // A posted tick outlives the view and would call back into a dead host.
        removeCallbacks(tick)
        super.onDetachedFromWindow()
    }

    override fun onDraw(canvas: Canvas) {
        val cx = width / 2f
        val cy = height / 2f
        val outer = minOf(width, height) / 2f - density
        canvas.drawCircle(cx, cy, outer, base)
        canvas.drawCircle(cx, cy, outer, edge)
        canvas.drawCircle(cx + knobX, cy + knobY, KNOB_DP * density, knob)
        // The mode, on the knob itself. One letter, because the knob is 22 dp across and the point is
        // recognition rather than reading.
        canvas.drawText(
            when (mode) {
                Mode.POINTER -> "P"
                Mode.SCROLL -> "S"
                Mode.PAN -> "\u2725"
            },
            cx + knobX,
            cy + knobY + 3.2f * density,
            label,
        )
    }

    private companion object {
        const val KNOB_DP = 22f
        /**
         * Radius, from the centre, inside which a touch *may* be the mode tap. Only a touch that also lifts
         * without moving is one — see [maybeTap].
         */
        const val CENTRE_DP = 22f
        /** Fraction of travel that reports nothing. */
        const val DEAD_ZONE = 0.14f
    }
}

/** Sign-preserving floor, for a scroll accumulator. */
internal fun towardZero(v: Float): Int = (abs(v).toInt()) * sign(v).toInt()
