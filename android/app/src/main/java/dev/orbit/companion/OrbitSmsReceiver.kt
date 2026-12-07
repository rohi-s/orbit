package dev.orbit.companion

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.provider.Telephony
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Pushes an arriving SMS to the laptop as it lands.
 *
 * ## Why a receiver and not a ContentObserver
 *
 * An observer on the SMS table fires for every write — including the default messaging app marking
 * things read, deleting, and re-writing rows — so it would need to work out what actually changed.
 * `SMS_RECEIVED` says exactly one thing and says it once.
 *
 * ## The parts problem
 *
 * A long SMS arrives as several PDUs in one broadcast, and each carries a fragment of the text. Reading
 * only `messagesFromIntent[0]` truncates every long message at about 160 characters — a bug that looks
 * like the *sender* was cut off. So the bodies are concatenated in order.
 *
 * ## Why the thread id is looked up rather than assumed
 *
 * The broadcast has no thread id; only the address. The laptop keys conversations by thread, so an
 * invented id would file the message into a conversation that does not exist. `Telephony.Threads`
 * resolves the address to the real thread — the same one the messaging app uses — and when that fails
 * the message is still sent with a thread of 0 rather than dropped, because a message the user can read
 * in the wrong place beats one they never see.
 */
class OrbitSmsReceiver : BroadcastReceiver() {

    companion object {
        private const val TAG = "OrbitSmsRx"
        private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

        /**
         * How long to wait for the link before storing the message instead.
         *
         * The service is usually being started by this very broadcast, so a moment's patience is the
         * difference between forwarding immediately and deferring unnecessarily.
         */
        private const val LINK_WAIT_MS = 6_000L
    }

    override fun onReceive(context: Context?, intent: Intent?) {
        val ctx = context ?: return
        if (intent?.action != Telephony.Sms.Intents.SMS_RECEIVED_ACTION) return

        // The service may not be running — this device kills it routinely, and `SMS_RECEIVED` is often
        // what wakes the process in the first place. Without this the message was handed to a bus with no
        // subscriber, dropped, and the process then became eligible for death again immediately. There is
        // no resync path for *received* messages, so it was gone for good.
        OrbitService.ensureRunning(ctx, "an SMS arrived")

        // Keeps the process alive past the end of onReceive. A broadcast receiver's process can be killed
        // the moment this method returns, which is a race the coroutine below loses on a busy phone.
        val pending = goAsync()

        val messages = runCatching { Telephony.Sms.Intents.getMessagesFromIntent(intent) }
            .getOrNull()
            ?.filterNotNull()
            ?: return
        if (messages.isEmpty()) return

        // One logical message, possibly delivered as several parts.
        val address = messages.first().originatingAddress ?: ""
        val body = messages.joinToString("") { it.displayMessageBody ?: it.messageBody ?: "" }
        val at = messages.first().timestampMillis.takeIf { it > 0 } ?: System.currentTimeMillis()
        if (body.isEmpty()) return

        // Counted and measured, never printed. See the note in OrbitSms.
        Log.i(TAG, "SMS received: ${body.length} chars in ${messages.size} part(s)")

        scope.launch {
            try {
                val threadId = runCatching { threadFor(ctx, address) }.getOrDefault(0L)
                // Waits briefly for the link, because the service was very likely started by this
                // broadcast and needs a moment to connect. Sending into a dead bus loses the message with
                // no record of it anywhere.
                val deadline = System.currentTimeMillis() + LINK_WAIT_MS
                while (!OrbitBus.linkUp.value && System.currentTimeMillis() < deadline) {
                    delay(250)
                }
                if (!OrbitBus.linkUp.value) {
                    // Stored so the laptop learns about it on the next connect. The alternative is losing
                    // it silently, which is what used to happen.
                    OrbitSms.rememberUnsent(ctx, threadId, at, address, body)
                    Log.i(TAG, "no link; the message is stored until the laptop is back")
                } else {
                    runCatching { OrbitSms.pushReceived(threadId, at, address, body, at) }
                        .onFailure { Log.w(TAG, "could not forward the message: ${it.message}") }
                }
            } finally {
                pending.finish()
            }
        }
    }

    /** The provider's thread id for an address, or 0 if it cannot be resolved. */
    private fun threadFor(ctx: Context, address: String): Long {
        if (address.isBlank()) return 0L
        return runCatching {
            Telephony.Threads.getOrCreateThreadId(ctx, address)
        }.getOrDefault(0L)
    }
}
