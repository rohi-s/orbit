package dev.orbit.companion

import android.app.Activity
import android.app.KeyguardManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import kotlin.math.abs

/**
 * The whole screen, while the phone is ringing, with one gesture that stops it.
 *
 * ## Why a screen and not the notification button
 *
 * The notification's Stop button works and is kept as the fallback, but it is the wrong target for the
 * moment it is used in. This feature exists for a phone you have just found — usually down the side of a
 * sofa, face-down, making a noise. What you want then is one obvious gesture, not a small button inside a
 * shade you have to pull down first. A plain full-screen button is also wrong: a phone being fished out of
 * a bag presses whatever is under it, and a tap-to-stop would silence the ring before you had found it.
 * A deliberate slide cannot be done by accident, which is why alarms and incoming calls have used one for
 * fifteen years.
 *
 * ## Why it can appear over the lock screen
 *
 * A lost phone is a locked phone. `setShowWhenLocked` and a full-screen intent are what let this appear
 * without the PIN — the same mechanism an alarm clock uses, and the reason `USE_FULL_SCREEN_INTENT` is
 * declared. Nothing here reveals anything: the screen shows only that Orbit is ringing.
 *
 * ## The UI is deliberately plain
 *
 * The project is not in its UI phase. This is laid out in code with no theme, no resources and no
 * animation beyond the slider following the finger, so that the eventual redesign replaces one file and
 * inherits no styling decisions made in a hurry.
 */
class RingActivity : Activity() {

    companion object {
        private const val TAG = "OrbitRing"

        /**
         * How far along the track the finger must get, as a fraction, before it counts.
         *
         * Not 1.0: a track that must be completed to the last pixel is a track people fail to complete and
         * conclude is broken. Not 0.5 either, because half a screen is a plausible accidental drag.
         */
        private const val COMMIT = 0.7f
    }

    private lateinit var knob: TextView
    private lateinit var track: FrameLayout
    private var down = 0f
    private var travel = 0f

    /**
     * Closes this screen when the ring stops by any route other than the slider.
     *
     * The ring can end from the laptop, from the notification's Stop button, or by timing out — and none
     * of those know anything about this activity. Without this the phone was left showing "Slide to stop"
     * over a ring that had already stopped, and sliding it did nothing visible.
     */
    private val ringStopped = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == OrbitFindMe.ACTION_RING_STOPPED) finish()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Over the lock screen, and turning the screen on. Both are needed and they are different things:
        // showWhenLocked gets past the keyguard, turnScreenOn wakes a dark panel. A ring nobody can see is
        // half a feature — the sound says the phone is near, the screen says which pile of things it is in.
        if (Build.VERSION.SDK_INT >= 27) {
            setShowWhenLocked(true)
            setTurnScreenOn(true)
            runCatching {
                getSystemService(KeyguardManager::class.java)?.requestDismissKeyguard(this, null)
            }
        } else {
            @Suppress("DEPRECATION")
            window.addFlags(
                WindowManager.LayoutParams.FLAG_SHOW_WHEN_LOCKED or
                    WindowManager.LayoutParams.FLAG_TURN_SCREEN_ON
            )
        }
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        val d = resources.displayMetrics.density
        fun dp(v: Int) = (v * d).toInt()

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setBackgroundColor(Color.BLACK)
            setPadding(dp(24), dp(64), dp(24), dp(64))
        }

        root.addView(TextView(this).apply {
            text = "Orbit is ringing this phone"
            setTextColor(Color.WHITE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 22f)
            gravity = Gravity.CENTER
        })

        root.addView(TextView(this).apply {
            text = "Your laptop asked this phone to make a noise so you could find it."
            setTextColor(Color.LTGRAY)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
            gravity = Gravity.CENTER
            setPadding(0, dp(12), 0, 0)
        })

        // A spacer that eats the middle, so the slider sits at the bottom where a thumb already is rather
        // than in the centre where it would have to be reached for.
        root.addView(View(this), LinearLayout.LayoutParams(1, 0, 1f))

        track = FrameLayout(this).apply {
            setBackgroundColor(Color.DKGRAY)
        }
        knob = TextView(this).apply {
            text = "Slide to stop  ▸"
            setTextColor(Color.BLACK)
            setBackgroundColor(Color.WHITE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            gravity = Gravity.CENTER
            setPadding(dp(20), dp(18), dp(20), dp(18))
        }
        track.addView(
            knob,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.START or Gravity.CENTER_VERTICAL,
            )
        )
        track.setOnTouchListener { _, ev -> onTrack(ev) }
        root.addView(
            track,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(64))
        )

        setContentView(root)
    }

    override fun onStart() {
        super.onStart()
        val filter = IntentFilter(OrbitFindMe.ACTION_RING_STOPPED)
        // Not exported: nothing outside this app has any business dismissing the prompt. The flag is
        // required from API 34 and harmless before it, so it is not version-gated.
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(ringStopped, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
            @Suppress("UnspecifiedRegisterReceiverFlag")
            registerReceiver(ringStopped, filter)
        }
        // Checked on the way in as well as watched afterwards. The system can restore this activity after
        // the process was killed, with nothing ringing behind it — and a restored prompt for a ring that
        // no longer exists is worse than no prompt, because its slider cannot stop anything.
        if (!OrbitFindMe.isRingingNow()) {
            finish()
        }
    }

    override fun onStop() {
        runCatching { unregisterReceiver(ringStopped) }
        super.onStop()
    }

    private fun onTrack(ev: MotionEvent): Boolean {
        val room = (track.width - knob.width).toFloat().coerceAtLeast(1f)
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                down = ev.x
                travel = knob.translationX
            }

            MotionEvent.ACTION_MOVE -> {
                // Clamped both ways: the knob follows the finger but cannot be pushed off either end, and
                // a finger that wanders back past the start should not drag the knob into negative space.
                knob.translationX = (travel + (ev.x - down)).coerceIn(0f, room)
            }

            MotionEvent.ACTION_UP -> {
                if (knob.translationX >= room * COMMIT) {
                    stopRinging()
                } else {
                    // Snapped back rather than left where it was let go. Leaving it mid-track would look
                    // like the gesture had half-worked, and the next attempt would start from a position
                    // that is already partway to committing by accident.
                    knob.translationX = 0f
                }
            }

            MotionEvent.ACTION_CANCEL -> knob.translationX = 0f
        }
        return true
    }

    private fun stopRinging() {
        // Through the service, not by calling OrbitFindMe here. The service owns the ring — it holds the
        // MediaPlayer, the raised alarm volume and the vibrator — and a second route into stopping it would
        // be a second place for the volume restore to be forgotten.
        startForegroundService(
            Intent(this, OrbitService::class.java).setAction(OrbitService.ACTION_STOP_RINGING)
        )
        finish()
    }

    /**
     * Back does not dismiss this.
     *
     * The screen exists to be dismissed by the one deliberate gesture. If Back silenced the phone then a
     * phone lying face-up in a bag with something pressing the navigation area would silence itself, which
     * is the exact failure this design is avoiding.
     */
    @Deprecated("onBackPressed is the API that exists on the minimum SDK this app targets")
    override fun onBackPressed() {
        // Deliberately nothing.
    }
}
