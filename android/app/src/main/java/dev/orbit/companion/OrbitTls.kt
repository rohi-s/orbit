package dev.orbit.companion

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Log
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.MessageDigest
import java.security.cert.X509Certificate
import java.net.Socket
import java.security.Principal
import java.security.PrivateKey
import javax.net.ssl.SSLContext
import javax.net.ssl.X509ExtendedKeyManager
import javax.net.ssl.X509TrustManager
import javax.security.auth.x500.X500Principal

/**
 * TLS identity and trust, mirroring `daemon/src/protocol/tls.rs`.
 *
 * The key is generated in the **Android Keystore**, which self-signs a certificate for
 * us. That avoids hand-rolling ASN.1 to build an X.509 cert (the usual reason people
 * drag in BouncyCastle), and keeps the private key hardware-backed where the device
 * supports it — on this Unisoc T606 that is not guaranteed, but asking costs nothing.
 *
 * Trust model is the same as the daemon: **trust on first pair, then pin.** There is no
 * CA, so [TofuTrustManager] records what it saw for the user to confirm, and
 * [PinnedTrustManager] enforces a previously confirmed fingerprint.
 */
object OrbitTls {

    private const val TAG = "OrbitTls"
    private const val ALIAS = "orbit-device-identity-v2"
    private const val KEYSTORE = "AndroidKeyStore"

    fun fingerprint(cert: X509Certificate): String =
        MessageDigest.getInstance("SHA-256")
            .digest(cert.encoded)
            .joinToString(":") { "%02x".format(it) }

    private fun keyStore(): KeyStore =
        KeyStore.getInstance(KEYSTORE).apply { load(null) }

    /** Generate the device identity once; reuse it forever after. */
    fun ensureIdentity(deviceId: String): X509Certificate {
        val ks = keyStore()
        (ks.getCertificate(ALIAS) as? X509Certificate)?.let { return it }

        Log.i(TAG, "generating Orbit device identity")
        val spec = KeyGenParameterSpec.Builder(
            ALIAS,
            KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY
        )
            // DIGEST_NONE is the one that matters and is easy to miss.
            //
            // Conscrypt pre-hashes the TLS CertificateVerify payload itself and then
            // asks the keystore to sign the raw digest via "NONEwithECDSA". A key that
            // only permits SHA256/SHA384 refuses that with
            // `InvalidKeyException: Keystore operation failed` — after happily handing
            // over the certificate, so the failure looks like a network fault rather
            // than a key-policy one.
            .setDigests(
                KeyProperties.DIGEST_NONE,
                KeyProperties.DIGEST_SHA256,
                KeyProperties.DIGEST_SHA384,
            )
            .setCertificateSubject(X500Principal("CN=$deviceId, O=Orbit"))
            // Long validity on purpose: this is a pinned self-signed identity, and an
            // expiry would silently break pairings with no reason a user could guess.
            .setCertificateNotBefore(java.util.Date(1577836800000L)) // 2020-01-01
            .setCertificateNotAfter(java.util.Date(2524608000000L))  // 2050-01-01
            .setUserAuthenticationRequired(false)
            .build()

        KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, KEYSTORE).apply {
            initialize(spec)
            generateKeyPair()
        }
        return keyStore().getCertificate(ALIAS) as X509Certificate
    }

    fun ourFingerprint(deviceId: String): String = fingerprint(ensureIdentity(deviceId))

    /**
     * Accepts any peer certificate and records its fingerprint.
     *
     * Only for the pairing window, when the user is about to compare fingerprints out
     * of band. Using this for an established peer would defeat the whole model.
     */
    class TofuTrustManager : X509TrustManager {
        @Volatile var seenFingerprint: String? = null
            private set

        private fun record(chain: Array<out X509Certificate>?) {
            chain?.firstOrNull()?.let { seenFingerprint = fingerprint(it) }
        }

        override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?) =
            record(chain)

        override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) =
            record(chain)

        override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
    }

    /** Requires the peer to present exactly the certificate confirmed at pairing. */
    class PinnedTrustManager(private val expected: String) : X509TrustManager {
        private fun verify(chain: Array<out X509Certificate>?) {
            val actual = chain?.firstOrNull()?.let { fingerprint(it) }
            if (actual != expected) {
                throw java.security.cert.CertificateException(
                    "certificate fingerprint mismatch: expected $expected, got $actual"
                )
            }
        }

        override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?) =
            verify(chain)

        override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) =
            verify(chain)

        override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
    }

    /**
     * Key manager that presents our AndroidKeyStore identity for client auth.
     *
     * A plain `KeyManagerFactory.getInstance("PKIX").init(keyStore, null)` does NOT
     * work here: AndroidKeyStore private keys are non-extractable, so the default key
     * manager finds no usable key and silently offers no certificate. The server then
     * closes the connection and the only symptom is `tls handshake eof` on its side and
     * "I/O error during system call" on ours — neither of which names the cause.
     *
     * Handing Conscrypt the keystore's `PrivateKey` handle directly works, because it
     * can sign via the keystore without ever seeing the key material.
     */
    private class KeystoreKeyManager(
        private val alias: String,
        private val chain: Array<X509Certificate>,
        private val key: PrivateKey,
    ) : X509ExtendedKeyManager() {

        override fun chooseClientAlias(
            keyType: Array<out String>?,
            issuers: Array<Principal>?,
            socket: Socket?,
        ): String? {
            // Our key is EC. Offer it whenever the server will accept EC, and also when
            // it expresses no preference at all.
            val wanted = keyType?.map { it.uppercase() } ?: emptyList()
            return if (wanted.isEmpty() || wanted.any { it.contains("EC") }) alias else null
        }

        override fun chooseServerAlias(
            keyType: String?, issuers: Array<Principal>?, socket: Socket?,
        ): String? = alias

        override fun getClientAliases(k: String?, i: Array<Principal>?) = arrayOf(alias)
        override fun getServerAliases(k: String?, i: Array<Principal>?) = arrayOf(alias)
        override fun getCertificateChain(a: String?): Array<X509Certificate> = chain
        override fun getPrivateKey(a: String?): PrivateKey = key
    }

    /**
     * SSLContext presenting our client certificate.
     *
     * Mutual TLS is mandatory: the client certificate *is* the device identity, so a
     * connection without one cannot be attributed to a paired device.
     */
    fun sslContext(deviceId: String, trust: X509TrustManager): SSLContext {
        val cert = ensureIdentity(deviceId)
        val ks = keyStore()
        val key = ks.getKey(ALIAS, null) as? PrivateKey
            ?: throw IllegalStateException("no private key for $ALIAS in AndroidKeyStore")
        val chain = (ks.getCertificateChain(ALIAS)
            ?.filterIsInstance<X509Certificate>()
            ?.toTypedArray()
            ?.takeIf { it.isNotEmpty() })
            ?: arrayOf(cert)
        Log.i(TAG, "presenting client cert ${fingerprint(chain[0])} (chain ${chain.size})")

        val km = KeystoreKeyManager(ALIAS, chain, key)
        // TLS 1.3 only would be fine, but "TLS" lets Conscrypt negotiate down if the
        // peer ever needs it, and rustls offers 1.3 anyway.
        return SSLContext.getInstance("TLS").apply {
            init(arrayOf(km), arrayOf(trust), java.security.SecureRandom())
        }
    }
}
