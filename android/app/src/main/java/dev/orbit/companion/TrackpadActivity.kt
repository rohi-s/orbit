package dev.orbit.companion

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlin.math.abs
import kotlin.math.hypot

/**
 * The phone as a trackpad and keyboard for the laptop. Sends the `input` plugin's `pointer`,
 * `button`, `scroll`, `key` and `text` ops, and nothing else.
 *
 * ## Why this is not part of the mirroring screen
 *
 * [MirrorOutActivity] also forwards input, but it forwards *touch* at absolute coordinates in the
 * video's pixel space — it is a remote touchscreen, and it only makes sense while you are looking
 * at the picture. This screen is for the opposite posture: you are looking at the **laptop**, and
 * the phone is the input device in your hand. There is no video in either direction here.
 *
 * That posture is what makes it cheap. `daemon/src/stream/input.rs` needs a screencast-associated
 * RemoteDesktop session only for `NotifyPointerMotionAbsolute` and the touch calls; relative
 * motion, buttons, scroll and keysyms work on a session opened with `open_relative_only`. So this
 * screen deliberately uses **relative** pointer motion exclusively: no virtual monitor is created,
 * no encoder runs, and the feature works even when `orbitctl input status` reports
 * `absolute_available: false`.
 *
 * ## There is no acknowledgement, and the UI says so
 *
 * `daemon/src/plugin/input.rs` never replies. It applies an event or counts a refusal, and the
 * refusal reasons — virtual input off, rate limit hit, unknown op — stay on the laptop. This is
 * not something the phone can discover: the laptop's identity packet lists `input` among its
 * plugins whether or not it is *enabled*, because the registry lists every registered plugin.
 *
 * So the status line here reports only what this phone actually knows: whether the link is up, how
 * many packets were handed to it, and how many the outbound buffer refused. Everything else is
 * stated as an instruction rather than a diagnosis — virtual input is off by default on the laptop
 * and needs `orbitctl input on`, and if the pointer is not moving that is the first thing to check.
 * Inventing a status here ("laptop refused") would be a guess, and a wrong guess sends the user
 * looking in the wrong place.
 *
 * ## Two send paths, on purpose
 *
 * Motion and scroll go through [OrbitBus.offer] from the UI thread. `offer` drops when the
 * outbound buffer is full, and that is the correct behaviour for motion: a lost move is invisible
 * because the next one supersedes it, whereas suspending the UI thread for buffer space would
 * stutter the very gesture being reported. This is the same reasoning as
 * `MirrorOutActivity.sendTouch`.
 *
 * Buttons, keys and text take the *other* path — a channel drained by one coroutine calling
 * [OrbitBus.send]. A dropped press is a nuisance; a dropped **release** leaves the laptop with a
 * mouse button or a key held down and no event coming that would ever lift it. That is a
 * correctness bug, so those events get backpressure and strict ordering (one consumer, so a
 * press can never overtake its release).
 */
class TrackpadActivity : Activity() {

    /**
     * The pad itself now lives in [TrackpadPad]; this activity is only its host.
     *
     * Extracted so the same gestures can appear in the app's Trackpad tab and in a full-screen mode
     * without a second implementation. The alternative was rebuilding them in Compose for the tab, which
     * would have silently lost the parts that took longest to get right: the double-tap drag, the Hold
     * latch, the 48dp strip with its 12dp notch, `Rev`, and the notch coalescing that made the strip
     * scroll Electron apps. Everything above about latency, the two send paths and the absent
     * acknowledgement is still true — it just lives next door now.
     */
    private lateinit var padView: TrackpadPad
    private lateinit var status: TextView
    private lateinit var entry: EditText
    private var hold: Button? = null
    private var arrows: LinearLayout? = null
    private var rev: Button? = null
    private var density = 1f

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        density = resources.displayMetrics.density

        // Deliberately NOT inside a ScrollView. A vertical scroll container would claim exactly the
        // vertical drags the pad exists to read — the pad would work for a moment and then the whole
        // screen would start scrolling mid-gesture. (The pad now also asserts
        // requestDisallowInterceptTouchEvent, but this root stays flat regardless: defence in depth for
        // the surface people actually use most.)
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad(12), pad(12), pad(12), pad(12))
            // The joystick's expansion is drawn outside the pad — over the click band above it and past
            // the pad's bottom edge below — so nothing between it and the window may clip children. The
            // pad's own `clipChildren = false` covers the first half; this covers the second.
            clipChildren = false
        }

        status = TextView(this).apply { textSize = 12f }
        root.addView(status, row())

        padView = TrackpadPad(this).apply {
            onStatus = { line -> status.text = line }
            onHoldChanged = { latched -> hold?.text = if (latched) "Holding" else "Hold" }
            // The fallback arrow row, shown only while the joystick has no room. Never both.
            onJoystickShown = { shown -> arrows?.visibility = if (shown) View.GONE else View.VISIBLE }
        }
        // weight 1: the pad takes whatever the controls leave, so it is as large as it can be on any
        // screen without a hard-coded height that overflows on a small one.
        // Raised, not reordered: a `LinearLayout` lays its children out in index order, so bringing the
        // pad to the front would move it down the screen. Z only changes what draws over what, which is
        // all that is wanted — the half of the joystick's bloom that falls below the pad would otherwise
        // be painted over by the button rows that come after it.
        padView.translationZ = 1f
        root.addView(padView, LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f
        ).apply { topMargin = pad(8); bottomMargin = pad(8) })

        // Explicit buttons. Gestures cover the common cases, but a two-finger tap is a guess about
        // intent and middle-click has no natural gesture at all — so the unambiguous version is always
        // one tap away.
        root.addView(LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            addView(clickButton("Left", TrackpadPad.BTN_LEFT), weighted())
            addView(clickButton("Middle", TrackpadPad.BTN_MIDDLE), weighted())
            addView(clickButton("Right", TrackpadPad.BTN_RIGHT), weighted())
            addView(holdButton(), weighted())
            addView(reverseButton(), weighted())
        }, row())

        root.addView(LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            addView(keyButton("Esc", TrackpadPad.KS_ESCAPE), weighted())
            addView(keyButton("Tab", TrackpadPad.KS_TAB), weighted())
            addView(keyButton("Bksp", TrackpadPad.KS_BACKSPACE), weighted())
            addView(keyButton("Enter", TrackpadPad.KS_RETURN), weighted())
            addView(keyButton("Super", TrackpadPad.KS_SUPER_L), weighted())
        }, row())

        // The arrow/Home/End row is gone: the joystick drawn under the pad sends all six, plus Page
        // Up/Down and the Ctrl+ variants that no row of six buttons had room for. Six targets to aim at
        // individually became one place to put a thumb, so keeping the row would have been two ways to
        // say the same thing with the worse one taking up the space.
        //
        // Esc/Tab/Bksp/Enter/Super stay. They are not directions and no gesture expresses them \u2014 Super
        // in particular is the only way to reach the GNOME overview.
        //
        // The row below is built and kept GONE rather than not built at all, because the joystick can be
        // absent: it measures itself away when there is not enough room for it *and* a usable pad. Left
        // out entirely, that case would have no way to send an arrow. Never both at once \u2014 see
        // TrackpadPad.onJoystickShown.
        arrows = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            visibility = View.GONE
            addView(keyButton("Home", TrackpadPad.KS_HOME), weighted())
            addView(keyButton("\u2190", TrackpadPad.KS_LEFT), weighted())
            addView(keyButton("\u2191", TrackpadPad.KS_UP), weighted())
            addView(keyButton("\u2193", TrackpadPad.KS_DOWN), weighted())
            addView(keyButton("\u2192", TrackpadPad.KS_RIGHT), weighted())
            addView(keyButton("End", TrackpadPad.KS_END), weighted())
        }
        root.addView(arrows, row())

        entry = EditText(this).apply {
            hint = "type on the laptop"
            textSize = 15f
        }
        root.addView(entry, row())

        root.addView(LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            addView(Button(this@TrackpadActivity).apply {
                text = "Send"
                setOnClickListener { if (padView.sendText(entry.text.toString())) entry.setText("") }
            }, weighted())
            addView(Button(this@TrackpadActivity).apply {
                text = "Send + Enter"
                setOnClickListener {
                    if (padView.sendText(entry.text.toString())) {
                        entry.setText("")
                        padView.tapKeySym(TrackpadPad.KS_RETURN)
                    }
                }
            }, weighted())
        }, row())

        root.addView(TextView(this).apply {
            textSize = 11f
            text = "Virtual input is OFF by default on the laptop. Run `orbitctl input on` there first; " +
                "`relative` is enough for the pad and cheaper than binding a screen."
        }, row())

        setContentView(root)
        padView.onStatus?.invoke(null)
    }

    /**
     * Let go of everything the laptop might still think is held.
     *
     * Delegated, because the pad owns the state. A button left down on the laptop with this screen gone
     * cannot be released from the phone afterwards, which is why this is on pause rather than destroy.
     */
    override fun onPause() {
        padView.releaseAll()
        super.onPause()
    }

    override fun onDestroy() {
        padView.releaseAll()
        padView.flushPending()
        super.onDestroy()
    }

    // -----------------------------------------------------------------------------------------
    // Host chrome. Everything here draws; nothing here decides.
    // -----------------------------------------------------------------------------------------

    private fun clickButton(label: String, button: Int) = Button(this).apply {
        text = label
        textSize = 13f
        setOnClickListener { padView.clickButton(button) }
    }

    private fun holdButton() = Button(this).apply {
        hold = this
        text = "Hold"
        textSize = 13f
        // The label follows the pad's own report rather than this listener's guess, so a latch dropped
        // by onPause or by a cancelled gesture cannot leave the button claiming it is still held.
        setOnClickListener { padView.toggleHold() }
    }

    private fun reverseButton() = Button(this).apply {
        rev = this
        text = reverseLabel()
        textSize = 13f
        setOnClickListener {
            padView.reverseScrollEnabled = !padView.reverseScrollEnabled
            text = reverseLabel()
        }
    }

    /**
     * The tick is the whole state indicator, and it has to survive the theme.
     *
     * Theme.Orbit renders button labels in capitals, so a lower-case marker would be invisible — found by
     * dumping the live view tree, not by reading the code.
     */
    private fun reverseLabel() = if (padView.reverseScrollEnabled) "Rev \u2713" else "Rev"

    private fun keyButton(label: String, keysym: Int) = Button(this).apply {
        text = label
        textSize = 13f
        setOnClickListener { padView.tapKeySym(keysym) }
    }

    private fun pad(dp: Int) = (dp * density).toInt()

    private fun row() = LinearLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT
    )

    private fun weighted() = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
}
