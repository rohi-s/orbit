package dev.orbit.companion

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * Tests for the parts of the unlock key that do not need a keystore.
 *
 * Key generation and signing cannot be tested on the JVM — they need Android's hardware keystore, and
 * faking it would test the fake. What *can* be tested here is the part that has to agree exactly with
 * a program written in another language on another machine, which is also the part where a mistake is
 * silent: the message that gets signed.
 */
class OrbitUnlockKeyTest {

    /**
     * **The cross-language pin.** `daemon/src/auth/unlock.rs` builds the signed message as
     * `b"orbit-unlock-v1\0"` followed by a 32-byte nonce. If these two ever disagree by a single byte,
     * every signature verifies as invalid and nothing says why — the laptop reports "the phone's
     * signature did not verify", which reads exactly like an attack.
     *
     * Written out here as explicit bytes rather than by reusing the constant, so that changing the
     * constant makes this test fail instead of following it.
     */
    @Test
    fun `the domain prefix matches the daemon byte for byte`() {
        val expected = "orbit-unlock-v1".toByteArray(Charsets.US_ASCII) + byteArrayOf(0)
        assertArrayEquals(expected, OrbitUnlockKey.domainBytes())
        assertEquals(16, OrbitUnlockKey.domainBytes().size)
        // The trailing byte is a NUL, not a space — the difference is invisible in an editor.
        assertEquals(0.toByte(), OrbitUnlockKey.domainBytes().last())
    }

    @Test
    fun `the signed message is the domain followed by the nonce`() {
        val nonceHex = "00".repeat(OrbitUnlockKey.NONCE_LEN)
        val msg = OrbitUnlockKey.messageFor(nonceHex)!!
        assertEquals(OrbitUnlockKey.domainBytes().size + OrbitUnlockKey.NONCE_LEN, msg.size)
        assertArrayEquals(OrbitUnlockKey.domainBytes(), msg.copyOfRange(0, 16))
    }

    /**
     * A nonce of the wrong length is refused rather than padded or truncated. The phone must sign a
     * fixed-shape message; letting the caller vary its length is letting the caller choose what gets
     * signed.
     */
    @Test
    fun `a nonce of the wrong length is refused`() {
        assertNull(OrbitUnlockKey.messageFor("00".repeat(31)))
        assertNull(OrbitUnlockKey.messageFor("00".repeat(33)))
        assertNull(OrbitUnlockKey.messageFor(""))
    }

    @Test
    fun `malformed hex is refused rather than silently mangled`() {
        assertNull(OrbitUnlockKey.messageFor("zz".repeat(32)))
        assertNull(OrbitUnlockKey.messageFor("0".repeat(63)))
        assertNull(OrbitUnlockKey.hexToBytes("abc"))
        assertNull(OrbitUnlockKey.hexToBytes("gg"))
    }

    @Test
    fun `hex decoding round trips`() {
        assertArrayEquals(
            byteArrayOf(0x00, 0x0f, 0x7f, (-1).toByte()),
            OrbitUnlockKey.hexToBytes("000f7fff"),
        )
    }
}
