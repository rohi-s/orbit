package dev.orbit.companion

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import android.util.Log
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.Signature

/**
 * The key that lets a fingerprint on this phone unlock the laptop.
 *
 * ## Why the key does the work, and not a message
 *
 * The laptop could have asked "did the user approve?" and trusted the answer. It does not, because that
 * answer travels through Orbit's own daemon on the laptop — and the attacker worth defending against is
 * malware already running as the user while the screen is locked. Such malware could forge a "yes". It
 * cannot forge a signature from a key it has never been able to read.
 *
 * So everything here exists to make one statement provable: *the enrolled phone signed this exact
 * challenge, after a fingerprint.*
 *
 * ## Every flag below is load-bearing
 *
 * * **setUserAuthenticationRequired(true)** with a timeout of **0** — the key requires a fresh
 *   authentication for *every single use*. A non-zero timeout would let one fingerprint authorise a
 *   window of signatures, which for unlocking a laptop is exactly the wrong trade.
 * * **setInvalidatedByBiometricEnrollment(true)** — the key is destroyed if a fingerprint is added or
 *   removed. Without it, anyone who could add their own finger to an unlocked phone would inherit the
 *   ability to unlock the laptop, silently and for ever. This is the flag people leave out.
 * * **SHA-256 and P-256**, matching the laptop's verifier exactly. The verifier pins the curve rather
 *   than accepting whatever it is handed, so a mismatch fails closed.
 * * **StrongBox when the device has it**, falling back to the TEE. Both keep the private key out of
 *   reach of anything running on Android, which is the property that matters; StrongBox additionally
 *   puts it in separate silicon. Requested, not required — a device without it should still get a
 *   working feature rather than an error.
 *
 * The private key is never exported and no code here could: KeyStore will not hand it over, which is
 * the point of generating it inside the keystore rather than in the app.
 */
object OrbitUnlockKey {
    private const val TAG = "OrbitUnlock"
    private const val ALIAS = "orbit-unlock-v1"
    private const val STORE = "AndroidKeyStore"

    /**
     * Exactly the prefix the laptop expects, trailing NUL included.
     *
     * Must match `DOMAIN` in `daemon/src/auth/unlock.rs` byte for byte. Written as an escape rather
     * than a literal, because a NUL in source is invisible and this is not a place for anything
     * invisible. There is a test asserting the two agree.
     */
    private val DOMAIN = ("orbit-unlock-v1" + "\u0000").toByteArray(Charsets.US_ASCII)

    /** The verifier's nonce length. Anything else is refused rather than signed. */
    const val NONCE_LEN = 32

    private fun store(): KeyStore = KeyStore.getInstance(STORE).apply { load(null) }

    fun exists(): Boolean = runCatching { store().containsAlias(ALIAS) }.getOrDefault(false)

    /**
     * Create the key if absent and return its public key as X.509 SubjectPublicKeyInfo, base64.
     *
     * Idempotent. Enrolling twice must not silently replace the key, or the laptop's stored public key
     * would stop matching and the only symptom would be "unlock stopped working".
     */
    fun enroll(): String? {
        try {
            if (!exists()) {
                try {
                    generate(spec(strongBox = true))
                } catch (e: Exception) {
                    Log.i(TAG, "StrongBox unavailable (${e.javaClass.simpleName}); using the TEE")
                    generate(spec(strongBox = false))
                }
                Log.i(TAG, "generated the unlock key")
            }
            val pub = store().getCertificate(ALIAS)?.publicKey ?: return null
            return Base64.encodeToString(pub.encoded, Base64.NO_WRAP)
        } catch (e: Exception) {
            Log.w(TAG, "could not enroll an unlock key: ${e.message}")
            return null
        }
    }

    private fun spec(strongBox: Boolean): KeyGenParameterSpec =
        KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_SIGN)
            .setAlgorithmParameterSpec(java.security.spec.ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_SHA256)
            .setUserAuthenticationRequired(true)
            .setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG)
            .setInvalidatedByBiometricEnrollment(true)
            .also { if (strongBox) it.setIsStrongBoxBacked(true) }
            .build()

    private fun generate(spec: KeyGenParameterSpec) {
        KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, STORE).apply {
            initialize(spec)
            generateKeyPair()
        }
    }

    /** Remove the key, so this phone can no longer unlock the laptop. */
    fun revoke(): Boolean = runCatching { store().deleteEntry(ALIAS); true }.getOrDefault(false)

    /**
     * A Signature primed with the private key, for handing to BiometricPrompt.
     *
     * **Returns null when the key has been invalidated**, which happens when a fingerprint is added or
     * removed — `setInvalidatedByBiometricEnrollment` working as intended. The caller must treat that
     * as "enrol again" rather than as a fault: from the user's side nothing is broken, they changed
     * their fingerprints, and the laptop should ask them to re-pair.
     */
    fun signatureForPrompt(): Signature? {
        return try {
            val key = store().getKey(ALIAS, null) as? java.security.PrivateKey ?: return null
            Signature.getInstance("SHA256withECDSA").apply { initSign(key) }
        } catch (e: android.security.keystore.KeyPermanentlyInvalidatedException) {
            Log.i(TAG, "the unlock key was invalidated by a fingerprint change; re-enrolment needed")
            revoke()
            null
        } catch (e: Exception) {
            Log.w(TAG, "could not prepare a signature: ${e.message}")
            null
        }
    }

    /**
     * The bytes to sign for a given nonce.
     *
     * Built here rather than taken from the laptop, and that is not a detail. If the phone signed
     * whatever bytes it was handed, then the laptop — or anything that had compromised it — could
     * obtain a signature over a message of its own choosing. The phone signs a domain prefix it holds
     * itself, followed by the nonce, and nothing else.
     */
    fun messageFor(nonceHex: String): ByteArray? {
        val nonce = hexToBytes(nonceHex) ?: return null
        if (nonce.size != NONCE_LEN) return null
        return DOMAIN + nonce
    }

    /** The domain prefix, exposed so a test can assert it matches the daemon's. */
    fun domainBytes(): ByteArray = DOMAIN.copyOf()

    fun hexToBytes(hex: String): ByteArray? {
        if (hex.isEmpty() || hex.length % 2 != 0) return null
        val out = ByteArray(hex.length / 2)
        for (i in out.indices) {
            val b = hex.substring(i * 2, i * 2 + 2).toIntOrNull(16) ?: return null
            out[i] = b.toByte()
        }
        return out
    }
}
