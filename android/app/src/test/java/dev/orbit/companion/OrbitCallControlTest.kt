package dev.orbit.companion

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * The gate on the phone's own call actions.
 *
 * Worth testing without a phone because the *pairing* of this with the laptop's fallback logic is
 * what decides whether a real ringing call gets answered. `why` is not a log string: the laptop
 * reads it, and `state` is the one value that stops it trying the ADB key event as well. Mislabel a
 * missing permission as `state` and the feature silently stops working the moment a grant is
 * revoked; mislabel a wrong state as anything else and a media key gets sent at a phone that is not
 * ringing — which is the one that can redial.
 *
 * The mirror of these cases lives in `daemon/src/plugin/call.rs`'s `next_after_phone` tests.
 */
class OrbitCallControlTest {

    private val idle = OrbitCallAudio.Phase.IDLE
    private val ringing = OrbitCallAudio.Phase.RINGING
    private val inCall = OrbitCallAudio.Phase.IN_CALL

    @Test
    fun a_ringing_phone_may_be_answered_declined_or_silenced() {
        // Null means "no refusal" — the op is allowed to go ahead.
        assertNull(OrbitCallControl.refusalFor("answer", ringing))
        assertNull(OrbitCallControl.refusalFor("reject", ringing))
        assertNull(OrbitCallControl.refusalFor("silence", ringing))
    }

    @Test
    fun an_idle_phone_refuses_everything_as_a_state_problem() {
        // `state` and not `permission`: the laptop must settle on this answer rather than sending
        // KEYCODE_HEADSETHOOK, which with nothing ringing is a media button that can redial.
        for (op in listOf("answer", "reject", "hangup", "silence")) {
            val out = OrbitCallControl.refusalFor(op, idle)
            assertNotNull("'$op' must be refused on an idle phone", out)
            assertEquals("'$op' on an idle phone", OrbitCallControl.Why.STATE, out!!.why)
            assertEquals(false, out.ok)
        }
    }

    @Test
    fun a_connected_call_can_be_ended_but_not_answered_again() {
        assertNull(OrbitCallControl.refusalFor("hangup", inCall))
        assertEquals(OrbitCallControl.Why.STATE, OrbitCallControl.refusalFor("answer", inCall)?.why)
        assertEquals(OrbitCallControl.Why.STATE, OrbitCallControl.refusalFor("reject", inCall)?.why)
    }

    @Test
    fun there_is_nothing_to_silence_on_a_connected_call() {
        // The ringer stopped when the call was answered. Muting it here would change nothing now and
        // would leave a hold to undo, which is the shape of the bug that leaves a phone silent.
        assertEquals(OrbitCallControl.Why.STATE, OrbitCallControl.refusalFor("silence", inCall)?.why)
    }

    @Test
    fun a_ringing_call_may_also_be_ended_outright() {
        // Deliberate: `endCall()` acts on the foreground call, and a ringing one is a call somebody
        // may legitimately want gone. The laptop keeps "reject" and "hang up" apart because they
        // mean different things to the person pressing the button, not because the phone needs them
        // to be different calls.
        assertNull(OrbitCallControl.refusalFor("hangup", ringing))
    }

    @Test
    fun an_op_this_phone_does_not_know_is_unsupported_and_not_a_state_problem() {
        // So a laptop newer than the app on the phone still falls back to the cable rather than
        // being told, wrongly, that there is no call.
        val out = OrbitCallControl.refusalFor("transfer", ringing)
        assertEquals(OrbitCallControl.Why.UNSUPPORTED, out?.why)
    }

    @Test
    fun the_wire_names_of_the_phases_are_the_ones_the_laptop_parses() {
        // `plugin::call::phase_from_report` matches these three strings exactly. A rename here that
        // is not made there means the laptop reads every call as idle and never ducks.
        assertEquals("idle", idle.wire)
        assertEquals("ringing", ringing.wire)
        assertEquals("in-call", inCall.wire)
    }
}
