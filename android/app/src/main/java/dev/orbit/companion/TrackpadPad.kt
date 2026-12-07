package dev.orbit.companion

import android.content.Context
import android.graphics.Color
import android.graphics.Outline
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.ViewOutlineProvider
import android.widget.FrameLayout
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.hypot
import kotlin.math.sqrt

/**
 * The trackpad surface itself — the pad, its right-edge scroll strip, the click band, the joystick, and
 * every gesture rule.
 *
 * The joystick ([Joystick]) is here for the same reason as everything else: this class owns both
 * send paths and every rule about what a touch means, so a joystick built in a host would have needed a
 * second copy of both. Being here it appears in the standalone activity, the app's Trackpad tab and the
 * full-screen mode at once — and it took the arrow/Home/End key row out of all three, which is what it
 * was for.
 *
 * Extracted from [TrackpadActivity] so the same tested behaviour can appear in three places: the
 * standalone activity, the app's Trackpad tab, and a full-screen mode. The alternative was rebuilding the
 * gestures in Compose for the tab, and that would have quietly lost the parts that took the longest to get
 * right — the double-tap drag, the Hold latch, the 48dp strip with its 12dp notch, `Rev`, and the notch
 * coalescing. Every rule below is moved across unchanged rather than reinterpreted, which is the whole
 * point of doing it this way.
 *
 * The class owns only the pad. Status text, the button rows, the key rows and the text field belong to
 * whatever hosts it, which is why they arrive as callbacks ([onStatus], [onHoldChanged]) rather than views.
 *
 * ## One addition the extraction made necessary
 *
 * `requestDisallowInterceptTouchEvent(true)` on every ACTION_DOWN. The standalone activity never needed it
 * — its root is deliberately not a scrolling container, for exactly this reason. Inside the app's Trackpad
 * tab the pad sits under a horizontal pager, which would otherwise claim any rightward drag: moving the
 * pointer right would swipe to the next tab and the pad would be unusable. Compose's `AndroidViewHolder`
 * forwards the call, so this is what makes the embedded pad possible. It is a no-op in the activity.
 */
class TrackpadPad(context: Context) : FrameLayout(context) {

    companion object {
        private const val TAG = "OrbitTrackpad"

        /**
         * evdev button codes, mirroring `BTN_LEFT`/`BTN_RIGHT`/`BTN_MIDDLE` in
         * `daemon/src/stream/input.rs`. The plugin passes `button` straight to
         * `NotifyPointerButton`, so these are the numbers the wire carries — not Android's
         * `MotionEvent.BUTTON_*`, which are a bitmask and would silently mean something else.
         */
        const val BTN_LEFT = 0x110
        const val BTN_RIGHT = 0x111
        const val BTN_MIDDLE = 0x112

        /**
         * X11 keysyms. The `key` op takes a **keysym**, not an Android keycode: the laptop calls
         * `NotifyKeyboardKeysym` because `keyd` remaps evdev codes below the compositor while
         * injection lands above it, so keycodes are asymmetric with physical keys there.
         *
         * Passing an Android keycode instead would be the worst kind of wrong — `KEYCODE_ENTER`
         * is 66, which is a valid keysym (`B`), so Enter would type a letter rather than fail.
         * These are the canonical values from `keysymdef.h`, verified against `xev` on the laptop.
         */
        const val KS_BACKSPACE = 0xFF08
        const val KS_TAB = 0xFF09
        const val KS_RETURN = 0xFF0D
        const val KS_ESCAPE = 0xFF1B
        const val KS_LEFT = 0xFF51
        const val KS_UP = 0xFF52
        const val KS_RIGHT = 0xFF53
        const val KS_DOWN = 0xFF54
        const val KS_HOME = 0xFF50
        const val KS_END = 0xFF57
        const val KS_PAGE_UP = 0xFF55
        const val KS_PAGE_DOWN = 0xFF56
        /** Super_L. The GNOME overview is unreachable otherwise, and no gesture can express it. */
        const val KS_SUPER_L = 0xFFEB

        /**
         * Control_L, sent as a bracket around another keysym — see [ctrlKey].
         *
         * The only keysym here that is ever held rather than tapped, which is why it is the one that
         * must go down the critical path: a lost release leaves Ctrl stuck down on the laptop, where
         * every subsequent keystroke becomes a shortcut and the phone has nothing left that could lift
         * it. That is the same failure the class note describes for a held mouse button.
         */
        const val KS_CONTROL_L = 0xFFE3

        /**
         * The other two modifiers, and they exist for the same reason [KS_CONTROL_L] does: they are
         * *held*, not tapped.
         *
         * Alt_L and Shift_L, from `keysymdef.h`. Left rather than right in every case, arbitrarily and
         * consistently: a compositor treats the pair as one modifier, and picking the left one
         * everywhere means a latch can never be left down on the twin nobody is watching.
         *
         * All three, plus [KS_SUPER_L], can be **latched** — pressed and left pressed until asked
         * otherwise ([toggleModifier]) — which is what makes them different from every other keysym here
         * and why [releaseAll] has to know about them.
         */
        const val KS_ALT_L = 0xFFE9
        const val KS_SHIFT_L = 0xFFE1

        /**
         * How often coalesced motion is flushed, at most.
         *
         * A phone panel reports touches at 60–240 Hz and every raw sample sent as its own packet
         * would be a JSON object plus TLS framing per sample — and the laptop drops everything
         * past 500 events/s (`MAX_EVENTS_PER_SEC`), so at 240 Hz a two-finger drag would be
         * refused rather than merely wasteful. Summing the deltas between flushes loses nothing:
         * relative motion is additive, so one 16 ms packet moves the pointer exactly as far as
         * the samples it replaces.
         */
        private const val MOTION_INTERVAL_MS = 16L

        /** Below this much travel a touch is still a tap, not a move. In dp, so it is a distance
         *  on the glass rather than a pixel count that shrinks on a denser panel. */
        private const val TAP_SLOP_DP = 10f

        /** Longer than this and a stationary touch is not a tap any more. */
        private const val TAP_MS = 250L

        /** How long a stationary finger must stay down to become a held-button drag. */
        private const val LONG_PRESS_MS = 400L

        /**
         * How long after a tap a second press still counts as a double-tap.
         *
         * Every desktop trackpad and every phone launcher uses roughly this window, and Android's own
         * `ViewConfiguration.getDoubleTapTimeout()` is 300ms, so it is the number fingers already expect.
         */
        private const val DOUBLE_TAP_MS = 300L

        /** Two-finger travel per scroll notch. */
        private const val SCROLL_NOTCH_DP = 20f

        /**
         * Width of the scroll strip down the right edge of the pad.
         *
         * 48 dp is Android's own minimum touch target, and it is the floor rather than a
         * preference here: a strip narrower than the pad of a thumb is a strip that gets missed,
         * and a missed strip is a pointer move instead of a scroll — the loudest possible failure,
         * because the pointer jumps somewhere unintended.
         *
         * It is also the ceiling. Measured on the target phone (`adb shell wm size` 720x1600,
         * `wm density` override 280, so density 1.75): the screen is 411 dp wide and the pad is
         * about 387 dp of that once the root's 12 dp of padding is off each side. 48 dp is an
         * eighth of it. Any wider and it starts eating the part of the pad a thumb actually lands
         * on; any narrower and it stops being reachable without looking down at the phone.
         */
        private const val STRIP_DP = 48f

        /**
         * Strip travel per scroll notch. Deliberately shorter than [SCROLL_NOTCH_DP].
         *
         * The two gestures have different budgets. A two-finger drag can be lifted and repeated
         * anywhere on the pad, so 20 dp a notch costs nothing. The strip is one stroke down its own
         * height, measured at 721 px = 412 dp on the target phone (`uiautomator dump` reports the
         * pad frame as `[21,110][699,831]`), and at 20 dp that whole stroke would be only 20
         * notches — under a screen of text — so reaching the end of a long page would take a dozen
         * strokes and the strip would read as broken rather than merely slow. At 12 dp one stroke
         * is 34 notches, which is about what one flick of a mouse wheel does.
         */
        private const val STRIP_NOTCH_DP = 12f

        /**
         * The pad, and the strip at rest and under a finger.
         *
         * The strip is only a shade off the pad on purpose. It has to be findable without looking
         * down at the phone — the whole posture of this screen is eyes-on-the-laptop — but this
         * project is not in its UI phase, and a bright band down the edge would be the loudest
         * thing in the entire app. The darker `ACTIVE` shade under the finger is the only
         * confirmation that the strip, rather than the pad, took the touch; without it a strip
         * drag that missed by 2 dp looks exactly like a strip drag that the laptop ignored, and
         * those two have completely different fixes.
         */
        /**
         * The pad, lighter and cooler than before.
         *
         * Asked for after the first version read as a flat grey slab: "make it more futuristic and maybe
         * more visible, or make it more lighter in look". A near-white surface with a faint violet cast
         * gives the glow something to sit on — the previous #E8EAF0 was dark enough that violet light on
         * it turned muddy rather than bright.
         */
        private const val PAD_COLOR = "#F4F3FA"
        private const val STRIP_COLOR = "#E4E2F0"
        private const val STRIP_COLOR_ACTIVE = "#C9C3E8"

        /**
         * Height of the click band along the bottom of the pad.
         *
         * 56dp: comfortably over the 48dp touch-target floor, and about the proportion a laptop's own
         * click zone occupies — enough to hit without looking, not enough to steal pad area worth having.
         */
        private const val CLICK_BAND_DP = 56f

        /**
         * The hairline between the three zones.
         *
         * One pixel of a slightly darker pad colour, not a border and not a Material divider. The whole
         * point is that the band reads as *part of the pad* with a seam in it, the way a real trackpad
         * does — a drawn line with contrast would make it three buttons again, which is what the user
         * asked to get rid of.
         */
        /**
         * The seam between the click zones.
         *
         * Reported as not appearing at all, and it was 1px of a colour two shades from the pad — below
         * the threshold where a hairline reads on a 1.75-density panel at arm's length. Now 2px with real
         * contrast, and inset from the top and bottom so it reads as a division in a surface rather than a
         * border between three tiles. That inset is the detail that keeps it from looking like buttons
         * again, which was the original point.
         */
        private const val SEAM_COLOR = "#B9B4D0"
        private const val SEAM_INSET_DP = 9f
        private const val CLICK_PRESSED_COLOR = "#E3E0F2"

        /**
         * Radius of the glow under a finger.
         *
         * 34dp is a little wider than a fingertip's contact patch, so the glow reads as light under the
         * finger rather than as a dot beside it — the finger itself hides the centre, which is why the
         * gradient is brightest there and why a smaller radius looks like nothing at all.
         */
        private const val GLOW_DP = 52f

        /**
         * The glow, rebuilt after the first version was reported as barely visible.
         *
         * Three changes, and the first two are why it was invisible rather than merely faint: the radius
         * was 34dp, which a fingertip almost entirely covers, so the only part left showing was the
         * dimmest outer edge of the gradient; and alpha 0x38 on a light grey pad is a few percent of
         * contrast. Now 52dp with a bright core, so the light spills well past the finger where it can
         * actually be seen.
         *
         * Three stops rather than two: a hard falloff reads as a flat disc, and the mid stop is what makes
         * it look like light rather than a shape.
         */
        private const val GLOW_CORE = "#B87C3AED"
        private const val GLOW_MID = "#5A8B5CF6"
        private const val GLOW_EDGE = "#007C3AED"

        /**
         * A ring that expands from each new touch and fades.
         *
         * The "futuristic" half of what was asked for, and it costs one extra circle per pointer: a
         * stroked ring that grows past the glow and fades out over ~320ms. It reads as a response to the
         * touch rather than a permanent decoration, which is also why it is tied to DOWN rather than to
         * every MOVE — a ring per move event would be a shimmer, and a shimmer is what had to be rejected
         * on frame cost.
         */
        private const val RING_MAX_DP = 84f
        private const val RING_COLOR = "#8BA78BFA"

        // ── the dark, frosted palette ────────────────────────────────────────────────────────────
        //
        // Values chosen against the app's own surface (#17151b) rather than by taste: the pad has to
        // read as a distinct pane of glass sitting on it, so it is a few points lighter with a violet
        // cast, and everything drawn on it goes *up* in luminance instead of down.
        private const val PAD_COLOR_DARK = "#2A2536"
        private const val STRIP_COLOR_DARK = "#332C42"
        private const val STRIP_ACTIVE_DARK = "#463A5E"
        private const val SEAM_COLOR_DARK = "#6E5F94"
        private const val CLICK_PRESSED_DARK = "#3B3350"
        /** Near-white at the centre: light through glass, not violet paint on a dark board. */
        private const val GLOW_CORE_DARK = "#D8EFE9FF"
        private const val GLOW_MID_DARK = "#6AA78BFA"
        private const val RING_COLOR_DARK = "#C4C4B5FF"

        /** Where the reverse-scroll choice lives. Same shape as every other preference in this
         *  app: one `orbit-*` file per feature, `MODE_PRIVATE`, read on entry and written on
         *  change (`OrbitClient`, `OrbitFindMe`, `OrbitScreenGuard`, …). */
        private const val PREFS = "orbit-trackpad"
        private const val KEY_REVERSE_SCROLL = "reverse_scroll"

        /**
         * Pointer acceleration curve: `gain = BASE + SLOPE * speed`, clamped at [GAIN_MAX], where
         * speed is in **dp per millisecond**.
         *
         * Why a curve rather than a constant. The pad is about 350 dp tall and the laptop is 1920
         * logical pixels wide, so a fixed gain has to choose which half of the job to fail at: at
         * 1.0 the pointer is precise but crossing the screen takes three swipes, and at 3.0 one
         * swipe crosses the screen but landing on a 24 px close button is luck. Real trackpads
         * solve this by making gain a function of speed, and so does this: a slow, deliberate drag
         * runs near 1:1 for aiming, a flick runs at [GAIN_MAX] for travel.
         *
         * Speed is normalised to dp/ms rather than px/ms so the knee of the curve sits at the same
         * *physical* finger speed on any panel; the gain is then applied to the raw pixel deltas,
         * because a raw phone pixel is already close to a laptop pixel in physical size and
         * converting the deltas themselves to dp would make the whole pad feel sluggish.
         *
         * BASE is deliberately under 1.0. A barely-moving finger should move the pointer *less*
         * than 1:1 — that is what makes single-pixel aiming possible at all.
         */
        private const val GAIN_BASE = 0.85
        private const val GAIN_SLOPE = 1.4
        private const val GAIN_MAX = 3.0

        /**
         * Scroll direction: two fingers down scrolls the content down, so the content follows the
         * fingers the way it does everywhere else on a phone.
         *
         * Measured on the laptop with `xev`: `scroll` with a **negative** `steps` on axis 0
         * arrives as X11 button 4 (wheel up), which moves a document's view towards its start —
         * i.e. the content appears to move down. So fingers moving down (positive dy in view
         * coordinates) must send negative steps. Inverting this is a one-line sign change here.
         */
        private const val SCROLL_STEPS_SIGN = -1

        // ── the joystick ─────────────────────────────────────────────────────────────────────────
        //
        // Four rings from the centre — dead zone · arrows · Home/End/PgUp/PgDn · Ctrl+ those — in
        // place of the arrow/Home/End key row, which is gone because it said the same thing worse.
        //
        // Only the first two are drawn at rest. The outer pair blooms out when a finger lands and
        // collapses again when it lifts, which is what makes the rings large without the resting control
        // being large: asked for in those words — "only show the inner circle and the arrow circle, but
        // other two circle only appear on the screen ... and then hide once released".
        //
        // The ground they bloom over is **not reserved**. The joystick's view is the size of the resting
        // circle and the expansion is drawn past its own edges — over the click band above it and over
        // whatever is under the card below — which is the only arrangement that is both centred and
        // free: reserving the expanded circle instead centres the resting one in 48 dp of air it needs
        // for a fraction of a second, and reserving the resting circle plus only the *downward* half of
        // the expansion buys the space back by pushing the circle high in its card, which is exactly
        // what "in portrait the joystick doesnt look centered vertically within its card. there is
        // space below it" was about. Spilling symmetrically is neither. See [Joystick.spillsPastBounds].

        /**
         * Ring boundaries as fractions of the **expanded** radius, so the geometry is identical at
         * every size the three hosts hand the joystick.
         *
         * [J_ARROW_FRACTION] does double duty: it is the arrow ring's outer edge *and* the resting
         * footprint, since at rest the arrow ring is the outermost thing drawn. That is also the
         * hit-test boundary for accepting a press at all — see `onTouchEvent`.
         *
         * Chosen from what a finger has to be able to do rather than by look:
         *
         * * **The dead zone is a target, not a gap.** It is where a cancel has to land and where the
         *   double-tap Enter has to land, so it is sized as one: 0.28 of the 120 dp expanded radius is
         *   34 dp, a 67 dp circle, comfortably past Android's 48 dp minimum.
         * * **The arrow ring is the widest band** — 0.28→0.60, 38 dp of radius at full size — because it
         *   is four buttons that get tapped, and because every gesture heading further out crosses it.
         * * The outer pair get 0.60→0.86 and 0.86→1.0, 31 dp and 17 dp. They are aimed at rather than
         *   tapped, and the outermost has no ceiling anyway.
         *
         * The outer ring has **no ceiling**: past 0.86 is Ctrl+ for ever, including well outside the
         * view's bounds, which the gesture still receives because it captured the touch. A bounded
         * outermost ring would mean an enthusiastic push landed in nothing at all, and "nothing
         * happened" is a worse surprise than a Ctrl+ the highlight was showing the whole time.
         */
        private const val J_DEAD_FRACTION = 0.28f
        private const val J_ARROW_FRACTION = 0.60f
        private const val J_OUTER_FRACTION = 0.86f

        /**
         * Expanded diameter: cap, floor, and the share of the offered height the whole control may take.
         *
         * 240 dp at the cap, against 176 dp for the first version which drew all four rings at rest.
         * The rings grew 36% in radius while the *resting* footprint shrank from 176 dp to 144 dp, which
         * is the whole point of the outer pair being transient — the control is calm at rest and large
         * under a finger.
         *
         * **This is the diameter of the bloom, not of the space it costs.** In portrait the joystick
         * reserves its 144 dp resting footprint and draws the rest outside its own bounds, so the pad
         * pays for the calm size and not for the loud one — see [Joystick.spillsPastBounds]. Measured on
         * the target phone: reserving the whole 240 dp square cost the pad 264 dp of height for a 144 dp
         * control; reserving the footprint costs 168 dp, and the 96 dp goes back to the pad.
         *
         * **The floor is set by landscape, and only by landscape.** In portrait the cap binds and nothing
         * else matters. Rotated, `TrackpadPad` is 314 dp tall on this phone, and once the click band, the
         * margins and [J_PAD_FLOOR_DP] are out of it there are 114 dp left for the control — a 142 dp
         * joystick. At the first floor of 160 dp it therefore **disappeared in landscape**, measured on
         * the device, and that is a regression rather than a graceful degradation: the arrow keys it
         * replaced are gone from the keys panel, so landscape would have had no way to send an arrow at
         * all.
         *
         * So 136 dp, which changes portrait by nothing at all because the 240 dp cap binds there. A
         * 142 dp joystick has a 40 dp dead zone, under Android's 48 dp minimum — accepted rather than
         * overlooked, because that circle is a *return-to-centre* inside a gesture the joystick has
         * already captured rather than a cold target. The one cold tap it wants is the double-tap Enter,
         * and Enter is still a chip in the keys panel.
         *
         * Below 136 dp it measures to **zero** rather than shrink further: a ring that is hit by
         * accident sends a key, so no joystick is better than an unaimable one.
         */
        private const val J_MAX_DP = 240f
        private const val J_MIN_DP = 136f

        /** Space around it, as asked for: it is a control in its own right, not a strip of the pad. */
        private const val J_MARGIN_DP = 12f

        /**
         * The pad's height floor, enforced by the joystick because the joystick is what would eat it.
         *
         * 140 dp is where the pad stops being usable as a pointer rather than where it stops looking
         * right: 140 dp is 245 px on this panel's 1.75 density, and at [GAIN_MAX] one full-height swipe
         * covers 735 laptop pixels — still two thirds of a 1080p screen in one stroke. Below that,
         * crossing the screen takes three swipes and the pad has lost the argument the acceleration
         * curve exists to win.
         *
         * It binds only in landscape, and there it wins: `TrackpadPad` is 302 dp tall rotated, which
         * leaves the joystick 82 dp — a 127 dp control, under [J_MIN_DP] — so the joystick measures to
         * zero and the pad keeps its height. **Squeezing the pad to fit the joystick in would have been
         * backwards**, because a bigger pad is the reason to rotate the phone in the first place. What
         * makes that safe rather than a regression is [onJoystickShown]: the hosts put the arrow row back
         * in the keys panel exactly when the joystick is not there, so nothing is unreachable and nothing
         * is duplicated.
         */
        private const val J_PAD_FLOOR_DP = 140f

        /**
         * The pad's *width* floor, which is what the joystick spends in landscape.
         *
         * Rotated, the pad is short and very wide — 246 dp by 610 dp inside its card on this phone — so
         * the space it can spare is horizontal, and taking it from the height instead is what used to
         * squeeze the joystick out of landscape entirely. 280 dp is wider than the pad is tall there, so
         * this floor never makes horizontal the tighter axis: 280 dp is 490 px, and at [GAIN_MAX] one
         * flick across it covers 1470 laptop pixels, most of a 1920-wide screen in a single stroke.
         */
        private const val J_PAD_FLOOR_W_DP = 280f

        /**
         * The arrow ring is four **buttons**, and this is the delay before one starts repeating.
         *
         * Asked for in these words: "can you make the first outer circle arrow as buttons, like ...
         * directly touching the arrow will make that move, and then the joystick hold and swipe will
         * only act as holding the arrow keys". So the arrow ring behaves exactly like a key on a
         * keyboard — **one press sends one key on release, and holding it starts a repeat** — and that
         * is a better rule than the dwell it replaced, for a reason worth writing down:
         *
         * Firing on release is what keeps a push to Home silent on the way out. Nothing is sent while
         * the finger is travelling, so there is no stray Left before the Home; the release decides, and
         * by then the gesture has already declared itself by where it ended up. The dwell had to guess
         * that from timing instead, and a slow enough push always fooled it.
         *
         * The repeat is the only thing left that fires mid-gesture, so it keeps the settle rule: the
         * timer is re-armed by any movement over [J_SETTLE_DP], which means it can only elapse for a
         * finger that has stopped. **That pair is a speed threshold and it was measured**: a slide only
         * escapes it below 4 dp / 512 ms, i.e. **8 dp per second**. At the first version's 6 dp / 128 ms
         * — 47 dp/s — a scripted 1500 ms push across 57 dp typed six strays before its Home; at 8 dp/s
         * the same 57 dp would have to take 7 seconds. Nothing can make this absolute, because a slide
         * slow enough *is* a held finger with drift and no sampling rate separates them, so the honest
         * statement is the number.
         *
         * The 4 dp half of it is an **assumption, not a measurement**: it is the jitter a held fingertip
         * is expected to report and it could not be measured without a real finger and a log line.
         * Halving it would double the immunity above, so that is where to go if a stray ever appears.
         *
         * 512 ms is 32 frames and about what a physical keyboard waits; the repeats are TAP's 96 ms,
         * ~10 a second, which is a held cursor key.
         */
        private const val J_HOLD_MS = 512L
        private const val J_REPEAT_MS = 96L
        private const val J_SETTLE_DP = 4f

        /**
         * When a cancel becomes *visible*, not a deadline after which the outer key fires.
         *
         * The specification called this a cancel window of "about a second". Implemented literally it
         * would mean that a finger which came back to the centre and then hesitated too long got the
         * Ctrl+End it had just decided against — the worst outcome available in this design, since a
         * keystroke cannot be un-sent. So returning inside the arrow ring cancels **unconditionally**,
         * and this duration is what it is for instead: after a second inside, the outer rings collapse
         * and the status line says "cancelled" *while the finger is still down*, so the gesture is known
         * to be dead before it is lifted. Pushing back out re-arms it.
         *
         * 1024 ms — 64 frames, a whole number of them like every other duration here.
         */
        private const val J_CANCEL_MS = 1024L

        /**
         * Per-frame steps, all whole divisions of `island.js`'s durations at this device's 60 Hz.
         *
         * 1/12 = 12 frames = MORPH's 192 ms. It drives the outer rings blooming out and collapsing
         * back, the glow, and the commit pulse — one duration, because they are one gesture's opening
         * and closing and any drift between them would read as two things happening.
         *
         * 0.40 is not a step but the fraction of the remaining distance a ring's light closes each
         * frame: 95% of it inside TAP's six frames. An approach rather than a ramp because the target
         * moves — every boundary the finger crosses changes it mid-flight — and a ramp would have to be
         * visibly restarted each time.
         */
        private const val J_OPEN_STEP = 1f / 12f
        private const val J_END_STEP = 1f / 12f
        private const val J_LIGHT_STEP = 0.4f

        /**
         * How lit a ring's band is, and its 90° sector when that is the one under the finger.
         *
         * The sector rather than the whole band, now that the arrow ring is four buttons: lighting the
         * whole annulus would say "this ring" where the truth is "this key". It also makes the direction
         * visible, which matters most for the outer pair — they fire on release, so the highlight is the
         * only thing telling the user what is about to be sent.
         *
         * [J_LIT_LATCHED_OUT] is the load-bearing one. A gesture that has been past the arrow ring can
         * never fire an arrow again, so that ring goes visibly dark — glyphs and inner boundary fading
         * with it, until the centre reads as one large dead area — and "why did no arrow fire" answers
         * itself without anyone having to ask.
         */
        private const val J_LIT_REACHABLE = 0.30f
        private const val J_LIT_LATCHED_OUT = 0.05f
        private const val J_LIT_REST = 0.16f

        /** The joystick's own surface: a well recessed *below* the pad, on both palettes. */
        private const val J_WELL_COLOR = "#EBE8F5"
        private const val J_WELL_DARK = "#211D2B"
        private const val J_INK_COLOR = "#4A4458"
        private const val J_INK_DARK = "#BCB4CC"
        /** The one Orbit accent, the same two values `Theme.kt` uses. */
        private const val J_ACCENT = "#7C3AED"
        private const val J_ACCENT_DARK = "#A78BFA"

        /**
         * How far out the press bloom reaches, as a fraction of the expanded radius.
         *
         * 0.46 is not a look, it is the arrow glyphs' radius: they sit at (0.28+0.60)/2 = 0.44, so the
         * glow's transparent outer edge lands just past them and they stay readable. The first version
         * used the full radius and the near-white core washed the whole arrow ring out — the four
         * glyphs and the centre label simply disappeared for the length of every gesture, which was
         * visible in a screenshot and not in the code.
         */
        private const val J_GLOW_FRACTION = 0.46f

        /**
         * The live centre label's ink, dark on **both** palettes, unlike everything else here.
         *
         * It is the one glyph drawn on top of the bloom's brightest point rather than on the well, so it
         * takes its contrast from the glow instead of from the theme: near-white behind it on the dark
         * palette, light violet on the light one, and dark ink reads on either. Using the palette's own
         * ink gave 1.6:1 against the glow — unreadable exactly when it matters, since this label is what
         * says which key a release is about to send.
         */
        private const val J_LABEL_INK = "#1E1A2A"

        /**
         * How opaque the well is over whatever it has bloomed on top of.
         *
         * Not fully opaque, deliberately: the expansion covers ground that belonged to the page a moment
         * earlier, and letting that ghost through is what makes it read as glass appearing *over* the
         * screen rather than as a hole punched in it. Under 0xE0 the rings start competing with whatever
         * shows through them.
         */
        private const val J_WELL_ALPHA = 0xEC

        /**
         * Room outside the outermost ring for the commit pulse to travel through, and for the spring's
         * overshoot. The joystick's own margins provide it — which is why it paints outside its bounds
         * and why [Joystick.repaint] has to dirty the parent rather than itself.
         */
        private const val J_RIM_DP = 10f

        /** The disc drawn where the finger is. Slightly under a fingertip, so it is seen around it. */
        private const val J_KNOB_DP = 9f

        /** A full-band stroke is an annulus, so its alpha is the *fill* of a ring, not a line's. */
        private const val J_WASH_ALPHA = 96
        private const val J_LINE_ALPHA = 150
    }

    /** What the current gesture has turned into. One finger down is ambiguous until it is not. */
    private enum class Mode {
        /** Nothing down. */
        IDLE,
        /** One finger down, still short and still stationary: could become a tap. */
        UNDECIDED,
        /** One finger down and past the slop: relative pointer motion. */
        MOVING,
        /** Long-pressed: the left button is held and motion drags. */
        DRAGGING,
        /** Two fingers down: scroll, and possibly a two-finger tap on release. */
        SCROLLING,
        /**
         * One finger that came down inside the right-edge strip: a vertical scroll for the whole
         * gesture, whatever it does next.
         *
         * Entered only at ACTION_DOWN, and never reachable from any other mode. That asymmetry is
         * the whole design: if the strip were decided by where the finger *is* rather than where it
         * started, every rightward drag across the pad would stop moving the pointer and start
         * scrolling the moment it crossed into the last 48 dp — which is most drags, since the pad
         * is only 336 dp wide.
         */
        STRIP,
        /**
         * A multi-finger gesture that has partly lifted. Deliberately absorbing: when the second
         * finger of a scroll comes up, the remaining one is almost never meant to move the
         * pointer, and treating it as a move made every scroll end with a jolt.
         */
        SPENT,
    }

    private var mode = Mode.IDLE

    /**
     * Reverse the direction the laptop scrolls in. Persisted; see [reverseButton].
     *
     * Applied to the **two-finger scroll as well as the strip**, deliberately. They are two ways of
     * saying one thing — scroll the laptop — and a phone whose two scroll surfaces disagreed about
     * which way is down would be worse than either choice on its own, because mid-gesture nobody
     * stops to work out which surface is under their finger.
     *
     * The knock-on is worth stating: it means the strip does *not* get scrollbar semantics by
     * default. On a real scrollbar the thumb drags the viewport, so dragging down moves the
     * content up — the opposite of every touch scroll on the phone. The strip follows the finger
     * like the two-finger scroll does, and someone who wants the scrollbar sense is exactly the
     * person this toggle is for.
     */
    private var reverseScroll = false

    // Double-tap-drag bookkeeping: when the last single tap ended, and where.
    private var lastTapTimeMs = 0L
    private var lastTapX = 0f
    private var lastTapY = 0f

    /**
     * True while the Hold button has latched the left button down.
     *
     * Separate from the gesture modes because it deliberately outlives a gesture: the whole point is that
     * the finger can lift, reposition, and carry on dragging — which is what makes a long selection across
     * a scrolling document possible on a pad only a few centimetres tall.
     */
    private var dragLatched = false

    /**
     * Kept so the label can be put back when something else drops the latch.
     *
     * onPause releases a held button, and without this the button would go on saying "Holding" while the
     * laptop's button was already up — so pressing it would latch a *second* time instead of un-latching.
     */

    // Gesture bookkeeping. All of it is touched only from the main thread — touch callbacks and
    // Handler runnables both run there — so none of it is synchronised and none of it needs to be.
    private var downX = 0f
    private var downY = 0f
    private var downTimeMs = 0L
    private var maxPointers = 0
    /** Whether this gesture has already produced a right or middle click. See ACTION_POINTER_UP. */
    private var multiTapFired = false
    /** When the most recent finger landed. See the tap window in ACTION_POINTER_UP. */
    private var multiDownAtMs = 0L
    private var lastX = 0f
    private var lastY = 0f
    private var lastMoveTimeMs = 0L
    private var scrollRefY = 0f
    private var scrollRefX = 0f
    private var scrollAccumY = 0f
    private var scrollAccumX = 0f
    private var scrollNotches = 0

    /**
     * The finger that came down in the strip, tracked by **pointer id**, not index.
     *
     * Indices are positions in the current event, not identities: they shift down when a lower one
     * lifts. Reading the strip from index 0 meant that a second finger touching the pad and then
     * the first one lifting handed the strip whatever y the second finger was at, and the page
     * jumped by the distance between two fingers.
     */
    private var stripPointerId = MotionEvent.INVALID_POINTER_ID
    private var stripRefY = 0f
    private var stripAccumY = 0f

    /** Coalesced motion, in laptop pixels, waiting for the next flush. */
    private var pendingDx = 0.0
    private var pendingDy = 0.0
    private var flushQueued = false

    /** Set while the left button is held by a long-press drag, so it can always be released. */
    private var buttonHeld = false

    private var sent = 0L
    private var dropped = 0L

    private val handler = Handler(Looper.getMainLooper())

    /**
     * Ordered, backpressured path for events whose loss would be a bug — see the class note. A
     * channel rather than a coroutine per event, because separate coroutines suspending inside
     * `emit` can resume in any order, and a button release that overtakes its press leaves the
     * button down for ever.
     *
     * UNLIMITED is safe here: the producers are human-rate (a tap, a keypress), and the consumer
     * cannot block indefinitely — with no subscriber the underlying `SharedFlow` drops instead of
     * suspending, which is what happens when OrbitService is dead.
     */
    private val critical = Channel<JsonObject>(Channel.UNLIMITED)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)


    private var density = 1f
    private var tapSlopPx = 0f

    /**
     * How far apart two taps may land and still be a double-tap.
     *
     * Larger than the tap slop on purpose: the finger is being lifted and put back down between the two,
     * which is much less precise than holding it still, and a window too tight to hit reads as the feature
     * simply not working.
     */
    private var doubleTapSlopPx = 0f
    private var scrollNotchPx = 0f
    private var stripPx = 0f
    private var stripNotchPx = 0f

    private val longPress = Runnable {
        // Only an undecided single finger becomes a drag. If it has already moved it is a pointer
        // move, and if a second finger arrived it is a scroll.
        if (mode != Mode.UNDECIDED) return@Runnable
        mode = Mode.DRAGGING
        pressButton(BTN_LEFT, true)
        // The only feedback that the button is now down. Without it a long-press drag is
        // indistinguishable from a move that happens to be dragging something on the laptop.
        pad.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
        refreshStatus("holding the left button — drag, then lift to drop")
    }

    private val flush = Runnable {
        flushQueued = false
        val dx = pendingDx
        val dy = pendingDy
        pendingDx = 0.0
        pendingDy = 0.0
        if (dx == 0.0 && dy == 0.0) return@Runnable
        offerInput(buildJsonObject {
            put("op", "pointer")
            put("mode", "relative")
            put("dx", dx)
            put("dy", dy)
        })
    }


    // -----------------------------------------------------------------------------------------
    // The host's hooks. The pad reports; it does not draw anything but itself.
    // -----------------------------------------------------------------------------------------

    /** Called with a note to show, or null for "just refresh the standing state". */
    var onStatus: ((String?) -> Unit)? = null

    /** Called when the Hold latch changes, so a host-drawn button can follow it. */
    var onHoldChanged: ((Boolean) -> Unit)? = null

    /**
     * The host is placing the joystick itself, so this pad must not lay one out.
     *
     * Landscape does exactly that: the joystick belongs in the column between the navigation rail and
     * the pad, alongside the instruction line and the three round buttons — "i want it to be placed
     * between the side bar and the track pad and the buttons for extra keys/typing/fullscreen and the
     * text that says tap and two finger". That column is not inside this view, so this view cannot put
     * it there; what it can do is stand aside, and hand a host [Joystick] to place.
     *
     * When set, the internal joystick measures to nothing and stops reporting through
     * [onJoystickShown] — the host's own instance owns that signal instead, so there is only ever one
     * source for it.
     */
    var joystickHosted: Boolean = false
        set(value) {
            if (field == value) return
            field = value
            requestLayout()
        }

    /**
     * Called when the joystick appears or disappears, because a host has to react to it.
     *
     * The joystick measures itself to nothing when there is not enough height for it *and* the pad —
     * which happens in landscape, where the pad's height is exactly what the rotation was for. The
     * arrow/Home/End keys were removed from every host on the strength of the joystick replacing them,
     * so when it is absent they have to come back or landscape has no arrows at all. This is the only
     * signal a host could use: the answer comes out of measurement, not out of configuration.
     *
     * Reported from `onLayout` via `post`, deliberately. A callback that runs *inside* the layout pass
     * and sets Compose state re-enters layout from within layout; posting it lands on the next frame
     * instead. The feedback loop is convergent either way — putting the row back only ever makes the pad
     * shorter, which cannot bring the joystick back — but "convergent" is not a reason to recurse.
     */
    var onJoystickShown: ((Boolean) -> Unit)? = null

    /**
     * Which palette the pad paints itself in.
     *
     * The pad owns its whole appearance, deliberately. It used to be painted light while the host drew a
     * 0.80 dark scrim over the top for a frosted look, and the two fought: the scrim dimmed the seam to
     * invisibility and turned the violet glow into a muddy blot, which is exactly what was reported. Two
     * owners of one surface is the bug, not the scrim.
     *
     * So the frosted look lives here, and on a dark surface everything inverts in the way light actually
     * behaves: the base is a translucent dark violet, the seam is *lighter* than the pad rather than
     * darker, and the glow is near-white so it reads as light emitted through frosted glass instead of
     * pigment laid on it. A dark-violet glow on a dark pad has almost no contrast to spend, which is why
     * the first version could not be seen.
     */
    var onDarkSurface: Boolean = true
        set(value) {
            if (field == value) return
            field = value
            applyPalette()
            invalidate()
        }

    /**
     * The radius the host wants this pad's corners rounded to, in dp, or 0 for square.
     *
     * The host used to do it from outside, with a rounded clip on the box this view fills. That stopped
     * being possible when the joystick started drawing its expansion past its own bounds: in portrait the
     * outer half of the bloom is below this view's bottom edge, and a clipping ancestor shears it off
     * flat — measured on the device before this existed, and it looks like a rendering fault rather than
     * like a design. A clip cannot be selective, so the rounding moved *inward* instead: the pad column
     * clips itself to this radius, this view clips nothing, and what the joystick draws outside reaches
     * the screen. `TrackpadActivity` leaves it at 0 and its pad stays square, as it always was.
     */
    var cornerRadiusDp: Float = 0f
        set(value) {
            if (field == value) return
            field = value
            padColumn.clipToOutline = value > 0f
            padColumn.invalidateOutline()
            cornerKeys.onRadiusChanged()
        }

    private fun padColor() = if (onDarkSurface) PAD_COLOR_DARK else PAD_COLOR
    private fun stripColor() = if (onDarkSurface) STRIP_COLOR_DARK else STRIP_COLOR
    private fun stripActiveColor() = if (onDarkSurface) STRIP_ACTIVE_DARK else STRIP_COLOR_ACTIVE
    private fun seamColor() = if (onDarkSurface) SEAM_COLOR_DARK else SEAM_COLOR
    private fun pressedColor() = if (onDarkSurface) CLICK_PRESSED_DARK else CLICK_PRESSED_COLOR
    private fun glowCore() = if (onDarkSurface) GLOW_CORE_DARK else GLOW_CORE
    private fun glowMid() = if (onDarkSurface) GLOW_MID_DARK else GLOW_MID
    private fun ringColor() = if (onDarkSurface) RING_COLOR_DARK else RING_COLOR
    private fun wellColor() = if (onDarkSurface) J_WELL_DARK else J_WELL_COLOR
    private fun inkColor() = if (onDarkSurface) J_INK_DARK else J_INK_COLOR
    private fun accentColor() = if (onDarkSurface) J_ACCENT_DARK else J_ACCENT

    /** Repaint the parts whose colour is fixed at construction. */
    private fun applyPalette() {
        padFrame.setBackgroundColor(Color.parseColor(padColor()))
        stripMark.setBackgroundColor(Color.parseColor(stripColor()))
        band?.setBackgroundColor(Color.parseColor(padColor()))
        zones.forEach { it.setBackgroundColor(Color.parseColor(padColor())) }
        seams.forEach { it.setBackgroundColor(Color.parseColor(seamColor())) }
        (pad as? PadSurface)?.dropShader()
        joystick.dropShader()
        joystick.invalidate()
        cornerKeys.invalidate()
    }

    private var band: View? = null
    private val zones = ArrayList<View>(3)
    private val seams = ArrayList<View>(2)

    private val padFrame: FrameLayout
    private val stripMark: View
    private val pad: View
    private val padColumn: android.widget.LinearLayout
    private val joystick: Joystick
    private val cornerKeys: CornerKeys

    init {
        density = resources.displayMetrics.density
        tapSlopPx = TAP_SLOP_DP * density
        doubleTapSlopPx = 3f * TAP_SLOP_DP * density
        scrollNotchPx = SCROLL_NOTCH_DP * density
        stripPx = STRIP_DP * density
        stripNotchPx = STRIP_NOTCH_DP * density

        // Read here rather than by the host: the preference belongs to the pad's behaviour, so a second
        // host would otherwise have to remember to load it.
        reverseScroll = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .getBoolean(KEY_REVERSE_SCROLL, false)

        // Three views where there was one, because a scroll strip has to be *seen* and a single View
        // cannot paint a band down one side of itself. The touch surface is added last and is therefore
        // topmost, so it receives every touch by z-order rather than by the marker politely declining.
        padFrame = FrameLayout(context).apply { setBackgroundColor(Color.parseColor(padColor())) }
        stripMark = View(context).apply { setBackgroundColor(Color.parseColor(stripColor())) }
        padFrame.addView(
            stripMark,
            LayoutParams(stripPx.toInt(), ViewGroup.LayoutParams.MATCH_PARENT, Gravity.END),
        )
        pad = PadSurface(context).apply {
            // A trackpad that dims and locks mid-drag is a bug, not a battery saving. Scoped to this
            // view, so it lapses when the pad goes away — which is what a tab wants.
            keepScreenOn = true
            setOnTouchListener { _, ev ->
                // The glow reads the same event the gestures do, so it cannot disagree with them and
                // costs no extra dispatch. Fed before the gesture runs so a press lights up on the same
                // frame it is recognised.
                trace(ev)
                onPadTouch(ev)
            }
        }
        padFrame.addView(
            pad,
            LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT),
        )
        // The pad and the click band are one column, so the band is visually part of the pad rather
        // than a row of controls under it.
        // The pad and its click band are one column, so the band is visually part of the pad rather
        // than a row of controls under it.
        padColumn = android.widget.LinearLayout(context).apply {
            orientation = android.widget.LinearLayout.VERTICAL
        }
        padColumn.addView(
            padFrame,
            android.widget.LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f,
            ),
        )
        padColumn.addView(clickBand(context), android.widget.LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, (CLICK_BAND_DP * density).toInt(),
        ))
        addView(
            padColumn,
            LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT),
        )
        // Rounded on the corners it shares with the card, square on the edges that are in the middle of
        // it — under the click band in portrait, where the joystick sits, and beside it in landscape. A
        // radius drawn there would put a notch across a boundary that does not exist, so the outline is
        // extended past those edges instead, which leaves them alone. `clipToOutline` is what applies it,
        // and it is off entirely while the radius is 0.
        padColumn.outlineProvider = object : ViewOutlineProvider() {
            override fun getOutline(view: View, outline: Outline) {
                val r = cornerRadiusDp * density
                val past = (2 * r).toInt() + 1
                outline.setRoundRect(
                    if (view.left > 0) -past else 0,
                    if (view.top > 0) -past else 0,
                    view.width + if (view.right < this@TrackpadPad.width) past else 0,
                    view.height + if (view.bottom < this@TrackpadPad.height) past else 0,
                    r,
                )
            }
        }

        // A sibling of the pad column, not a member of it, because the two are laid out differently in
        // the two orientations and because they are two different readings of one touch — the pad reads
        // every touch as pointer motion and the joystick reads the same touch as a direction, and one
        // surface cannot do both. Being a separate child is also what keeps them from stealing each
        // other's gestures: Android delivers a whole gesture to whichever view took its ACTION_DOWN, so
        // no arbitration is needed and none is written.
        //
        // Added last, so it draws on top of the pad column where they touch — which in portrait is the
        // whole outer half of the bloom, since the view is only as big as the resting circle and the
        // expansion spills over the click band above it. `clipChildren = false` below is what lets it,
        // and Joystick.repaint is what keeps it from smearing.
        // Before the joystick, so the joystick is above it: they overlap by design — the wedges stop at
        // the circle the joystick can reach, and where they meet, the circle wins both the pixel and the
        // touch. A press inside the arc that misses the joystick's own view falls through both.
        cornerKeys = CornerKeys(context)
        addView(cornerKeys, LayoutParams(0, 0))
        joystick = Joystick(context, this)
        // One source for the signal: this pad forwards its own joystick's report, and a host that has
        // taken the joystick over listens to its own instance instead.
        joystick.onShown = { shown -> if (!joystickHosted) onJoystickShown?.invoke(shown) }
        addView(joystick, LayoutParams(0, 0))
        clipChildren = false
    }

    /**
     * Where the joystick goes, and it is not the same answer in both orientations.
     *
     * **Portrait: under the click band, centred in a box the size of its resting circle.** The box is
     * the 144 dp footprint the joystick actually shows at rest, with a margin either side of it, so the
     * circle is centred in its card with equal air above and below — and the expansion is drawn *past*
     * that box, symmetrically, over the click band above and over whatever sits under the card below.
     * [Joystick.spillsPastBounds] is the switch, and the three consequences are all here rather than in
     * the joystick: the box must not grow (a finger in the spill has to reach the click band, and it
     * does, because touch dispatch follows bounds and drawing does not), nothing between the joystick
     * and the window may clip children, and the dirty rect has to cover the spill or it smears.
     *
     * Two earlier arrangements were worse in opposite directions. A square box the size of the *expanded*
     * circle centred the resting one in 48 dp of air above and below that is blank except during a
     * gesture — 264 dp of the pad's height for a 144 dp control. A box of the resting circle plus only
     * the *downward* half of the expansion saved that air but pushed the circle to the top of its card,
     * reported as "in portrait the joystick doesnt look centered vertically within its card. there is
     * space below it". Spilling symmetrically is the one that is both centred and cheap.
     *
     * **Landscape: to the left of the pad**, vertically centred, in the band of screen the pad does not
     * need — asked for in those words, "in landscape the joystick will appear in left of the trackpad,
     * in the empty space of the screen". Rotated, the pad is short and very wide, so the space it can
     * spare is horizontal; taking it from the *height* instead is what used to squeeze the joystick out
     * of landscape altogether.
     *
     * Both cases hand the joystick an AT_MOST box and let it choose a square inside it, which is why
     * there is only one measurement rule in [Joystick.onMeasure] rather than one per orientation.
     */
    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val w = MeasureSpec.getSize(widthMeasureSpec)
        val h = MeasureSpec.getSize(heightMeasureSpec)
        val inset = 2 * (J_MARGIN_DP * density).toInt()
        // Only the pad's own portrait layout spills, and it is decided here rather than in the joystick
        // because it is a statement about the *box*: the ground the expansion needs is the click band's
        // and the card's, which is something only whoever owns that ground can offer. Landscape has a
        // column of its own with air around it and needs no favours, and off the left of it there is
        // only the screen edge, which does clip.
        joystick.spillsPastBounds = !joystickHosted && w <= h
        val zero = MeasureSpec.makeMeasureSpec(0, MeasureSpec.EXACTLY)
        if (joystickHosted) {
            joystick.measure(zero, zero)
            cornerKeys.measure(zero, zero)
            padColumn.measure(
                MeasureSpec.makeMeasureSpec(w, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(h, MeasureSpec.EXACTLY),
            )
            setMeasuredDimension(w, h)
            return
        }
        if (w > h) {
            joystick.measure(
                MeasureSpec.makeMeasureSpec(
                    minOf(w - (J_PAD_FLOOR_W_DP * density).toInt(), (J_MAX_DP * density).toInt())
                        .coerceAtLeast(0),
                    MeasureSpec.AT_MOST,
                ),
                MeasureSpec.makeMeasureSpec((h - inset).coerceAtLeast(0), MeasureSpec.AT_MOST),
            )
            padColumn.measure(
                MeasureSpec.makeMeasureSpec(w - joystickSpan(joystick.measuredWidth), MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(h, MeasureSpec.EXACTLY),
            )
            // No corner keys beside the pad: the column the joystick gets rotated is exactly as wide as
            // the circle, so there is no corner to put one in. See [CornerKeys].
            cornerKeys.measure(zero, zero)
        } else {
            joystick.measure(
                MeasureSpec.makeMeasureSpec((w - inset).coerceAtLeast(0), MeasureSpec.AT_MOST),
                MeasureSpec.makeMeasureSpec(
                    (h - ((CLICK_BAND_DP + J_PAD_FLOOR_DP) * density).toInt() - inset)
                        .coerceAtLeast(0),
                    MeasureSpec.AT_MOST,
                ),
            )
            padColumn.measure(
                MeasureSpec.makeMeasureSpec(w, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(
                    h - joystickSpan(joystick.measuredHeight), MeasureSpec.EXACTLY,
                ),
            )
            // The whole strip the joystick sits in, edge to edge: the wedges are the parts of it the
            // circle cannot reach, so they are cut from the same rectangle rather than placed in it.
            val strip = joystickSpan(joystick.measuredHeight)
            cornerKeys.measure(
                MeasureSpec.makeMeasureSpec(if (strip > 0) w else 0, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(strip, MeasureSpec.EXACTLY),
            )
        }
        reportCorners(cornerKeys.measuredHeight > 0)
        setMeasuredDimension(w, h)
    }

    private var wasCorners: Boolean? = null

    /**
     * Called when the corner keys appear or disappear, so a host can put Esc/Tab/Super/Bksp back.
     *
     * The same contract as [onJoystickShown] and for the same reason: they are gone from the keys panel
     * on the strength of the corners holding them, so where there is no corner to hold one — landscape,
     * and any layout too short for the joystick at all — the panel has to show them again or they are
     * unreachable. Never both at once.
     *
     * Posted rather than called, because this runs inside the measure pass and a host that sets Compose
     * state from it would re-enter layout from within layout.
     */
    var onCornerKeysShown: ((Boolean) -> Unit)? = null

    private fun reportCorners(shown: Boolean) {
        if (wasCorners == shown) return
        wasCorners = shown
        post { onCornerKeysShown?.invoke(shown) }
    }

    /** What the joystick costs the pad along the axis it shares with it, margins and all, or 0. */
    private fun joystickSpan(measured: Int) =
        if (measured <= 0) 0 else measured + 2 * (J_MARGIN_DP * density).toInt()

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        val w = right - left
        val h = bottom - top
        val m = (J_MARGIN_DP * density).toInt()
        val jw = joystick.measuredWidth
        val jh = joystick.measuredHeight
        if (w > h) {
            cornerKeys.layout(0, 0, 0, 0)
            joystick.layout(m, (h - jh) / 2, m + jw, (h - jh) / 2 + jh)
            val x = joystickSpan(jw)
            padColumn.layout(x, 0, x + padColumn.measuredWidth, h)
        } else {
            padColumn.layout(0, 0, w, padColumn.measuredHeight)
            val y = padColumn.measuredHeight + m
            cornerKeys.layout(0, padColumn.measuredHeight, w, h)
            joystick.layout((w - jw) / 2, y, (w - jw) / 2 + jw, y + jh)
            // After the joystick, never before: the radius it reports is derived from the size it was
            // just given, and the wedges have to be cut around the circle that is actually there.
            cornerKeys.setCircle(joystick.expandedRadius)
        }
        // Which of the pad column's corners are the card's depends on where it was just put, and a view
        // only re-asks its outline provider when its *size* changes. Rotating changes both, so this is
        // belt and braces — and an outline computed from a stale frame rounds the wrong two corners.
        padColumn.invalidateOutline()
    }

    /**
     * The pad surface, which draws where the fingers are.
     *
     * A glow under each finger, following it, fading when it lifts. Two-finger scrolling therefore shows
     * two, which is the one place the feedback is more than decorative — it makes visible whether the
     * second finger actually landed, and a missed second finger is exactly why a scroll sometimes moves
     * the pointer instead.
     *
     * ## Everything here is shaped by one number
     *
     * Injection is about 5 ms end to end, and that is the trackpad's entire value — so the drawing is
     * built to cost nothing measurable:
     *
     * * **No animator drives it.** Position comes from the `MotionEvent` stream that is arriving anyway,
     *   and `invalidate()` is called from there. A separate ticker would wake the UI thread between
     *   touches and compete with the very handler it is decorating.
     * * **The one exception is the fade after release**, which has no events to ride on. It uses
     *   `postOnAnimation` and stops itself the moment the last glow reaches zero, so nothing is scheduled
     *   while the pad is idle.
     * * **The shader is cached.** A `RadialGradient` is rebuilt only when the radius changes. Allocating
     *   one per frame is the standard way a custom View starts dropping frames, and it would be
     *   self-defeating here.
     * * **No blur.** A real blur on this surface would cost more than the gesture it is illustrating.
     *
     * With animations turned off the glow is skipped entirely rather than snapped: unlike the joystick's
     * ring indication this carries no information a user needs, so the honest still form is none.
     */
    private inner class PadSurface(context: Context) : View(context) {
        /** Live pointers by id, plus their fading alpha. */
        private val glows = HashMap<Int, FloatArray>()   // id -> [x, y, alpha, ringAge 0..1]
        private val ringPaint = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG).apply {
            style = android.graphics.Paint.Style.STROKE
        }
        private val paint = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG)
        private var shaderRadius = 0f
        private var shader: android.graphics.RadialGradient? = null

        /** Forget the cached shader so the next draw rebuilds it in the current palette. */
        fun dropShader() { shader = null }
        private var fading = false

        private val fade = object : Runnable {
            override fun run() {
                var alive = false
                val it = glows.entries.iterator()
                while (it.hasNext()) {
                    val g = it.next().value
                    // The ring runs to completion whether or not the finger is still down: it is a
                    // response to the touch landing, not a readout of where the finger is now.
                    if (g[3] < 1f) {
                        // 0.05 per frame ≈ 320ms at 60Hz, an exact multiple of 16ms like every duration
                        // in island.js, so the phone and the desktop move at the same rate.
                        g[3] = (g[3] + 0.05f).coerceAtMost(1f)
                        alive = true
                    }
                    if (g[2] < 1f) {
                        g[2] -= 0.12f
                        if (g[2] <= 0f) it.remove() else alive = true
                    }
                }
                invalidate()
                fading = alive
                if (alive) postOnAnimation(this)
            }
        }

        /** Feed the surface a touch event. Cheap enough to call on every one. */
        fun trace(ev: MotionEvent) {
            if (!animationsOn()) return
            when (ev.actionMasked) {
                MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                    val i = ev.actionIndex
                    glows[ev.getPointerId(i)] = floatArrayOf(ev.getX(i), ev.getY(i), 1f, 0f)
                    // The ring animates on its own clock, so it needs the frame callback running even
                    // while the finger is still down and producing events.
                    if (!fading) { fading = true; postOnAnimation(fade) }
                }
                MotionEvent.ACTION_MOVE ->
                    for (i in 0 until ev.pointerCount) {
                        glows[ev.getPointerId(i)]?.let {
                            it[0] = ev.getX(i); it[1] = ev.getY(i); it[2] = 1f
                        }
                    }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_CANCEL -> {
                    // Nudged below 1 so the decay branch above takes it from here. Without this the
                    // alpha stayed pinned at 1 and a lifted finger left its glow on the pad for ever —
                    // the loop only decays what is already below full.
                    val i = ev.actionIndex
                    val id = ev.getPointerId(i)
                    if (ev.actionMasked == MotionEvent.ACTION_CANCEL) {
                        for (g in glows.values) g[2] = 0.99f
                    } else {
                        glows[id]?.let { it[2] = 0.99f }
                    }
                    if (!fading) { fading = true; postOnAnimation(fade) }
                }
            }
            invalidate()
        }

        override fun onDraw(canvas: android.graphics.Canvas) {
            super.onDraw(canvas)
            if (glows.isEmpty()) return
            val r = (GLOW_DP * density)
            if (shader == null || shaderRadius != r) {
                shaderRadius = r
                shader = android.graphics.RadialGradient(
                    0f, 0f, r,
                    intArrayOf(
                        Color.parseColor(glowCore()),
                        Color.parseColor(glowMid()),
                        Color.parseColor(GLOW_EDGE),
                    ),
                    floatArrayOf(0f, 0.45f, 1f),
                    android.graphics.Shader.TileMode.CLAMP,
                )
            }
            paint.shader = shader
            val ringMax = RING_MAX_DP * density
            for (g in glows.values) {
                canvas.save()
                canvas.translate(g[0], g[1])
                paint.alpha = (g[2].coerceIn(0f, 1f) * 255).toInt()
                canvas.drawCircle(0f, 0f, r, paint)
                // Expanding ring, fading as it grows: the touch's arrival, not its position.
                if (g[3] < 1f) {
                    ringPaint.color = Color.parseColor(ringColor())
                    val t = g[3]
                    ringPaint.strokeWidth = (2.5f * density) * (1f - t)
                    ringPaint.alpha = ((1f - t) * 190).toInt()
                    canvas.drawCircle(0f, 0f, ringMax * t, ringPaint)
                }
                canvas.restore()
            }
        }

    }

    /**
     * Whether motion is wanted at all.
     *
     * Reads the system's animator scale rather than a preference of ours: someone who has turned
     * animations down system-wide has already answered this question, and asking again in Orbit's
     * own settings would be a second switch that disagrees with the first.
     *
     * The two surfaces obey it differently, and the difference is the point. The pad's glow is skipped
     * **entirely** — it says nothing a user needs, so the honest still form is none. The joystick's
     * rings are still **drawn lit**, because with the outer rings committing on release the highlight
     * is the only thing saying what is about to be sent; there it is the journey that is dropped, not
     * the state. That is `Motion.kt`'s contract, inherited from the desktop's `spring()`.
     */
    private fun animationsOn(): Boolean = try {
        android.provider.Settings.Global.getFloat(
            context.contentResolver,
            android.provider.Settings.Global.ANIMATOR_DURATION_SCALE,
            1f,
        ) > 0f
    } catch (e: Exception) {
        true
    }

    /**
     * The joystick, in place of the arrow/Home/End key row.
     *
     * Four rings measured from the centre — dead zone · arrows · Home/End/PgUp/PgDn · Ctrl+ those — and
     * a direction taken from which of the four quadrants the finger is in. It replaced six buttons that
     * said the same thing worse: a row of arrow keys is six targets to aim at individually, where this
     * is one place to put a thumb and then push, and pushing further is how you ask for more.
     *
     * ## Only two of the four rings exist at rest
     *
     * At rest this draws the dead centre and the arrow ring, and nothing else. The outer pair blooms
     * outward on touch and collapses again on release. That is what makes the *rings* big without making
     * the *control* big, and it is why the bloom is not decoration: it is the only thing that says the
     * outer rings exist at all, so it has to read on the very first touch.
     *
     * **At rest a press outside the arrow ring must fall through.** `onTouchEvent` returns false for it,
     * so the ground the expansion will paint over belongs to whatever is underneath rather than to a
     * joystick that is not drawn there. Get this wrong and the control silently eats a band of screen.
     * Under [spillsPastBounds] that ground is mostly outside this view to begin with, and touch dispatch
     * takes care of it on its own — a press there is never offered to this view at all.
     *
     * ## It has two different owners
     *
     * In portrait [TrackpadPad] puts it under the click band, centred in a box the size of its resting
     * circle, and lets the bloom paint outside that box — [spillsPastBounds]. In landscape the pad stands
     * aside — [TrackpadPad.joystickHosted] — and `ui/Trackpad.kt` places this same class in the column
     * between the navigation rail and the pad, with the instruction line above it and the three round
     * buttons below, where there is room for the whole circle and it stays inside its bounds. Same class,
     * same pad, same rules; only the box differs, which is why [onMeasure] takes whatever box it is
     * handed rather than asking where it is.
     *
     * ## Two rules that are not obvious, and are the whole design
     *
     * **1. A gesture latches to the outermost ring it has reached, and the arrow ring dies with it.**
     * A finger travelling out to Home crosses the arrow ring on the way, so a naive version types a
     * stray Left before every Home. Nothing in the arrow ring fires on the way *out* — an arrow is sent
     * when the finger lifts inside it, the way a button fires on release — and once the gesture has been
     * beyond the arrow ring, that ring is **dead for the rest of the gesture** even if the finger comes
     * back through it. That second rule is what the user meant by "this activity should not trigger
     * holding the left or right", and it is also why the arrow ring visibly goes dark and its glyphs
     * fade: the rule has to be *seen*, or the question becomes "why did no arrow fire".
     *
     * The latch deliberately does **not** apply between rings 2 and 3. They commit on release and are
     * chosen by where the finger ends up, so pulling back from Ctrl+End to End is how an overshoot is
     * corrected — the same freedom to change your mind that the cancel depends on.
     *
     * **2. The outer rings commit on release; only a held arrow fires mid-gesture.** A key cannot be
     * un-sent, so for returning to the centre to cancel at all, the outer rings can only fire when the
     * finger lifts. The one thing that fires while a finger is still down is an arrow being *held*,
     * which is a deliberate request for a repeat and is guarded by [J_SETTLE_DP].
     *
     * ## Why this one may run a frame loop where the pad may not
     *
     * [PadSurface] is forbidden an animator because it decorates a gesture whose latency *is* the
     * product: injection is ~5 ms end to end and nothing may sit between the touch and the wire. The
     * joystick is the opposite case — while it is being used the pointer is not moving at all, so there
     * is no motion for a frame callback to compete with, and the rings have to keep easing while the
     * finger is held perfectly still, which by definition produces no events to ride on. It is still one
     * `postOnAnimation` loop that stops itself the moment nothing is changing, the shader is still
     * cached and rebuilt only on a size or palette change, and there is still no blur.
     */
    class Joystick(context: Context, private val pad: TrackpadPad) : View(context) {

        // Geometry. Fixed at measure/size time and never animated: the animation is a *view* of this,
        // so the hit test always uses the full radii even while the outer rings are still growing.
        private var cx = 0f
        private var cy = 0f
        /** The expanded radius. The outermost ring starts here and continues for ever outward. */
        private var rFull = 0f
        private var rDead = 0f
        private var rArrow = 0f
        private var rJump = 0f
        /** How far past this view's own edge anything is ever drawn. What [repaint] has to dirty. */
        private var spill = 0f

        /**
         * Whether this view is the size of the **resting** circle, with the expansion drawn outside it.
         *
         * Off, the view is the size of the expanded circle and everything is drawn inside its bounds:
         * that is what a host with room to spare wants, and landscape is one — it hands this a column of
         * its own with air on every side. On, the view is 0.6 of that — [J_ARROW_FRACTION], the resting
         * footprint — and the bloom is painted past every edge, which is what portrait wants, because
         * there the only ground going spare belongs to the click band above and the card below and
         * reserving the expanded circle would take 264 dp of the pad's height to show a 144 dp control.
         *
         * Three things make it safe, and all three are easy to lose:
         *
         * * **Touch still follows the bounds.** A `ViewGroup` dispatches a touch to the child it lands
         *   *inside*, and this view does not grow — so a press in the spill reaches whatever is drawn
         *   under it, and only the resting circle is pressable, which is what the hit test in
         *   `onTouchEvent` already says. Nothing arbitrates and nothing needs to: Android gives a whole
         *   gesture to whoever took its `ACTION_DOWN`, which is also why a gesture that starts here can
         *   still be dragged far outside for Ctrl+.
         * * **No ancestor may clip children**, all the way to the window.
         * * **[repaint] must dirty the spill**, not just the bounds.
         *
         * Set by the host before it measures this view, so it is read in the same pass that uses it.
         */
        var spillsPastBounds: Boolean = false
            set(value) {
                if (field == value) return
                field = value
                // `forceLayout`, not `requestLayout`: this is set from inside the host's own measure
                // pass, where asking for another layout is at best ignored. All that is needed is that
                // the `measure` call about to follow is not answered from the cache with the old box.
                forceLayout()
            }

        // The gesture. Main thread only, like every other piece of state in this class.
        private var live = false
        /** Which ring the finger is in now: 0 dead, 1 arrows, 2 Home/End/PgUp/PgDn, 3 Ctrl+. */
        private var ring = 0
        /** The outermost ring this gesture has ever been in. The latch. */
        private var reach = 0
        /** 0 left, 1 up, 2 right, 3 down; -1 before the finger has left the dead zone. */
        private var dir = -1
        /** The hold timer has sent at least one arrow, so the release must not send another. */
        private var fired = false
        private var repeating = false
        private var holdArmed = false
        /** Back inside the arrow ring for [J_CANCEL_MS]: visibly dead, and sends nothing on release. */
        private var lapsed = false
        private var lapseArmed = false
        private var settleX = 0f
        private var settleY = 0f
        private var touchX = 0f
        private var touchY = 0f
        private var downAt = 0L
        private var centreTapAt = 0L
        /** Taps so far in the current run. See [centreTap]. */
        private var centreTaps = 0

        // The animation. Every one of these is a plain float stepped once per frame.
        /** How far the outer pair has bloomed out. Linear 0..1; eased at draw time. */
        private var open = 0f
        /** The violet glow's opacity, which is what a commit drops while the geometry stays put. */
        private var glowA = 0f
        /** Light in each band, index 0 = ring 1. Ring 1 starts at rest level, and is drawn at rest. */
        private val lit = floatArrayOf(J_LIT_REST, 0f, 0f)
        /** The 90° sector under the finger, and where it is. */
        private var sector = 0f
        private var sectorRing = 0
        private var sectorDir = 0
        /** 0..1 while a commit pulse runs, -1 when there is none. Also marks *which* ending this is. */
        private var pulseT = -1f
        private var pulseFrom = 0f
        /** How far the arrow ring has faded out after the latch killed it. */
        private var deadFade = 0f
        private var ticking = false

        /**
         * The pad's own [Handler], and it has to be named because `handler` here does **not** mean
         * that.
         *
         * `View` has a `getHandler()`, so inside this inner class the unqualified name resolves to the
         * *view's* handler — the one from its AttachInfo, which is **null while the view is detached**.
         * It worked perfectly for every gesture, because an attached view's handler is the same main
         * thread looper, and then threw `NullPointerException` in [abandon] the first time the pad left
         * the screen: `releaseAll` runs from `onDetachedFromWindow`, by which point the view has no
         * handler any more. Found by entering full-screen mode on the device, not by reading the code —
         * a shadowed name that behaves identically until the one moment it does not.
         */
        private val timers = pad.handler

        private val settlePx = J_SETTLE_DP * pad.density
        private val fill = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG)
        private val line = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG).apply {
            style = android.graphics.Paint.Style.STROKE
        }
        private val ink = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG).apply {
            textAlign = android.graphics.Paint.Align.CENTER
            isFakeBoldText = true
        }
        /** Reused by `drawArc`, so a sector costs no allocation per frame. */
        private val arc = android.graphics.RectF()
        /** Reused by [repaint], which runs once per frame for the same reason. */
        private val dirty = android.graphics.Rect()
        private var glow: android.graphics.RadialGradient? = null
        private var glowRadius = 0f

        /**
         * The radius the outermost ring reaches when it is fully open, in this view's pixels.
         *
         * Read by [CornerKeys], which has to know where this stops in order to start. Exposed rather than
         * recomputed there for the reason [onSizeChanged] gives: one derivation of the geometry, so the
         * drawing and everything built around it cannot be a layout pass apart.
         */
        val expandedRadius: Float get() = rFull

        /** Forget the cached shader so the next draw rebuilds it in the current palette. */
        fun dropShader() { glow = null }

        /**
         * Called when this joystick gains or loses the room to exist, so a host can put the arrow row
         * back. Reported from `onMeasure` via `post`: a callback that runs inside the measure pass and
         * sets Compose state re-enters layout from within layout.
         */
        var onShown: ((Boolean) -> Unit)? = null
        private var wasShown: Boolean? = null

        private fun report(shown: Boolean) {
            if (wasShown == shown) return
            wasShown = shown
            post { onShown?.invoke(shown) }
        }

        // Two departures, and only one of them is a detach. Swiping to another tab detaches this view;
        // pressing Home or taking a call does not, and a repeat timer left running there would go on
        // typing arrows into a laptop whose phone has put the screen away. The pad guards the same pair
        // for its held mouse button — this is the joystick's half of it, kept here rather than in the
        // host because a host that forgot it would fail silently and at a distance.
        override fun onDetachedFromWindow() {
            abandon()
            super.onDetachedFromWindow()
        }

        override fun onWindowVisibilityChanged(visibility: Int) {
            if (visibility != VISIBLE) abandon()
            super.onWindowVisibilityChanged(visibility)
        }

        /**
         * The largest circle that fits the box it is offered, in whatever box the host gives it.
         *
         * Where a dimension is offered as AT_MOST — which is how [TrackpadPad.onMeasure] hands it a
         * slot, having already worked out which axis the pad can spare — this takes a square. Where it
         * is EXACTLY, it **fills it** rather than shrinking to a square inside it, and that is not a
         * detail: filling means the view sits exactly where its slot is, and a view that has to be
         * *centred* in a slot by a Compose `Box` acquires a placement offset that touch and drawing do
         * not necessarily apply alike. Landscape had that bug — see [onSizeChanged].
         *
         * Below [J_MIN_DP] it measures to **zero** instead of shrinking further: a joystick whose dead
         * zone cannot be hit is worse than none, because the ring it *does* hit sends a key. The hosts
         * watch [onShown] and put the arrow row back when that happens.
         */
        override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
            val aw = MeasureSpec.getSize(widthMeasureSpec)
            val ah = MeasureSpec.getSize(heightMeasureSpec)
            val side = minOf(aw, ah, (J_MAX_DP * pad.density).toInt())
            if (side < J_MIN_DP * pad.density) {
                report(false)
                setMeasuredDimension(0, 0)
                return
            }
            report(true)
            if (spillsPastBounds) {
                // The offered box is the room the *bloom* may use; what is taken from it is only the
                // resting circle. Square in both directions whatever the modes say, because a spilling
                // joystick is never asked to fill a slot — it is asked to sit in the middle of one — and
                // the two are the same thing here, the box being exactly the circle.
                val footprint = (side * J_ARROW_FRACTION).toInt()
                setMeasuredDimension(footprint, footprint)
                return
            }
            setMeasuredDimension(
                if (MeasureSpec.getMode(widthMeasureSpec) == MeasureSpec.EXACTLY) aw else side,
                if (MeasureSpec.getMode(heightMeasureSpec) == MeasureSpec.EXACTLY) ah else side,
            )
        }

        /**
         * **Every radius is derived here, from the size the view actually ended up.**
         *
         * It used to be derived in `onMeasure`, which was wrong in a way that only showed up under
         * Compose: a view is measured more than once, with different constraints, so `rFull` could come
         * from one pass while `cy` came from the final one. On the device that put the *hit test* 30 px
         * above the rings that were *drawn* — measured by scanning the ring hairlines out of a
         * screenshot and comparing them with where a scripted swipe had to reach to change rings. It was
         * invisible in portrait, where [TrackpadPad] measures this view once with exact numbers, and it
         * would have been maddening to find by feel: everything worked, slightly wrong, near the middle.
         *
         * Deriving the whole geometry from `(w, h)` in one place makes that class of bug impossible: the
         * drawing and the hit test read the same four fields, and those fields cannot be older than the
         * layout they describe.
         */
        override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
            cx = w / 2f
            cy = h / 2f
            // The inscribed circle of the box is the *arrow* ring when the bloom spills and the *outer*
            // ring when it does not. Everything else is a fraction of the expanded radius either way, so
            // this one line is the whole difference between the two arrangements.
            val inscribed = minOf(w, h) / 2f
            rFull = if (spillsPastBounds) inscribed / J_ARROW_FRACTION else inscribed
            rDead = rFull * J_DEAD_FRACTION
            rArrow = rFull * J_ARROW_FRACTION
            rJump = rFull * J_OUTER_FRACTION
            spill = (rFull + J_RIM_DP * pad.density - inscribed).coerceAtLeast(0f)
            glow = null
        }

        // -------------------------------------------------------------------------------------
        // The gesture
        // -------------------------------------------------------------------------------------

        override fun onTouchEvent(ev: MotionEvent): Boolean {
            when (ev.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    val r = hypot(ev.x - cx, ev.y - cy)
                    // Only what is drawn may be pressed. Two reasons, and both are requirements rather
                    // than taste: the rest of this view is transparent and covers screen that belongs to
                    // something else, so a press there has to fall through — returning false is what
                    // hands it back; and the outer rings commit on release, so a press that *started*
                    // out at ring 3 and was lifted where it landed would send Ctrl+End with nothing
                    // having moved, making a brushed edge indistinguishable from a deliberate push.
                    // A joystick is grabbed by the middle, and the middle here is 144 dp across.
                    if (r > rArrow) return false
                    // Claim the gesture before an ancestor can, for the same reason the pad does it on
                    // every DOWN: inside the app's Trackpad tab a horizontal pager would otherwise read
                    // a push towards End as a page swipe. Re-asserted per gesture; the parent clears it.
                    parent?.requestDisallowInterceptTouchEvent(true)
                    live = true
                    lapsed = false
                    lapseArmed = false
                    repeating = false
                    fired = false
                    ring = ringAt(r)
                    reach = ring
                    dir = if (ring == 0) -1 else dirAt(ev.x - cx, ev.y - cy)
                    downAt = ev.eventTime
                    touchX = ev.x; touchY = ev.y
                    settleX = ev.x; settleY = ev.y
                    pulseT = -1f
                    glowA = 1f
                    if (ring == 1) armHold()
                    performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                    startFrames()
                    return true
                }

                MotionEvent.ACTION_MOVE -> {
                    if (!live) return true
                    touchX = ev.x; touchY = ev.y
                    val dx = ev.x - cx
                    val dy = ev.y - cy
                    ring = ringAt(hypot(dx, dy))
                    val nowDir = if (ring == 0) dir else dirAt(dx, dy)
                    if (ring > reach) {
                        reach = ring
                        // One tick per boundary crossed. This is the only feedback that the finger has
                        // changed what a release would send, and it arrives without looking at the phone
                        // — which is the whole posture of this screen.
                        performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                    }
                    if (ring >= 2) {
                        // Pushed back out, so the gesture is armed again whatever the cancel timer had
                        // already decided.
                        lapsed = false
                        if (lapseArmed) { timers.removeCallbacks(lapse); lapseArmed = false }
                    } else if (reach >= 2 && !lapseArmed && !lapsed) {
                        // Inside the arrow ring after having been beyond it: a release from here cancels
                        // already, and this timer only decides when that becomes visible.
                        lapseArmed = true
                        timers.postDelayed(lapse, J_CANCEL_MS)
                    }
                    // The arrow ring is eligible only while the latch has never moved past it.
                    val eligible = ring == 1 && reach == 1
                    if (!eligible || nowDir != dir) {
                        disarmHold()
                        repeating = false
                    }
                    dir = nowDir
                    if (eligible && !repeating &&
                        (!holdArmed || hypot(ev.x - settleX, ev.y - settleY) > settlePx)
                    ) {
                        // Still travelling, so the hold starts again from here. This is what keeps a
                        // slide from turning into a repeat: a finger that has not stopped moving can
                        // never accumulate the hold, however slowly it crosses the ring.
                        settleX = ev.x; settleY = ev.y
                        armHold()
                    }
                    startFrames()
                    return true
                }

                MotionEvent.ACTION_UP -> {
                    disarmHold()
                    if (lapseArmed) { timers.removeCallbacks(lapse); lapseArmed = false }
                    val wasLapsed = lapsed
                    val endedIn = ring
                    val hadReach = reach
                    val hadFired = fired
                    val quick = ev.eventTime - downAt < TAP_MS
                    live = false
                    lapsed = false
                    repeating = false
                    ring = 0
                    reach = 0
                    when {
                        // Already reported and already collapsed. Lifting changes nothing, which is the
                        // point of showing it before the finger came up.
                        wasLapsed -> {}
                        hadReach >= 2 && endedIn >= 2 -> commit(endedIn)
                        hadReach >= 2 -> {
                            // Went beyond the arrow ring and came back. Nothing is sent, and it has to
                            // look nothing like a commit — no pulse, and the light drains inward.
                            pad.refreshStatus("cancelled")
                        }
                        // The arrow ring as a button: the key lands on release, not on the way out.
                        // Suppressed once the hold has already started repeating, because then the
                        // presses have been happening all along and one more on lift would be a
                        // duplicate nobody asked for.
                        endedIn == 1 && hadReach == 1 && !hadFired -> {
                            pad.tapKey(arrowFor(if (dir < 0) 0 else dir))
                            performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                            pad.refreshStatus(labelFor(1, if (dir < 0) 0 else dir))
                            startPulse(rArrow)
                        }
                        hadReach == 0 && quick -> centreTap(ev.eventTime)
                        else -> {}
                    }
                    startFrames()
                    return true
                }

                MotionEvent.ACTION_CANCEL -> {
                    // The gesture was taken away — a system edge swipe, or the window losing focus.
                    // Sending nothing is safe here in a way it is not on the pad, and for a structural
                    // reason worth stating: the joystick never leaves a key down between events. Even
                    // Ctrl+ is one burst of four ops queued together, so there is never a release
                    // outstanding that a cancelled gesture could strand.
                    disarmHold()
                    if (lapseArmed) { timers.removeCallbacks(lapse); lapseArmed = false }
                    live = false; lapsed = false; repeating = false; ring = 0; reach = 0
                    startFrames()
                    return true
                }
            }
            return false
        }

        /** Let go of everything this view has pending. Called when the pad leaves the screen. */
        fun abandon() {
            disarmHold()
            timers.removeCallbacks(lapse)
            lapseArmed = false
            live = false; lapsed = false; repeating = false; ring = 0; reach = 0
            startFrames()
        }

        private fun ringAt(r: Float): Int = when {
            r <= rDead -> 0
            r <= rArrow -> 1
            r <= rJump -> 2
            else -> 3
        }

        /**
         * Which of four directions, split on the diagonals.
         *
         * `abs` rather than an angle, because it is the same decision and there is no `atan2` in it.
         * The diagonals are the only ambiguous lines and they are ambiguous on a real d-pad too.
         */
        private fun dirAt(dx: Float, dy: Float): Int =
            if (abs(dx) > abs(dy)) (if (dx < 0f) 0 else 2) else (if (dy < 0f) 1 else 3)

        private fun armHold() {
            timers.removeCallbacks(hold)
            timers.postDelayed(hold, J_HOLD_MS)
            holdArmed = true
        }

        private fun disarmHold() {
            if (!holdArmed) return
            timers.removeCallbacks(hold)
            holdArmed = false
        }

        /**
         * A held arrow, once [J_HOLD_MS] has elapsed with the finger settled, and then every
         * [J_REPEAT_MS].
         *
         * Re-checks its conditions rather than trusting that it was cancelled in time: a `Handler`
         * callback already in the queue when `removeCallbacks` runs still executes, and a stray Left
         * arriving after the finger had left the ring is precisely the bug this guard exists to prevent.
         */
        private val hold = object : Runnable {
            override fun run() {
                if (!live || ring != 1 || reach != 1 || dir < 0) {
                    holdArmed = false
                    return
                }
                fired = true
                pad.tapKey(arrowFor(dir))
                if (!repeating) {
                    // Once per run of repeats, not once per key. At 96 ms apart a tick per key is not a
                    // series of taps, it is a buzz — and after the first one the laptop's own response
                    // is the feedback.
                    performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                    repeating = true
                }
                pad.refreshStatus(labelFor(1, dir) + " held")
                timers.postDelayed(this, J_REPEAT_MS)
            }
        }

        /** See [J_CANCEL_MS]: this makes the cancel visible, it does not decide it. */
        private val lapse = Runnable {
            lapseArmed = false
            if (!live || ring > 1 || reach < 2) return@Runnable
            lapsed = true
            pad.refreshStatus("cancelled — nothing will be sent")
            startFrames()
        }

        private fun commit(committed: Int) {
            val d = if (dir < 0) 0 else dir
            if (committed >= 3) pad.ctrlKey(jumpFor(d)) else pad.tapKey(jumpFor(d))
            // Stronger than a ring crossing, because this one happened. The cancel gets none at all:
            // the two endings have to be distinguishable without looking, not only on screen.
            performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
            pad.refreshStatus(labelFor(committed, d))
            startPulse(if (committed >= 3) rFull else rJump)
        }

        /**
         * The centre ladder: one tap does nothing, **two send Enter, three send Shift+Enter**.
         *
         * One tap has to be inert rather than useful, and not as a matter of taste — the middle of the
         * joystick is where a finger rests before pushing and where every cancel lands, so a single tap
         * there is the most easily produced accident on the whole control.
         *
         * Two for Enter and three for Shift+Enter, this way round because Enter is the frequent one
         * (send, confirm) and it should not sit behind the longer gesture. That reverses an earlier
         * specification, which had it the other way and carried a caveat saying so.
         *
         * ## Enter now waits one tap window, and that is unavoidable
         *
         * A third rung cannot exist without it. The second tap can only be known to be *final* once
         * [DOUBLE_TAP_MS] has passed with no third — so Enter is scheduled rather than sent, and a third
         * tap cancels it and sends Shift+Enter instead. Sending Enter immediately and Shift+Enter on the
         * third tap would deliver *both*: in a chat box that is the message sent and then a newline
         * typed into the empty box after it, which is worse than 300 ms of latency.
         *
         * The alternative considered and rejected was undoing the Enter with a BackSpace, which is a
         * guess about what the far end did with a keystroke.
         */
        private fun centreTap(atMs: Long) {
            val within = atMs - centreTapAt < DOUBLE_TAP_MS
            if (!within) {
                // First tap of a possible run. Nothing is sent and nothing is scheduled.
                centreTaps = 1
                centreTapAt = atMs
                return
            }
            centreTaps++
            centreTapAt = atMs
            when (centreTaps) {
                2 -> {
                    // Armed, not fired. Haptic and label immediately, because the gesture *has* been
                    // recognised and silence for 300 ms would read as a missed tap.
                    timers.removeCallbacks(centreEnter)
                    timers.postDelayed(centreEnter, DOUBLE_TAP_MS)
                    performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                    pad.refreshStatus("Enter…")
                    startPulse(rDead)
                }
                else -> {
                    // Three or more: the pending Enter is withdrawn and this becomes Shift+Enter. A
                    // fourth tap inside the window is not a fourth rung — it re-sends Shift+Enter,
                    // which is what a repeated gesture should do.
                    timers.removeCallbacks(centreEnter)
                    centreTaps = 0
                    centreTapAt = 0L
                    pad.shiftKey(KS_RETURN)
                    performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                    pad.refreshStatus("Shift+Enter")
                    startPulse(rDead)
                }
            }
        }

        /**
         * Fires the Enter that [centreTap] armed, once no third tap can arrive.
         *
         * A callback already in the queue when `removeCallbacks` runs still executes — the same hazard
         * the arrow repeat guards against — so the count is checked here too rather than trusted.
         */
        private val centreEnter = Runnable {
            if (centreTaps == 2) {
                centreTaps = 0
                centreTapAt = 0L
                pad.tapKey(KS_RETURN)
                pad.refreshStatus("Enter")
            }
        }

        private fun arrowFor(d: Int) = when (d) {
            0 -> KS_LEFT
            1 -> KS_UP
            2 -> KS_RIGHT
            else -> KS_DOWN
        }

        /** Horizontal is a line, vertical is a screen — which is why left/right are Home/End. */
        private fun jumpFor(d: Int) = when (d) {
            0 -> KS_HOME
            1 -> KS_PAGE_UP
            2 -> KS_END
            else -> KS_PAGE_DOWN
        }

        /** What the ring under the finger would send, in words, for the centre read-out. */
        private fun labelFor(r: Int, d: Int): String = when (r) {
            1 -> when (d) { 0 -> "←"; 1 -> "↑"; 2 -> "→"; else -> "↓" }
            2 -> jumpName(d)
            else -> "Ctrl+" + jumpName(d)
        }

        private fun jumpName(d: Int) = when (d) {
            0 -> "Home"
            1 -> "PgUp"
            2 -> "End"
            else -> "PgDn"
        }

        // -------------------------------------------------------------------------------------
        // The animation
        // -------------------------------------------------------------------------------------

        /** The ring a release would fire from, or 0 for none. Drives the sector highlight. */
        private fun activeRing(): Int = when {
            !live || lapsed -> 0
            ring >= 2 -> ring
            ring == 1 && reach == 1 -> 1
            else -> 0
        }

        /**
         * Where each band's light belongs right now — the whole read-out, in four lines.
         *
         * The third case is the load-bearing one: the arrow ring drops to [J_LIT_LATCHED_OUT] the
         * instant the gesture passes it and stays there, so the rule that no arrow can fire any more is
         * on screen rather than only in this file. The outer pair go to zero at rest because at rest
         * they do not exist.
         */
        private fun targetLit(band: Int): Float = when {
            !live || lapsed -> if (band == 1) J_LIT_REST else 0f
            band == 1 && reach >= 2 -> J_LIT_LATCHED_OUT
            else -> J_LIT_REACHABLE
        }

        private fun startPulse(from: Float) {
            if (!pad.animationsOn()) return
            pulseFrom = from
            pulseT = 0f
        }

        /**
         * Repaint, including the part that is outside this view — which under [spillsPastBounds] is most
         * of what moves.
         *
         * `invalidate()` marks only this view's own bounds dirty, and everything past them is what the
         * classic `clipChildren = false` mistake loses: it shows up as the bloom *smearing* — old rings
         * left standing on ground nobody repainted — rather than as nothing at all. So the dirty rect is
         * grown by [spill], which is the true reach of the drawing: the whole expansion plus the commit
         * pulse's [J_RIM_DP] of overshoot.
         *
         * Ancestors have to be told as well, and one is not enough now that the spill leaves the pad. The
         * walk stops at the first ancestor that contains the spill outright, which in the reserved-box
         * arrangement is the parent, exactly as before. Dirtying a whole ancestor is cheap here: the pad
         * column's views are a solid rect each and [PadSurface] returns immediately when it has no glows
         * to draw — the normal case during a joystick gesture, because a finger cannot be on both
         * surfaces at once.
         */
        private fun repaint() {
            val over = ceil(spill).toInt()
            invalidate(-over, -over, width + over, height + over)
            dirty.set(left - over, top - over, right + over, bottom + over)
            var p = parent as? View
            while (p != null) {
                p.invalidate()
                if (dirty.left >= 0 && dirty.top >= 0 &&
                    dirty.right <= p.width && dirty.bottom <= p.height
                ) return
                dirty.offset(p.left, p.top)
                p = p.parent as? View
            }
        }

        /**
         * One frame loop, started by whatever changed and stopping itself when nothing is moving.
         *
         * With animation off it applies the end state on the spot instead — `Motion.kt`'s contract, and
         * the reason the joystick still *reads* correctly for someone who has turned motion down. That
         * matters more here than anywhere else in the app: two of the four rings only exist while a
         * finger is down, so if the expansion were skipped rather than snapped they would not exist at
         * all and half the control would be unreachable.
         */
        private fun startFrames() {
            if (!pad.animationsOn()) {
                val a = activeRing()
                if (a > 0) { sectorRing = a; sectorDir = if (dir < 0) 0 else dir }
                for (i in 0..2) lit[i] = targetLit(i + 1)
                sector = if (a > 0) 1f else 0f
                deadFade = if (live && !lapsed && reach >= 2) 1f else 0f
                open = if (live && !lapsed) 1f else 0f
                glowA = open
                pulseT = -1f
                repaint()
                return
            }
            if (ticking) return
            ticking = true
            postOnAnimation(frames)
        }

        private val frames = object : Runnable {
            override fun run() {
                ticking = false
                var busy = false
                val opening = live && !lapsed

                // The sector's *position* snaps and only its brightness eases: the four arrows are four
                // buttons, so sliding from one to the next should look like a different button lighting
                // up, not like one highlight sliding around the ring.
                val a = activeRing()
                if (a > 0) { sectorRing = a; sectorDir = if (dir < 0) 0 else dir }

                for (i in 0..2) {
                    val d = targetLit(i + 1) - lit[i]
                    if (abs(d) > 0.004f) {
                        // An exponential approach rather than a linear ramp, because the target changes
                        // mid-flight every time the finger crosses a boundary and a ramp would have to
                        // be restarted — visibly — each time. It decelerates into the target, which is
                        // EASE_OUT_QUAD's shape; BACK is wrong here for island.js's own stated reason,
                        // that an alpha is hard-clamped and its overshoot shows up as a stall at full
                        // brightness rather than as a bounce.
                        lit[i] += d * J_LIGHT_STEP
                        busy = true
                    } else {
                        lit[i] = targetLit(i + 1)
                    }
                }

                val st = (if (a > 0) 1f else 0f) - sector
                if (abs(st) > 0.004f) { sector += st * J_LIGHT_STEP; busy = true } else sector += st

                val dt = (if (live && !lapsed && reach >= 2) 1f else 0f) - deadFade
                if (abs(dt) > 0.004f) { deadFade += dt * J_LIGHT_STEP; busy = true } else deadFade += dt

                // The outer pair blooming out and collapsing back. One linear counter, eased at draw
                // time, so the ease can differ between the two directions — which is what makes a
                // commit and a cancel look different without any extra state.
                if (opening) {
                    if (open < 1f) { open = (open + J_OPEN_STEP).coerceAtMost(1f); busy = true }
                    glowA = 1f
                } else if (pulseT >= 0f) {
                    // A commit: the geometry holds where it is and the light fades out of it, while the
                    // pulse leaves. Collapsing at the same time would blur the one difference between
                    // the two endings.
                    if (glowA > 0f) { glowA = (glowA - J_END_STEP).coerceAtLeast(0f); busy = true }
                    if (open > 0f) { open = (open - J_END_STEP / 2f).coerceAtLeast(0f); busy = true }
                } else {
                    // A cancel, or a gesture that never went anywhere: everything drains *inward*.
                    if (open > 0f) { open = (open - J_END_STEP).coerceAtLeast(0f); busy = true }
                    glowA = open
                }

                if (pulseT >= 0f) {
                    pulseT += J_END_STEP
                    if (pulseT >= 1f) pulseT = -1f
                    busy = true
                }

                repaint()
                if (busy) { ticking = true; postOnAnimation(this) }
            }
        }

        /** `EASE_OUT_BACK`, in closed form. */
        private fun back(t: Float): Float {
            val u = t - 1f
            // 1.70158 is the constant the named curve is defined with; Motion.kt's cubic bézier is an
            // approximation of this same function, and a View has no Easing object to hand it to.
            return 1f + 2.70158f * u * u * u + 1.70158f * u * u
        }

        /** `EASE_OUT_QUAD`. For anything clamped, and for anything that must not overshoot its clip. */
        private fun quad(t: Float): Float {
            val u = 1f - t
            return 1f - u * u
        }

        override fun onDraw(canvas: android.graphics.Canvas) {
            super.onDraw(canvas)
            if (rFull <= 0f) return
            val accent = Color.parseColor(pad.accentColor())
            // How far out the expansion has come. Spring on the way out, because it is geometry
            // arriving; QUAD on the way back, because an overshoot on a collapse would push the rings
            // *outward* on their way to nothing, which is the shape of a commit rather than a retreat.
            val e = (if (live && !lapsed) back(open) else quad(open)).coerceIn(0f, 1.1f)
            val rJumpNow = rArrow + (rJump - rArrow) * e
            val rEdgeNow = rArrow + (rFull - rArrow) * e

            // The well. A shade below the pad on either palette, so the joystick reads as recessed into
            // the same material; slightly translucent so the click band and the pad ghost through the
            // part it has bloomed over, which is what makes the expansion read as glass appearing over
            // the screen rather than as a hole punched in it.
            fill.shader = null
            fill.color = Color.parseColor(pad.wellColor())
            fill.alpha = J_WELL_ALPHA
            canvas.drawCircle(cx, cy, rEdgeNow, fill)
            fill.alpha = 255

            drawGlow(canvas)

            // The bands, dim, for everything currently reachable. One full-width stroke per band is an
            // annulus in one call.
            for (i in 0..2) {
                val l = lit[i]
                if (l <= 0.012f) continue
                val inner = if (i == 0) rDead else if (i == 1) rArrow else rJumpNow
                val outer = if (i == 0) rArrow else if (i == 1) rJumpNow else rEdgeNow
                if (outer - inner < 0.5f) continue
                line.color = accent
                line.strokeWidth = outer - inner
                line.alpha = (l * J_WASH_ALPHA).toInt()
                canvas.drawCircle(cx, cy, (inner + outer) / 2f, line)
            }

            // The sector under the finger: one 90° arc, bright, because the truth is "this key" and not
            // "this ring". It is also the only thing that says which of Home and End a release will
            // send, and the outer rings do not send until release.
            if (sector > 0.012f && sectorRing in 1..3) {
                val inner = when (sectorRing) { 1 -> rDead; 2 -> rArrow; else -> rJumpNow }
                val outer = when (sectorRing) { 1 -> rArrow; 2 -> rJumpNow; else -> rEdgeNow }
                if (outer - inner > 0.5f) {
                    val mid = (inner + outer) / 2f
                    arc.set(cx - mid, cy - mid, cx + mid, cy + mid)
                    line.color = accent
                    line.strokeWidth = outer - inner
                    line.alpha = (sector * 235).toInt()
                    // 0° is east and angles run clockwise on a canvas, which is why down is +90.
                    val centreDeg = when (sectorDir) { 0 -> 180f; 1 -> 270f; 2 -> 0f; else -> 90f }
                    canvas.drawArc(arc, centreDeg - 45f, 90f, false, line)
                }
            }

            // The structure. The inner two are always there so the control is legible before it is
            // touched; the outer two arrive with the expansion.
            line.color = Color.parseColor(pad.seamColor())
            line.strokeWidth = 1.5f * pad.density
            // The dead zone's own boundary fades with the latch, so a gesture that has killed the arrow
            // ring leaves one large inert centre instead of two rings that look alike.
            line.alpha = (J_LINE_ALPHA * (1f - deadFade)).toInt()
            canvas.drawCircle(cx, cy, rDead, line)
            line.alpha = J_LINE_ALPHA
            canvas.drawCircle(cx, cy, rArrow, line)
            if (e > 0.02f) {
                line.alpha = (J_LINE_ALPHA * e.coerceAtMost(1f)).toInt()
                canvas.drawCircle(cx, cy, rJumpNow, line)
                canvas.drawCircle(cx, cy, rEdgeNow, line)
            }

            drawGlyphs(canvas)

            // The knob, where the finger is, clamped so it stays visible once the finger has pushed past
            // the outermost ring — which is the only thing that shows the Ctrl+ ring has been reached
            // while the finger is off the view entirely.
            if (live && !lapsed) {
                val knob = J_KNOB_DP * pad.density
                val dx = touchX - cx
                val dy = touchY - cy
                val r = hypot(dx, dy)
                val cap = rEdgeNow - knob
                val s = if (r > cap && r > 0f) cap / r else 1f
                fill.shader = null
                fill.color = accent
                fill.alpha = 235
                canvas.drawCircle(cx + dx * s, cy + dy * s, knob, fill)
                fill.alpha = 255
            }

            // The commit pulse: outward from the ring that fired, fading as it goes. QUAD rather than
            // BACK because [J_RIM_DP] is all the room it has past the outermost ring, and a bounce that
            // runs out of unclipped ground looks like a glitch rather than like a spring.
            if (pulseT >= 0f) {
                val t = quad(pulseT.coerceIn(0f, 1f))
                line.color = accent
                line.strokeWidth = (2.5f * pad.density) * (1f - t)
                line.alpha = ((1f - t) * 210).toInt()
                canvas.drawCircle(
                    cx, cy,
                    pulseFrom + (rFull + J_RIM_DP * pad.density - pulseFrom) * t,
                    line,
                )
            }
        }

        /**
         * The violet glow under the finger.
         *
         * One cached `RadialGradient` at the full radius, scaled per frame by the canvas rather than
         * rebuilt — allocating a shader per frame is the standard way a custom View starts dropping
         * frames, and [PadSurface]'s note explains why that would be self-defeating on this screen.
         *
         * The scale is also what makes the two endings different with no extra state: a commit holds the
         * geometry and drops the alpha, so the light fades where it stands; a cancel walks the scale
         * back to zero, so it drains inward.
         */
        private fun drawGlow(canvas: android.graphics.Canvas) {
            if (open <= 0.004f || glowA <= 0.004f) return
            val rGlow = rFull * J_GLOW_FRACTION
            if (glow == null || glowRadius != rGlow) {
                glowRadius = rGlow
                glow = android.graphics.RadialGradient(
                    0f, 0f, rGlow,
                    intArrayOf(
                        Color.parseColor(pad.glowCore()),
                        Color.parseColor(pad.glowMid()),
                        Color.parseColor(GLOW_EDGE),
                    ),
                    floatArrayOf(0f, 0.45f, 1f),
                    android.graphics.Shader.TileMode.CLAMP,
                )
            }
            val s = (if (live && !lapsed) back(open) else quad(open)).coerceIn(0f, 1.08f)
            canvas.save()
            canvas.translate(cx, cy)
            canvas.scale(s, s)
            fill.shader = glow
            fill.alpha = (glowA.coerceIn(0f, 1f) * 255).toInt()
            canvas.drawCircle(0f, 0f, rGlow, fill)
            fill.alpha = 255
            fill.shader = null
            canvas.restore()
        }

        /**
         * The labels, and they are the discoverability of the whole control.
         *
         * Four arrows in the arrow ring, because that ring is four buttons and they are what the removed
         * key row used to be. **One** live label at the centre for everything further out, naming the
         * ring under the finger rather than printing twelve labels nobody can read — and the centre is
         * the only place a label can go during a gesture, being the one part of the joystick the finger
         * is never on.
         *
         * The arrows fade out with `deadFade`. That is the latch made literal: the keys that can no
         * longer fire stop being drawn.
         */
        private fun drawGlyphs(canvas: android.graphics.Canvas) {
            val mid = (rDead + rArrow) / 2f
            val arrowAlpha = ((1f - deadFade) * 200).toInt()
            if (arrowAlpha > 4) {
                ink.color = Color.parseColor(pad.inkColor())
                ink.alpha = arrowAlpha
                ink.textSize = 16f * pad.density
                val fm = ink.fontMetrics
                val lift = -(fm.ascent + fm.descent) / 2f
                canvas.drawText("←", cx - mid, cy + lift, ink)
                canvas.drawText("→", cx + mid, cy + lift, ink)
                canvas.drawText("↑", cx, cy - mid + lift, ink)
                canvas.drawText("↓", cx, cy + mid + lift, ink)
            }

            val centre = when {
                lapsed -> "cancelled"
                !live -> "↵"
                ring >= 2 -> labelFor(ring, if (dir < 0) 0 else dir)
                reach >= 2 -> "cancel"
                ring == 1 -> labelFor(1, if (dir < 0) 0 else dir)
                else -> ""
            }
            if (centre.isEmpty()) return
            // At rest this is the one glyph that means "double tap here" rather than naming a key, so it
            // is drawn dim in the palette's own ink. Live, it sits on the bloom and takes its contrast
            // from that instead — see [J_LABEL_INK].
            val quiet = !live
            ink.color = Color.parseColor(if (quiet) pad.inkColor() else J_LABEL_INK)
            ink.alpha = if (quiet) 120 else 255
            ink.textSize = (if (centre.length > 5) 13f else 16f) * pad.density
            val fm = ink.fontMetrics
            canvas.drawText(centre, cx, cy - (fm.ascent + fm.descent) / 2f, ink)
        }
    }

    /**
     * The three click zones along the bottom, the way a laptop trackpad has them.
     *
     * Deliberately not three `Button`s. A Button brings its own background, elevation, ripple, all-caps
     * label and minimum size, and five of them in a row is exactly the look the user asked to remove.
     * These are bare Views on the pad's own colour with a one-pixel seam between them, so the band reads
     * as the bottom of the pad with a division in it.
     *
     * No labels either. A physical trackpad has none, the positions are conventional (left, middle,
     * right), and a label would reintroduce the button look for information nobody needs after the first
     * press. The zones report through the same [click] path the old buttons used, so the wire behaviour
     * and the critical-send ordering are unchanged.
     *
     * Equal thirds by weight rather than by measured width, so it stays equal at any pad size — the tab
     * hands the pad a different width from the full-screen mode and from landscape.
     */
    /**
     * The four keys in the corners of the joystick's card: Esc, Tab, Super, Backspace.
     *
     * A circle never reaches a corner, so the joystick's card has four wedges of ground that the control
     * in the middle of it can never use — asked for in those words: "there still be space in 4 corners
     * that can contain the buttons ... we will have a semi circle kind of borders, so like 4 buttons on
     * each corner, that are contained under the edge of the card and the semicircle ... this is like how
     * buttons are around a round button in between maybe in controllers". Each wedge is bounded by the
     * card's own edge on the outside and by an arc on the inside, and the two shapes tile exactly because
     * the arc *is* the joystick's outer edge.
     *
     * ## The arc is drawn around the expanded circle, not the resting one
     *
     * The rings bloom past the joystick's own bounds ([Joystick.spillsPastBounds]), so the resting circle
     * is not the boundary that matters: a wedge inside the expanded radius would be painted over by the
     * bloom exactly when a finger is on its way towards it. The arc is therefore the expanded radius plus
     * [J_RIM_DP] — the commit pulse's overshoot — which is the outermost pixel the joystick ever draws.
     * The cost is paid in target size and it is measured rather than assumed: [targetPx] is the largest
     * circle that fits a wedge, and on the target phone in portrait it is 67 dp, comfortably past
     * Android's 48 dp minimum.
     *
     * **Which is why these exist in portrait only.** Landscape hands the joystick a column exactly as
     * wide as the circle is, so the same arithmetic there leaves a 41 dp target — under the minimum, and
     * a key that sends Escape when it is missed is not a target to be casual about. The hosts put the
     * four keys back in the keys panel when these are absent, the way they already do for the arrow row:
     * see [onCornerKeysShown].
     *
     * ## Super is the one that latches
     *
     * A tap sends it once; holding it presses it and leaves it pressed — "holding super key will hold it
     * and keep it pressed (normal click with click it once)". While it is latched, a tap lets it go, so
     * the way out is the way in and there is no state a user can be stuck in. The other three are plain
     * taps: they are not modifiers and there is nothing to hold.
     *
     * A press that slides off its wedge sends nothing, exactly like the click band — sliding away is how
     * someone changes their mind, and a key cannot be un-sent.
     */
    private inner class CornerKeys(context: Context) : View(context) {

        /** Top-left, top-right, bottom-left, bottom-right — the order every array here is in. */
        private val syms = intArrayOf(KS_ESCAPE, KS_TAB, KS_SUPER_L, KS_BACKSPACE)
        private val labels = arrayOf("Esc", "Tab", "Super", "Bksp")

        private val paths = Array(4) { android.graphics.Path() }
        private val labelX = FloatArray(4)
        private val labelY = FloatArray(4)
        private val circle = android.graphics.Path()

        private var cx = 0f
        private var cy = 0f
        /** Where a wedge starts: the outermost pixel the joystick can ever paint. */
        private var arcR = 0f
        /** The largest circle that fits inside a wedge — the honest measure of the target. */
        private var targetPx = 0f

        private var pressedCorner = -1
        private var latchFired = false

        private val fill = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG)
        private val ink = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG).apply {
            textAlign = android.graphics.Paint.Align.CENTER
            isFakeBoldText = true
        }

        private val latch = Runnable {
            if (pressedCorner != 2) return@Runnable
            latchFired = true
            toggleModifier(KS_SUPER_L)
            performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
        }

        /** Let go of anything pending. Called when the pad leaves the screen. */
        fun abandon() {
            // The pad's handler, never `handler`: inside a View that name is the view's own, which is
            // null while it is detached — the trap [Joystick.timers] documents at length.
            this@TrackpadPad.handler.removeCallbacks(latch)
            pressedCorner = -1
            latchFired = false
            invalidate()
        }

        /**
         * The circle these wedges are cut around, in this view's pixels, from the joystick itself.
         *
         * Told rather than worked out, and told *after* the joystick has been laid out: deriving it here
         * would be a second copy of the sizing rule, and the two disagreeing by a pixel is the class of
         * bug [Joystick.onSizeChanged] exists to make impossible.
         */
        fun setCircle(expandedRadius: Float) {
            val r = expandedRadius + J_RIM_DP * density
            if (r == arcR) return
            arcR = r
            rebuild()
        }

        override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
            cx = w / 2f
            cy = h / 2f
            rebuild()
        }

        /** The card's corner radius arrived from the host after these were built. Cut them again. */
        fun onRadiusChanged() {
            rebuild()
            invalidate()
        }

        /**
         * The four shapes, and the largest circle that fits each of them.
         *
         * A wedge is its quadrant of the card minus the joystick's circle — one `Path.op` rather than an
         * arc traced by hand, because the concave inner edge and the card's rounded corner have to agree
         * with the card's own outline to the pixel and the shortest way to guarantee that is to subtract
         * the exact same circle the joystick draws.
         *
         * Built on a size change, never per frame.
         */
        private fun rebuild() {
            if (width <= 0 || height <= 0 || arcR <= 0f) return
            circle.reset()
            circle.addCircle(cx, cy, arcR, android.graphics.Path.Direction.CW)
            // The horizontal seam: the only place two wedges could touch, since the circle is wider than
            // it is tall in this card and separates the left pair from the right pair by itself.
            val seam = 1.5f * density
            // Rounded where the card is rounded and square everywhere else. The top edge of these wedges
            // is the click band's bottom, and a radius drawn there would read as a tile floating on the
            // card rather than as ground the card left over.
            val cr = cornerRadiusDp * density
            for (i in 0..3) {
                val left = if (i % 2 == 0) 0f else cx
                val right = if (i % 2 == 0) cx else width.toFloat()
                val top = if (i < 2) 0f else cy + seam
                val bottom = if (i < 2) cy - seam else height.toFloat()
                paths[i].reset()
                paths[i].addRoundRect(
                    left, top, right, bottom,
                    floatArrayOf(
                        0f, 0f, 0f, 0f,
                        if (i == 3) cr else 0f, if (i == 3) cr else 0f,
                        if (i == 2) cr else 0f, if (i == 2) cr else 0f,
                    ),
                    android.graphics.Path.Direction.CW,
                )
                paths[i].op(circle, android.graphics.Path.Op.DIFFERENCE)
                // The label sits at the centre of the largest circle that fits: tangent to both of the
                // wedge's straight edges and to the arc, which puts it in the widest part of a shape
                // whose middle is not where its bounding box's middle is.
                val a = if (i % 2 == 0) cx else width - cx
                val b = if (i < 2) cy else height - cy
                val s = a + b + arcR
                val disc = s * s - (a * a + b * b - arcR * arcR)
                val t = if (disc <= 0f) 0f else s - sqrt(disc)
                targetPx = if (i == 0) t else minOf(targetPx, t)
                labelX[i] = if (i % 2 == 0) t else width - t
                labelY[i] = if (i < 2) t else height - t
            }
        }

        override fun onDraw(canvas: android.graphics.Canvas) {
            if (arcR <= 0f) return
            ink.textSize = 13f * density
            val fm = ink.fontMetrics
            val lift = -(fm.ascent + fm.descent) / 2f
            for (i in 0..3) {
                val lit = i == 2 && isLatched(KS_SUPER_L)
                fill.color = Color.parseColor(
                    when {
                        pressedCorner == i -> pressedColor()
                        lit -> accentColor()
                        else -> wellColor()
                    }
                )
                fill.alpha = if (lit) 255 else J_WELL_ALPHA
                canvas.drawPath(paths[i], fill)
                fill.alpha = 255
                ink.color = Color.parseColor(if (lit) J_LABEL_INK else inkColor())
                ink.alpha = if (lit) 255 else 190
                canvas.drawText(labels[i], labelX[i], labelY[i] + lift, ink)
            }
        }

        private fun cornerAt(x: Float, y: Float): Int {
            if (hypot(x - cx, y - cy) <= arcR) return -1
            return (if (y < cy) 0 else 2) + (if (x < cx) 0 else 1)
        }

        override fun onTouchEvent(ev: MotionEvent): Boolean {
            when (ev.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    // Inside the arc is the joystick's ground even where the joystick's own view does not
                    // reach, so a press there has to fall through rather than be eaten by a key.
                    val c = cornerAt(ev.x, ev.y)
                    if (c < 0) return false
                    parent?.requestDisallowInterceptTouchEvent(true)
                    pressedCorner = c
                    latchFired = false
                    performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                    // Super is the only one with anything to hold, so it is the only one that arms this.
                    if (syms[c] == KS_SUPER_L) {
                        this@TrackpadPad.handler.postDelayed(latch, LONG_PRESS_MS)
                    }
                    invalidate()
                    return true
                }

                MotionEvent.ACTION_MOVE -> {
                    if (pressedCorner < 0) return true
                    if (cornerAt(ev.x, ev.y) != pressedCorner) {
                        this@TrackpadPad.handler.removeCallbacks(latch)
                        pressedCorner = -1
                        invalidate()
                    }
                    return true
                }

                MotionEvent.ACTION_UP -> {
                    this@TrackpadPad.handler.removeCallbacks(latch)
                    val c = pressedCorner
                    pressedCorner = -1
                    invalidate()
                    if (c < 0 || latchFired) return true
                    val sym = syms[c]
                    // A tap on a latched Super lets it go. The way out is the way in, which matters
                    // because a latched modifier with no obvious release is the one state a user can be
                    // stranded in — and the alternative, sending Super while Super is held, does nothing
                    // a compositor can make sense of anyway.
                    if (sym == KS_SUPER_L && isLatched(KS_SUPER_L)) {
                        toggleModifier(KS_SUPER_L)
                        return true
                    }
                    tapKey(sym)
                    performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                    refreshStatus(labels[c])
                    return true
                }

                MotionEvent.ACTION_CANCEL -> {
                    this@TrackpadPad.handler.removeCallbacks(latch)
                    pressedCorner = -1
                    invalidate()
                    return true
                }
            }
            return false
        }

        /** For the report: the largest circular target a wedge holds, in dp. */
        fun targetDp() = targetPx * 2f / density
    }

    private fun clickBand(context: Context): View {
        val band = android.widget.LinearLayout(context).apply {
            orientation = android.widget.LinearLayout.HORIZONTAL
            setBackgroundColor(Color.parseColor(padColor()))
        }
        val seamPx = (2f * density).coerceAtLeast(2f).toInt()

        fun zone(button: Int): View = View(context).apply {
            setBackgroundColor(Color.parseColor(padColor()))
            // Touch rather than click, so the press tint appears on finger-down instead of on release.
            // A trackpad click that lights up only after it has already happened feels broken, and this
            // is the one bit of feedback the band has — there are no labels to reinforce it.
            setOnTouchListener { v, ev ->
                when (ev.actionMasked) {
                    MotionEvent.ACTION_DOWN -> {
                        parent?.requestDisallowInterceptTouchEvent(true)
                        v.setBackgroundColor(Color.parseColor(pressedColor()))
                        v.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                    }
                    MotionEvent.ACTION_UP -> {
                        v.setBackgroundColor(Color.parseColor(padColor()))
                        // Only if the finger is still inside: sliding off a click zone is how someone
                        // changes their mind, and a real trackpad does not fire in that case either.
                        val inside = ev.x >= 0 && ev.y >= 0 && ev.x <= v.width && ev.y <= v.height
                        if (inside) click(button)
                    }
                    MotionEvent.ACTION_CANCEL ->
                        v.setBackgroundColor(Color.parseColor(padColor()))
                }
                true
            }
        }

        fun seam(): View = View(context).apply { setBackgroundColor(Color.parseColor(seamColor())) }

        val third = android.widget.LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f)
        val inset = (SEAM_INSET_DP * density).toInt()
        val hair = android.widget.LinearLayout.LayoutParams(
            seamPx, ViewGroup.LayoutParams.MATCH_PARENT,
        ).apply { topMargin = inset; bottomMargin = inset }
        zones.clear(); seams.clear()
        val l = zone(BTN_LEFT); val m = zone(BTN_MIDDLE); val r2 = zone(BTN_RIGHT)
        val s1 = seam(); val s2 = seam()
        zones.addAll(listOf(l, m, r2)); seams.addAll(listOf(s1, s2))
        band.addView(l, third); band.addView(s1, hair)
        band.addView(m, third); band.addView(s2, hair)
        band.addView(r2, third)
        this.band = band
        return band
    }

    // -----------------------------------------------------------------------------------------
    // What a host may ask of it
    // -----------------------------------------------------------------------------------------

    fun clickButton(button: Int) = click(button)

    fun tapKeySym(keysym: Int) = tapKey(keysym)

    /**
     * One keystroke with `mods` applied, holding each modifier only for the duration of the tap.
     *
     * ## Why this exists instead of latching the modifiers on the laptop
     *
     * Holding a modifier down between keystrokes is what the full-screen keyboard did first, and it
     * **turned on Slow Keys on the laptop**. GNOME arms a set of keyboard accessibility shortcuts by
     * default (`org.gnome.desktop.a11y.keyboard enable`), and one of them is *hold Shift for eight
     * seconds*. A latch is a UI state that can sit there for minutes while someone decides what to type,
     * so the phone was holding Shift far past that threshold and the laptop dutifully enabled a feature
     * that makes every key need a 300 ms press. The user's own physical keyboard stopped working
     * properly, which is about as far from "independent" as this could get.
     *
     * So a keyboard latch is now **phone-side intent**, and it is applied atomically: modifiers down,
     * key, modifiers up, in one burst on the critical path. The modifier is held for the length of a
     * keystroke rather than the length of a thought, so no accessibility shortcut can ever see a hold —
     * and a forgotten latch cannot leave anything pressed on the laptop at all.
     *
     * Released in reverse order, which costs nothing and matches how a hand lets go of a chord.
     *
     * ## What it will not press twice
     *
     * A modifier already latched *by the pad* — from the extra-keys row, where holding really is the
     * point because Ctrl+drag needs it — is skipped, for the reason [ctrlKey] gives at length: the
     * press would be a second press of a held key, and the release would silently drop the user's latch.
     * So the two mechanisms compose instead of fighting, which is what the original note about sharing
     * one set of latches was actually protecting.
     */
    fun tapKeyWithMods(keysym: Int, mods: Set<Int>) {
        val toBracket = mods.filter { it !in latchedMods }
        for (m in toBracket) criticalSend(keyOp(m, true))
        criticalSend(keyOp(keysym, true))
        criticalSend(keyOp(keysym, false))
        for (m in toBracket.asReversed()) criticalSend(keyOp(m, false))
    }

    /**
     * The modifiers currently held down on the laptop by a latch of ours, in the order they went down.
     *
     * A `LinkedHashSet` rather than a flag each, because the set is what the hosts render and what
     * [releaseAll] has to walk, and because several at once is the point — Ctrl+Shift+a-key is a real
     * request and two booleans consulted in the wrong order is how one of them gets stranded.
     */
    private val latchedMods = LinkedHashSet<Int>()

    /** Which modifiers are latched down. Read-only: [toggleModifier] is the only way in. */
    val latchedModifiers: Set<Int> get() = latchedMods

    fun isLatched(keysym: Int) = keysym in latchedMods

    /** Called whenever a modifier latches or lets go, so a host's button can show it. */
    var onModifiersChanged: ((Set<Int>) -> Unit)? = null

    /**
     * Press a modifier and leave it pressed, or let go of one already pressed. Returns the new state.
     *
     * The critical path, both ways, and for the reason [ctrlKey] gives at length: `offerInput` drops when
     * the outbound buffer is full, and the dropped op here would be a **release**, leaving a modifier
     * held on a laptop where every later keystroke becomes a shortcut and nothing on the phone can lift
     * it. A latch is exactly a press whose release has been deliberately withheld, so the release is the
     * one op in this class that may never be lost.
     *
     * There is no fourth state and no timeout: it goes down when asked and comes up when asked or when
     * the pad leaves the screen ([releaseAll]). A modifier that let itself go after a while would be
     * worse than either — the keystroke that arrives a moment later would be the one that told you.
     */
    fun toggleModifier(keysym: Int): Boolean {
        val nowDown = keysym !in latchedMods
        if (nowDown) latchedMods.add(keysym) else latchedMods.remove(keysym)
        criticalSend(keyOp(keysym, nowDown))
        refreshStatus(
            if (nowDown) "${modName(keysym)} held down — press it again to let go"
            else "${modName(keysym)} released"
        )
        onModifiersChanged?.invoke(latchedMods)
        cornerKeys.invalidate()
        return nowDown
    }

    /** Let go of every latched modifier. Silent when there are none, which is the normal case. */
    private fun releaseModifiers() {
        if (latchedMods.isEmpty()) return
        // Copied before the walk: `toggleModifier` mutates the set, and the release of one modifier must
        // not depend on the iteration order surviving it.
        for (k in latchedMods.toList()) {
            latchedMods.remove(k)
            criticalSend(keyOp(k, false))
        }
        onModifiersChanged?.invoke(latchedMods)
        cornerKeys.invalidate()
    }

    private fun modName(keysym: Int) = when (keysym) {
        KS_CONTROL_L -> "Ctrl"
        KS_ALT_L -> "Alt"
        KS_SHIFT_L -> "Shift"
        KS_SUPER_L -> "Super"
        else -> "modifier"
    }

    /** Toggle the Hold latch. Returns the new state, so a host need not track it separately. */
    fun toggleHold(): Boolean {
        dragLatched = !dragLatched
        if (dragLatched) {
            pressButton(BTN_LEFT, true)
            refreshStatus("left button held — drag on the pad, press again to drop")
        } else {
            releaseHeldButton()
            mode = Mode.IDLE
            refreshStatus("dropped")
        }
        onHoldChanged?.invoke(dragLatched)
        return dragLatched
    }

    var reverseScrollEnabled: Boolean
        get() = reverseScroll
        set(value) {
            reverseScroll = value
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                .edit()
                .putBoolean(KEY_REVERSE_SCROLL, value)
                .apply()
            refreshStatus(
                if (value) "scroll reversed — strip and two fingers both" else "scroll back to normal"
            )
        }

    /** Type a string on the laptop. False when there was nothing to send. */
    fun sendText(text: String): Boolean {
        if (text.isEmpty()) {
            refreshStatus("nothing to send")
            return false
        }
        criticalSend(buildJsonObject { put("op", "text"); put("text", text) })
        refreshStatus("sent ${text.length} character(s)")
        return true
    }

    /**
     * Let go of everything, exactly as the activity's `onPause` did.
     *
     * A host must call this when the pad leaves the screen. A left button left down on the laptop cannot
     * be released from the phone once this view is gone.
     */
    fun releaseAll() {
        handler.removeCallbacks(longPress)
        releaseHeldButton()
        highlightStrip(false)
        // Every latched modifier, because a latch is a press with its release withheld and this is where
        // the withholding has to stop. Ctrl left down on the laptop with this screen gone turns every
        // keystroke there into a shortcut, and the phone that did it is no longer showing anything that
        // could undo it — a bug that manifests entirely outside the app.
        releaseModifiers()
        cornerKeys.abandon()
        // The joystick holds no key between events, but it does have a repeat timer, and one left running
        // would go on typing arrows into a laptop whose phone has put this screen away.
        joystick.abandon()
        mode = Mode.IDLE
    }

    /** Flush any pending motion immediately. */
    fun flushPending() = flushNow()

    private fun onPadTouch(ev: MotionEvent): Boolean {
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                // Claim the gesture for the pad before anything else can.
                //
                // The standalone activity never needed this — its root is deliberately not a scrolling
                // container, for exactly this reason. Embedded in the app's Trackpad tab the pad sits
                // under a horizontal pager, which would otherwise take any rightward drag as a page
                // swipe: moving the pointer right would flick to the next tab and the pad would be
                // useless. Compose's AndroidViewHolder forwards this call to its own gesture handling,
                // so this one line is what makes the embedded pad possible at all.
                //
                // Set on every DOWN rather than once at construction: the flag is cleared by the parent
                // when a gesture ends, so it has to be re-asserted per gesture.
                parent?.requestDisallowInterceptTouchEvent(true)
                maxPointers = 1
                // Reset with `maxPointers`, because they are the two halves of one question: how many
                // fingers this gesture ever had, and whether it has already been answered.
                multiTapFired = false
                multiDownAtMs = ev.eventTime
                downX = ev.x; downY = ev.y
                lastX = ev.x; lastY = ev.y
                downTimeMs = ev.eventTime
                lastMoveTimeMs = ev.eventTime
                scrollNotches = 0

                // The strip is decided here, ahead of everything else that looks at a press —
                // ahead of the double-tap window and ahead of the Hold latch. Both of those are
                // about dragging, and a finger on the scroll strip is not dragging.
                //
                // Letting it win while latched is not an oversight but the point: holding the left
                // button and then scrolling with the strip is how a selection is extended past the
                // bottom of the laptop's window, which is precisely the job the latch was added
                // for and which the pad alone cannot do.
                if (ev.x >= pad.width - stripPx) {
                    mode = Mode.STRIP
                    stripPointerId = ev.getPointerId(0)
                    stripRefY = ev.y
                    stripAccumY = 0f
                    highlightStrip(true)
                    return true
                }

                // Double-tap-drag, which is how selecting text on a trackpad actually works.
                //
                // The long-press drag alone was not enough, and the reason is in ACTION_MOVE below: moving
                // past the slop switches to MOVING and cancels the long-press timer, so a press that starts
                // moving before 400ms can never become a drag. Selecting text is exactly that gesture —
                // people put a finger down and immediately draw across the words — so it always came out as
                // a bare pointer move with no button held, and nothing got selected.
                //
                // Tap, then press again and move: the button goes down on this second press, so there is no
                // timer to beat and no need to hold still first.
                val doubleTap = ev.eventTime - lastTapTimeMs < DOUBLE_TAP_MS &&
                    hypot(ev.x - lastTapX, ev.y - lastTapY) < doubleTapSlopPx
                if (doubleTap) {
                    // Consumed, so a third tap starts over rather than re-arming a drag.
                    lastTapTimeMs = 0L
                    mode = Mode.DRAGGING
                    pressButton(BTN_LEFT, true)
                    pad.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                    refreshStatus("dragging — lift to drop")
                } else if (dragLatched) {
                    // The Hold button already put the button down. Motion drags straight away, and the
                    // finger may lift and start again as many times as the selection needs.
                    mode = Mode.DRAGGING
                } else {
                    mode = Mode.UNDECIDED
                    handler.postDelayed(longPress, LONG_PRESS_MS)
                }
            }

            MotionEvent.ACTION_POINTER_DOWN -> {
                maxPointers = maxOf(maxPointers, ev.pointerCount)
                multiDownAtMs = ev.eventTime
                // A second finger cancels the long press: two fingers are a scroll, and a
                // held button plus a scroll is a gesture nobody asked for.
                handler.removeCallbacks(longPress)
                // A strip scroll stays a strip scroll — see [Mode.STRIP]. Handing it to the
                // two-finger path would re-seat the reference on the centroid of two fingers and
                // jerk the page by half the distance between them, mid-scroll.
                if (mode != Mode.DRAGGING && mode != Mode.STRIP && ev.pointerCount == 2) {
                    mode = Mode.SCROLLING
                    scrollAccumY = 0f; scrollAccumX = 0f
                    scrollRefY = centroidY(ev); scrollRefX = centroidX(ev)
                } else if (mode == Mode.SCROLLING && ev.pointerCount >= 3) {
                    // ── Re-seat the reference when a third finger lands ────────────────
                    //
                    // This is why the three-finger middle click did not work. The reference is the
                    // centroid of *two* fingers, captured above. A third finger moves the centroid to a
                    // materially different point — so the stillness test at POINTER_UP was comparing a
                    // three-finger centroid against a two-finger reference and finding them far apart,
                    // every time. The gesture was recognised as "moved" and no click was sent.
                    //
                    // Re-seating fixes a second thing the STRIP comment above warns about in its own
                    // case: without it, adding a finger mid-scroll jerks the page by a fraction of the
                    // distance between the fingers, because the next MOVE measures from the old point.
                    scrollAccumY = 0f; scrollAccumX = 0f
                    scrollRefY = centroidY(ev); scrollRefX = centroidX(ev)
                }
            }

            MotionEvent.ACTION_MOVE -> when (mode) {
                Mode.UNDECIDED -> {
                    if (hypot(ev.x - downX, ev.y - downY) > tapSlopPx) {
                        mode = Mode.MOVING
                        handler.removeCallbacks(longPress)
                        // Motion accumulates from here, not from the down point: the slop
                        // distance is the price of deciding, and replaying it would make every
                        // gesture start with a jump.
                        lastX = ev.x; lastY = ev.y; lastMoveTimeMs = ev.eventTime
                        accumulate(ev)
                    }
                }
                Mode.MOVING, Mode.DRAGGING -> accumulate(ev)
                Mode.SCROLLING -> scrollFrom(ev)
                Mode.STRIP -> stripScrollFrom(ev)
                else -> {}
            }

            MotionEvent.ACTION_POINTER_UP -> {
                if (mode == Mode.SCROLLING) {
                    // Two-finger tap: two fingers, briefly, without travelling far enough to have
                    // emitted a notch. Checked here rather than on the final UP because the finger
                    // positions are still meaningful while both are reported.
                    // Measured from the last finger to land, not the first. Three fingers arrive over
                    // tens of milliseconds, and timing a three-finger tap from the first contact spends
                    // most of the window before the gesture has even formed.
                    val quick = ev.eventTime - multiDownAtMs < TAP_MS
                    val still = hypot(centroidX(ev) - scrollRefX, centroidY(ev) - scrollRefY) < tapSlopPx
                    // Once per gesture, not once per lifted finger. A three-finger tap reports
                    // ACTION_POINTER_UP twice on its way down to one finger, so without this guard the
                    // middle click would be sent twice — and a double middle click in a browser opens
                    // and immediately closes a tab, which looks like nothing happening.
                    if (scrollNotches == 0 && quick && still && !multiTapFired) {
                        multiTapFired = true
                        // `maxPointers` rather than the current count, because by the time a finger is
                        // lifting the count has already fallen. Three fingers is the middle button, the
                        // convention everywhere a trackpad has one.
                        if (maxPointers >= 3) {
                            click(BTN_MIDDLE)
                            refreshStatus("middle click")
                        } else {
                            click(BTN_RIGHT)
                            refreshStatus("right click")
                        }
                    }
                }
                if (mode == Mode.STRIP) {
                    // A strip scroll ends when *its* finger lifts, not when any finger does. A
                    // second finger brushing the pad and leaving must not cut the scroll short.
                    if (ev.getPointerId(ev.actionIndex) == stripPointerId) {
                        highlightStrip(false)
                        mode = Mode.SPENT
                    }
                } else if (mode != Mode.DRAGGING) {
                    // Whatever it was, it is over. The finger left behind is not a new gesture.
                    mode = Mode.SPENT
                }
            }

            MotionEvent.ACTION_UP -> {
                handler.removeCallbacks(longPress)
                highlightStrip(false)
                when (mode) {
                    Mode.UNDECIDED ->
                        if (ev.eventTime - downTimeMs < TAP_MS) {
                            click(BTN_LEFT)
                            refreshStatus("left click")
                            // Remembered so the next press can turn into a drag. Only a real tap arms it:
                            // a move or a scroll leaves the window closed, which is what stops an
                            // ordinary two-finger scroll from arming a phantom drag.
                            lastTapTimeMs = ev.eventTime
                            lastTapX = ev.x; lastTapY = ev.y
                        }
                    Mode.DRAGGING -> {
                        // Not while latched: the Hold button owns the button until it is pressed again, and
                        // releasing here would end the selection every time the finger reached the edge of
                        // the pad and had to be repositioned.
                        if (dragLatched) {
                            refreshStatus("still holding — press Hold to drop")
                        } else {
                            releaseHeldButton()
                            refreshStatus("dropped")
                        }
                    }
                    else -> {}
                }
                mode = Mode.IDLE
            }

            MotionEvent.ACTION_CANCEL -> {
                // The gesture was taken away — a system edge gesture, or the window losing focus.
                // Same reasoning as onPause: a held button must be released or it stays held.
                handler.removeCallbacks(longPress)
                releaseHeldButton()
                highlightStrip(false)
                mode = Mode.IDLE
            }
        }
        return true
    }

    /** Apply the acceleration curve to one sample and add it to the pending motion. */
    private fun accumulate(ev: MotionEvent) {
        val dx = ev.x - lastX
        val dy = ev.y - lastY
        // eventTime is monotonic but samples can share a millisecond; a zero dt would make the
        // speed infinite and every such sample would run at GAIN_MAX.
        val dt = (ev.eventTime - lastMoveTimeMs).coerceAtLeast(1L)
        lastX = ev.x; lastY = ev.y; lastMoveTimeMs = ev.eventTime

        val speedDpPerMs = (hypot(dx, dy) / density) / dt
        val gain = (GAIN_BASE + GAIN_SLOPE * speedDpPerMs).coerceAtMost(GAIN_MAX)

        // Kept as doubles all the way to the wire. The op takes an f64 and Mutter accepts
        // fractional relative motion, so rounding here would quantise slow drags — with a gain
        // under 1.0, rounding a 1 px sample to 0 would make careful aiming stop working entirely.
        pendingDx += dx * gain
        pendingDy += dy * gain

        if (!flushQueued) {
            flushQueued = true
            handler.postDelayed(flush, MOTION_INTERVAL_MS)
        }
    }

    /** Two-finger travel to discrete scroll notches. */
    private fun scrollFrom(ev: MotionEvent) {
        if (ev.pointerCount < 2) return
        val cy = centroidY(ev)
        val cx = centroidX(ev)
        scrollAccumY += cy - scrollRefY
        scrollAccumX += cx - scrollRefX
        scrollRefY = cy; scrollRefX = cx

        // Discrete notches, because the op is NotifyPointerAxisDiscrete — a wheel click, not a
        // pixel delta. Sub-notch travel stays in the accumulator instead of being discarded, so
        // slow scrolling still eventually scrolls rather than doing nothing at all.
        val downY = notchesFrom(scrollAccumY, scrollNotchPx)
        if (downY != 0) {
            scrollAccumY -= downY * scrollNotchPx
            emitScroll(0, downY * scrollSign())
        }
        val acrossX = notchesFrom(scrollAccumX, scrollNotchPx)
        if (acrossX != 0) {
            scrollAccumX -= acrossX * scrollNotchPx
            emitScroll(1, acrossX * scrollSign())
        }
    }

    /**
     * One finger on the right-edge strip, to discrete scroll notches.
     *
     * Same accumulator shape as [scrollFrom] and the same [emitScroll], so a notch from the strip
     * is indistinguishable on the wire from a notch from two fingers — there is one scroll path to
     * the laptop and one place the sign is decided.
     *
     * Vertical only. The strip is 48 dp wide — 84 px on the target phone — so horizontal travel
     * inside it is the thumb rolling, not an axis anyone is aiming.
     */
    private fun stripScrollFrom(ev: MotionEvent) {
        val i = ev.findPointerIndex(stripPointerId)
        // The strip's finger is not in this event. Happens on the ACTION_POINTER_UP that removes
        // it; doing nothing is right, because there is no travel to attribute to it.
        if (i < 0) return
        val y = ev.getY(i)
        stripAccumY += y - stripRefY
        stripRefY = y

        val notches = notchesFrom(stripAccumY, stripNotchPx)
        if (notches != 0) {
            stripAccumY -= notches * stripNotchPx
            emitScroll(0, notches * scrollSign())
        }
    }

    /**
     * How many whole notches of travel `accum` holds, signed. Zero when there is not one yet.
     *
     * Extracted so both scroll paths report *one* event carrying N notches instead of N events each
     * carrying one — and that difference is the whole reason this function exists.
     *
     * Both paths used to emit in a `while` loop, so a quick swipe produced a burst of single-step wheel
     * events all stamped within the same millisecond. Native toolkits process each one. Chromium
     * coalesces wheel events per frame, so a burst of twenty arriving together can be collapsed into
     * roughly one notch of actual scrolling — which is why the user found the strip scrolled everything
     * *except* the Electron app, while the two-finger gesture worked there. Two fingers were not doing
     * anything smarter; their notch is 20dp against the strip's 12dp, so the same swipe produced fewer
     * events and stayed under whatever Chromium tolerates. That made it look like a strip bug rather than
     * a rate problem.
     *
     * A real mouse wheel spun fast sends discrete clicks too, and one event with a count is exactly how
     * that is represented, so this is also the more faithful shape.
     */
    private fun notchesFrom(accum: Float, notchPx: Float): Int =
        if (notchPx <= 0f) 0 else (accum / notchPx).toInt()

    /** The sign every scroll notch is multiplied by — natural, or flipped by the Rev toggle. */
    private fun scrollSign() = if (reverseScroll) -SCROLL_STEPS_SIGN else SCROLL_STEPS_SIGN

    private fun highlightStrip(on: Boolean) =
        stripMark.setBackgroundColor(Color.parseColor(if (on) stripActiveColor() else stripColor()))

    private fun emitScroll(axis: Int, steps: Int) {
        // Counted in notches, not calls, now that one call can carry several. The two-finger tap test
        // asks whether *any* scrolling happened, so it would still have worked either way — but a
        // counter named for notches that counts events is the kind of small lie that survives until
        // someone builds something on it.
        scrollNotches += kotlin.math.abs(steps)
        // `offer`, like motion: a notch lost to a congested link is one line of scroll, and the
        // gesture is still producing more.
        offerInput(buildJsonObject {
            put("op", "scroll")
            put("axis", axis)
            put("steps", steps)
        })
    }

    private fun centroidX(ev: MotionEvent): Float {
        var s = 0f
        for (i in 0 until ev.pointerCount) s += ev.getX(i)
        return s / ev.pointerCount
    }

    private fun centroidY(ev: MotionEvent): Float {
        var s = 0f
        for (i in 0 until ev.pointerCount) s += ev.getY(i)
        return s / ev.pointerCount
    }

    // ---------------------------------------------------------------------------------------
    // Buttons, keys, text
    // ---------------------------------------------------------------------------------------

    private fun pressButton(button: Int, pressed: Boolean) {
        if (button == BTN_LEFT) buttonHeld = pressed
        // Before the press, so a pointer move already in the accumulator cannot be delivered
        // *after* the button goes down and turn a click into a one-pixel drag.
        if (pressed) flushNow()
        criticalSend(buildJsonObject {
            put("op", "button")
            put("button", button)
            put("pressed", pressed)
        })
    }

    private fun click(button: Int) {
        pressButton(button, true)
        pressButton(button, false)
    }

    private fun releaseHeldButton() {
        if (buttonHeld) pressButton(BTN_LEFT, false)
        // Reported rather than poked: the Hold button belongs to whatever is hosting the pad, and this
        // class no longer knows whether that is a View or a composable. The callback fires even when the
        // latch was already off, because a host that missed one edge would show a button that lies.
        onHoldChanged?.invoke(false)
        // Cleared here too, so a latch can never survive onPause: a left button left down on the laptop
        // with this screen gone is unrecoverable from the phone.
        dragLatched = false
    }

    private fun keyOp(keysym: Int, pressed: Boolean): JsonObject =
        buildJsonObject { put("op", "key"); put("keysym", keysym); put("pressed", pressed) }

    private fun tapKey(keysym: Int) {
        criticalSend(keyOp(keysym, true))
        criticalSend(keyOp(keysym, false))
    }

    /**
     * Ctrl+key: four ops, all on the critical path, in one burst.
     *
     * The path is not a preference. `criticalSend` queues into a channel with a single consumer, so the
     * four arrive in this order and none can be dropped — where `offerInput` drops when the outbound
     * buffer is full, which for motion is invisible and here would leave **Ctrl held down on the
     * laptop**, turning every later keystroke into a shortcut with nothing on the phone able to lift it.
     * That is the same failure the class note describes for a held mouse button, and it is worse: a
     * stuck button is at least visible in the pointer.
     *
     * Two `key` ops with `pressed` true/false bracketing the tap rather than a modifier field, because
     * `NotifyKeyboardKeysym` has no modifier argument — the laptop's compositor tracks held modifiers
     * exactly as it does for a physical keyboard.
     */
    private fun ctrlKey(keysym: Int) {
        // A latched Ctrl is already down, and the bracket would be wrong at both ends: the press would be
        // a second press of a held key, and — the part that matters — the release would silently drop the
        // user's latch. Nothing on screen would explain that, and the next keystroke they meant as a
        // shortcut would arrive as a letter. So when Ctrl is latched this is just the key.
        val bracket = !isLatched(KS_CONTROL_L)
        if (bracket) criticalSend(keyOp(KS_CONTROL_L, true))
        criticalSend(keyOp(keysym, true))
        criticalSend(keyOp(keysym, false))
        if (bracket) criticalSend(keyOp(KS_CONTROL_L, false))
    }

    /**
     * Shift+key, the same four ops as [ctrlKey] and for the same reasons.
     *
     * Separate function rather than a modifier parameter on [ctrlKey] because the *latch* check has to
     * name the right modifier: a user holding Shift from the extra-keys row must not have that latch
     * silently released by this call's closing bracket. That is the failure the joystick's Ctrl ring
     * already guards against, and getting it wrong here would leave Shift stuck down on the laptop —
     * every later keystroke arriving as a capital, with nothing on the phone to explain it.
     */
    private fun shiftKey(keysym: Int) {
        val bracket = !isLatched(KS_SHIFT_L)
        if (bracket) criticalSend(keyOp(KS_SHIFT_L, true))
        criticalSend(keyOp(keysym, true))
        criticalSend(keyOp(keysym, false))
        if (bracket) criticalSend(keyOp(KS_SHIFT_L, false))
    }

    private fun flushNow() {
        handler.removeCallbacks(flush)
        flushQueued = false
        flush.run()
    }

    private fun offerInput(body: JsonObject) {
        if (OrbitBus.offer("input", body)) sent++ else dropped++
    }

    private fun criticalSend(body: JsonObject) {
        if (critical.trySend(body).isSuccess) sent++ else dropped++
    }

    /**
     * The one consumer of [critical], started while the pad is on screen.
     *
     * **This was lost in the extraction and it broke every press.** The drain used to live in the
     * activity's `onCreate`; moving the channel here without it meant buttons, the click zones, keys and
     * text all queued into an unbounded channel that nothing ever read. Motion and scrolling kept working
     * because they take the other path — `OrbitBus.offer` straight from the UI thread — which is exactly
     * why the symptom was "the pointer works but nothing clicks", and why it was not obvious from the
     * code that anything was missing.
     *
     * Worse, `criticalSend` counts a successful `trySend` as sent, so the status line reported events the
     * laptop never received. A silent queue is bad; a silent queue with a counter agreeing with you is
     * how a bug survives a demo.
     *
     * One consumer, deliberately: a press must never overtake its own release, and a second collector
     * would make that ordering a race. Tied to the window rather than to construction so a pad in a tab
     * stops sending when it leaves the screen and resumes when it returns — an `Activity`-lifetime scope
     * would keep a detached pad's queue alive and replay it on the next attach.
     */
    private var drain: kotlinx.coroutines.Job? = null

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        if (drain?.isActive == true) return
        drain = scope.launch {
            for (body in critical) {
                // `send`, not `offer`: this path exists for events whose loss is a correctness bug rather
                // than a cosmetic one. A dropped release leaves a button or a key held down on the laptop
                // with nothing coming that would ever lift it.
                OrbitBus.send("input", body)
            }
        }
    }

    override fun onDetachedFromWindow() {
        // Let go of anything held before the queue stops being read, or the release itself would be the
        // event left sitting in it.
        releaseAll()
        flushNow()
        drain?.cancel()
        drain = null
        super.onDetachedFromWindow()
    }


    private fun refreshStatus(note: String?) {
        val link = if (OrbitBus.linkUp.value) "link up" else "LINK DOWN — nothing is reaching the laptop"
        val drops = if (dropped > 0) ", $dropped dropped (outbound buffer full)" else ""
        onStatus?.invoke(listOfNotNull(link, "$sent events sent$drops", note).joinToString(" · "))
    }
}
