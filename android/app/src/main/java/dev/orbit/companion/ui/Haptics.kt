package dev.orbit.companion.ui

import android.os.Build
import android.view.HapticFeedbackConstants
import android.view.View

/**
 * What a tap on a room control feels like.
 *
 * Asked for on 2026-09-25 alongside the shared-element media card: a switch that is only seen to change
 * reads as a picture of a switch. The trackpad already does this (`TrackpadPad` ticks on a click and
 * thumps on a drag-lock); the room controls did nothing at all.
 *
 * ## Why `View.performHapticFeedback` and not Compose's `LocalHapticFeedback`
 *
 * Compose 1.7's `HapticFeedbackType` has two members, `LongPress` and `TextHandleMove`, and neither is a
 * toggle. The platform has the real vocabulary — `TOGGLE_ON` / `TOGGLE_OFF` / `SEGMENT_TICK` on API 34,
 * `CONFIRM` / `REJECT` on 30 — and those are what Samsung's own switches play, so a light card feels like
 * the quick-settings tile next to it rather than like a long-press. Older releases fall back to the
 * nearest constant that exists there.
 *
 * All of these honour the system's "touch feedback" switch; nothing here forces a vibration on a user
 * who has turned it off.
 *
 * ## When it fires
 *
 * On the tap, not when the ESP confirms. The confirmation arrives 150–400 ms later, and a buzz that late
 * reads as a second event rather than as the feel of the first. The card's glow is what reports the
 * device's actual state; the haptic reports only that the tap was taken.
 */
internal object Haptic {
    /** A switch changing: light, fan power. Distinct on and off where the platform has them. */
    fun toggle(view: View, turningOn: Boolean) {
        view.performHapticFeedback(
            when {
                Build.VERSION.SDK_INT >= 34 ->
                    if (turningOn) HapticFeedbackConstants.TOGGLE_ON else HapticFeedbackConstants.TOGGLE_OFF
                else -> HapticFeedbackConstants.VIRTUAL_KEY
            }
        )
    }

    /** One detent: a fan speed, a dimmer step, a remote button. Lighter than a toggle. */
    fun step(view: View) {
        view.performHapticFeedback(
            if (Build.VERSION.SDK_INT >= 34) HapticFeedbackConstants.SEGMENT_TICK
            else HapticFeedbackConstants.CLOCK_TICK
        )
    }

    /** Something with consequences was confirmed — sleeping the laptop. The firmest of the three. */
    fun confirm(view: View) {
        view.performHapticFeedback(
            if (Build.VERSION.SDK_INT >= 30) HapticFeedbackConstants.CONFIRM
            else HapticFeedbackConstants.LONG_PRESS
        )
    }
}
