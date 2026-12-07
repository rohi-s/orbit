package dev.orbit.companion

import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The wire contract between this app and `daemon/src/plugin/unlock.rs`.
 *
 * ## Why this file exists
 *
 * Four separate mismatches at this one language boundary in a single day, every one of them **silent**:
 *
 * 1. `ring` verifies ECDSA against the raw EC point, not the X.509 wrapper Android produces. Every
 *    rejection test passed while nothing worked.
 * 2. The domain separator ends in a NUL, which is invisible in an editor — and the fix for that then
 *    had a Kotlin precedence bug that made the whole thing a `String`.
 * 3. The enrolment reply did not echo the request `id`, and the daemon correlates by id and drops a
 *    reply without one. The phone generated the key perfectly; the laptop said "the phone did not
 *    answer within 20s".
 * 4. The key field was `public_key` where the daemon reads `publicKey`, giving "the phone sent no
 *    public key" from a phone that had sent one.
 *
 * The shape is always the same: the daemon matches on names and **ignores what it does not recognise**,
 * so a wrong name is not an error anywhere — it is a timeout, or a puzzling refusal, at the far end.
 * These tests do not test Android. They pin the names, so drift fails here instead of at a lock screen.
 *
 * Each expected string is written out literally rather than referencing a shared constant, on purpose:
 * a test that reads the same constant as the code under test agrees with a rename instead of catching
 * it.
 */
class OrbitUnlockWireTest {

    /** The reply builder, lifted out of [OrbitUnlockNotifier.deliver] so it can be tested off-device. */
    private fun reply(request: Long, ok: Boolean, why: String?, signature: String?): JsonObject =
        buildJsonObject {
            put("id", request)
            if (ok && signature != null) {
                put("op", "signed")
                put("signature", signature)
            } else {
                put("op", "denied")
                put("reason", why ?: OrbitUnlockPrompt.WHY_DENIED)
            }
            if (why == OrbitUnlockPrompt.WHY_NO_KEY) put("invalidated", true)
        }

    @Test
    fun `a successful reply is op signed with a signature and the request id`() {
        val body = reply(42L, ok = true, why = null, signature = "AAEC")
        assertEquals(JsonPrimitive("signed"), body["op"])
        assertEquals(JsonPrimitive("AAEC"), body["signature"])
        assertEquals(42L, (body["id"] as JsonPrimitive).content.toLong())
    }

    /**
     * **The id must be present on every reply.** The daemon looks it up and silently drops a reply it
     * cannot correlate — this is mismatch 3 above, which cost a debugging cycle for a phone that was
     * working correctly.
     */
    @Test
    fun `every reply carries the request id`() {
        for (body in listOf(
            reply(1L, ok = true, why = null, signature = "AA"),
            reply(2L, ok = false, why = OrbitUnlockPrompt.WHY_DENIED, signature = null),
            reply(3L, ok = false, why = OrbitUnlockPrompt.WHY_NO_KEY, signature = null),
            reply(4L, ok = false, why = OrbitUnlockPrompt.WHY_FAILED, signature = null),
        )) {
            assertTrue("a reply with no id: $body", body.containsKey("id"))
        }
    }

    @Test
    fun `a refusal is op denied with a reason and never a signature`() {
        val body = reply(7L, ok = false, why = OrbitUnlockPrompt.WHY_DENIED, signature = null)
        assertEquals(JsonPrimitive("denied"), body["op"])
        assertEquals(JsonPrimitive("denied"), body["reason"])
        assertNull("a refusal must not carry a signature", body["signature"])
    }

    /**
     * A success claim with no signature must be sent as a refusal, not as `signed`. The daemon treats
     * `signed` with no signature as a phone error, and it is right to — but the phone should not put it
     * in that position.
     */
    @Test
    fun `ok without a signature degrades to denied rather than claiming success`() {
        val body = reply(9L, ok = true, why = null, signature = null)
        assertEquals(JsonPrimitive("denied"), body["op"])
        assertNull(body["signature"])
    }

    /**
     * A destroyed key is reported with `invalidated`, which the daemon reads off either a reply or a
     * standalone packet. The phone only discovers it when it tries to sign, so it cannot be announced
     * in advance.
     */
    @Test
    fun `a missing key sets invalidated so the laptop stops asking`() {
        val body = reply(11L, ok = false, why = OrbitUnlockPrompt.WHY_NO_KEY, signature = null)
        assertEquals(JsonPrimitive(true), body["invalidated"])
        assertEquals(JsonPrimitive("no_key"), body["reason"])
    }

    @Test
    fun `an ordinary refusal does not claim the key was invalidated`() {
        for (why in listOf(OrbitUnlockPrompt.WHY_DENIED, OrbitUnlockPrompt.WHY_FAILED)) {
            assertNull(
                "$why must not set invalidated",
                reply(12L, ok = false, why = why, signature = null)["invalidated"],
            )
        }
    }

    /** The plugin id, and the reason strings the daemon and the UI both spell out. */
    @Test
    fun `the names both sides agree on are spelled exactly this way`() {
        assertEquals("unlock", OrbitUnlockNotifier.PLUGIN)
        assertEquals("denied", OrbitUnlockPrompt.WHY_DENIED)
        assertEquals("no_key", OrbitUnlockPrompt.WHY_NO_KEY)
        assertEquals("failed", OrbitUnlockPrompt.WHY_FAILED)
        assertEquals("unavailable", OrbitUnlockPrompt.WHY_UNAVAILABLE)
    }
}
