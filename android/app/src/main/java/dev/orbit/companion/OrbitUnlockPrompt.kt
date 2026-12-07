package dev.orbit.companion

import android.app.Activity
import android.os.Bundle
import android.util.Base64
import android.util.Log
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity

/**
 * The "unlock the laptop?" sheet, and the fingerprint behind it.
 *
 * ## Why a sheet over the screen and not a full-screen takeover
 *
 * Asked for that way, with a screenshot of Samsung's own "A new device has been found — Close /
 * Connect" card as the reference. It is the right instinct for a second reason: a full-screen takeover
 * is what a *demand* looks like, and this is a *request* that should be easy to dismiss. The card names
 * the laptop, offers Deny first, and gets out of the way.
 *
 * ## What Android will and will not allow, measured on this device
 *
 * A third-party app cannot simply raise a window over whatever you are looking at. Checked on the real
 * phone (SM-A176B, Android 16):
 *
 * * `SYSTEM_ALERT_WINDOW` — **rejected**. So Orbit cannot draw over other apps.
 * * `USE_FULL_SCREEN_INTENT` — declared, never exercised, and Android 14 restricted it to apps whose
 *   core purpose is calling or alarms. Orbit is neither, so it cannot be relied on.
 *
 * So the honest flow is: a **high-priority notification** appears at once (which the system presents as
 * a floating card — the same physical shape as the screenshot), and its *Unlock* action opens this
 * activity, which is themed as a bottom sheet and raises the fingerprint prompt immediately. One tap
 * then one finger.
 *
 * That is a tap more than a system dialog would need, and it is not a compromise worth hiding: an app
 * that could interrupt you with a modal window whenever a *network peer* asked it to would be a worse
 * thing to have installed. If the user grants "Display over other apps" this can be raised directly —
 * `OrbitUnlockNotifier` says so, rather than deciding for them.
 *
 * ## The security part
 *
 * Approval is not a message saying "yes". The fingerprint unlocks a hardware-backed key that signs the
 * laptop's challenge, and the laptop verifies that signature against a public key it holds. See
 * [OrbitUnlockKey] and `docs/UNLOCK_DESIGN.md`. This class is the consent gesture and the plumbing
 * around it; it holds no secret and it cannot manufacture an approval.
 */
class OrbitUnlockPrompt : FragmentActivity() {

    companion object {
        private const val TAG = "OrbitUnlock"

        /** The nonce to sign, hex, put in the intent by [OrbitUnlockNotifier]. */
        const val EXTRA_NONCE = "dev.orbit.companion.UNLOCK_NONCE"

        /** Which laptop is asking, for the card's title. Display only — never trusted. */
        const val EXTRA_HOST = "dev.orbit.companion.UNLOCK_HOST"

        /** Correlates the answer with the request the laptop is waiting on. */
        const val EXTRA_REQUEST = "dev.orbit.companion.UNLOCK_REQUEST"

        /**
         * Why an attempt ended, as sent back to the laptop.
         *
         * Distinguished because they need different responses and only one of them is interesting:
         * `denied` means the user said no and the laptop should stop asking; `no_key` means enrolment
         * is needed; `failed` is a fingerprint that did not match, which the user can simply retry.
         */
        const val WHY_DENIED = "denied"
        const val WHY_NO_KEY = "no_key"
        const val WHY_FAILED = "failed"
        const val WHY_UNAVAILABLE = "unavailable"
    }

    private var request: Long = 0
    private var nonce: String? = null
    private var answered = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setFinishOnTouchOutside(true)

        request = intent.getLongExtra(EXTRA_REQUEST, 0)
        nonce = intent.getStringExtra(EXTRA_NONCE)
        val host = intent.getStringExtra(EXTRA_HOST)?.takeIf { it.isNotBlank() } ?: "your laptop"

        val message = OrbitUnlockKey.messageFor(nonce ?: "")
        if (message == null) {
            // A malformed or wrong-length nonce is refused before anything is shown. The phone signs a
            // fixed-shape message or nothing; see OrbitUnlockKey.messageFor.
            Log.w(TAG, "refusing an unlock request with a malformed nonce")
            answer(false, WHY_UNAVAILABLE)
            return
        }

        val sig = OrbitUnlockKey.signatureForPrompt()
        if (sig == null) {
            // Either never enrolled, or the key was destroyed because the fingerprints changed. Both
            // mean "enrol again" rather than "something is broken" — see OrbitUnlockKey.
            Log.i(TAG, "no usable unlock key; enrolment is needed")
            answer(false, WHY_NO_KEY)
            return
        }

        val can = BiometricManager.from(this)
            .canAuthenticate(BiometricManager.Authenticators.BIOMETRIC_STRONG)
        if (can != BiometricManager.BIOMETRIC_SUCCESS) {
            Log.i(TAG, "strong biometrics unavailable ($can)")
            answer(false, WHY_UNAVAILABLE)
            return
        }

        val prompt = BiometricPrompt(
            this,
            ContextCompat.getMainExecutor(this),
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    // The signature is made *inside* the authenticated transaction. This is the whole
                    // point of the CryptoObject flow rather than trusting `onAuthenticationSucceeded`
                    // on its own: what travels back is proof, not a claim.
                    val signed = try {
                        result.cryptoObject?.signature?.run {
                            update(message)
                            sign()
                        }
                    } catch (e: Exception) {
                        Log.w(TAG, "signing failed after authentication: ${e.message}")
                        null
                    }
                    if (signed == null) answer(false, WHY_FAILED)
                    else answer(true, null, Base64.encodeToString(signed, Base64.NO_WRAP))
                }

                override fun onAuthenticationError(code: Int, msg: CharSequence) {
                    // A cancel or a back press is a denial, not a fault: the user was asked and said no.
                    val why = when (code) {
                        BiometricPrompt.ERROR_NEGATIVE_BUTTON,
                        BiometricPrompt.ERROR_USER_CANCELED,
                        BiometricPrompt.ERROR_CANCELED,
                        -> WHY_DENIED
                        else -> WHY_FAILED
                    }
                    Log.i(TAG, "unlock prompt ended: $msg")
                    answer(false, why)
                }

                override fun onAuthenticationFailed() {
                    // A finger that did not match. Deliberately does *not* answer: the prompt stays up
                    // and lets them try again, exactly as a lock screen would. Answering here would
                    // turn one smudged press into a refused unlock.
                    Log.d(TAG, "a fingerprint did not match; the prompt is still up")
                }
            },
        )

        prompt.authenticate(
            BiometricPrompt.PromptInfo.Builder()
                .setTitle("Unlock $host?")
                // Names what is being unlocked, and says the request came from the network. That is
                // part of the security design rather than decoration: LAN proximity means a phone left
                // at home could be prompted about a stolen laptop, and the only thing standing between
                // that and an unlock is the user reading this line. See docs/UNLOCK_DESIGN.md.
                .setSubtitle("A request to unlock arrived over your network")
                .setDescription("Touch the sensor to unlock, or cancel to refuse.")
                .setNegativeButtonText("Deny")
                .setConfirmationRequired(true)
                .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
                .build(),
            BiometricPrompt.CryptoObject(sig),
        )
    }

    /**
     * Send the outcome and close.
     *
     * Guarded against answering twice: `onAuthenticationError` can arrive after a success when the
     * activity is finishing, and a second answer for the same request id would either be dropped by
     * the laptop or — worse, if the ids were ever reused — attach to the wrong request.
     */
    private fun answer(ok: Boolean, why: String?, signature: String? = null) {
        if (answered) return
        answered = true
        OrbitUnlockNotifier.deliver(this, request, ok, why, signature)
        finish()
    }

    override fun onPause() {
        super.onPause()
        // Leaving the sheet without deciding is a denial. Without this the laptop would wait out its
        // whole timeout on a request the user has visibly walked away from, and the challenge would sit
        // live for the rest of its 45 seconds.
        if (!isChangingConfigurations) answer(false, WHY_DENIED)
    }
}
