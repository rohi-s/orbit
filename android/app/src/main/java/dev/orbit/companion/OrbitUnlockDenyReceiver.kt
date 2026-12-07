package dev.orbit.companion

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * "Deny" on the unlock card.
 *
 * A receiver rather than an activity, so refusing costs nothing: no window opens, no fingerprint
 * prompt appears, and the laptop is told at once instead of waiting out its timeout. Saying no should
 * be the cheapest thing on the card — it is the first button for the same reason.
 */
class OrbitUnlockDenyReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val request = intent.getLongExtra(OrbitUnlockPrompt.EXTRA_REQUEST, 0)
        OrbitUnlockNotifier.deliver(
            context,
            request,
            ok = false,
            why = OrbitUnlockPrompt.WHY_DENIED,
            signature = null,
        )
    }
}
