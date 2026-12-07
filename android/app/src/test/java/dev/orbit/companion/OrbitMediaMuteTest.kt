package dev.orbit.companion

import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The phone's end of the `mute` op — BACKLOG #62.
 *
 * A deliberate mirror of the tests in `daemon/src/protocol/mute.rs`, case for case, because the two
 * parsers are the two halves of one op and the failure mode of them drifting is the nastiest kind:
 * a body that is honoured on the laptop and refused on the phone works on one link and not the next,
 * and nothing in either log says the shapes disagree.
 */
class OrbitMediaMuteTest {

    private fun body(build: kotlinx.serialization.json.JsonObjectBuilder.() -> Unit) =
        buildJsonObject(build)

    @Test
    fun a_well_formed_request_is_read_in_both_directions() {
        assertEquals(
            true,
            OrbitMedia.parseMute(body { put("op", "mute"); put("scope", "master"); put("muted", true) })
                .getOrNull(),
        )
        assertEquals(
            false,
            OrbitMedia.parseMute(body { put("op", "mute"); put("scope", "master"); put("muted", false) })
                .getOrNull(),
        )
    }

    @Test
    fun an_absent_scope_means_the_master_output() {
        // An older client that omits the field is asking for the only thing this op has ever done.
        assertEquals(
            true,
            OrbitMedia.parseMute(body { put("op", "mute"); put("muted", true) }).getOrNull(),
        )
    }

    @Test
    fun the_three_master_spellings_are_all_accepted() {
        // The same three the daemon takes. `deskmedia`'s older `volume` op already accepted all three,
        // and an op that took a narrower set than its neighbour is a trap for the next client author.
        for (scope in listOf("master", "system", "output")) {
            assertEquals(
                "scope $scope",
                true,
                OrbitMedia.parseMute(body { put("op", "mute"); put("scope", scope); put("muted", true) })
                    .getOrNull(),
            )
        }
    }

    @Test
    fun a_missing_muted_flag_is_refused_rather_than_guessed() {
        val e = OrbitMedia.parseMute(body { put("op", "mute"); put("scope", "master") })
            .exceptionOrNull()!!.message!!
        assertTrue(e, e.contains("explicit"))
    }

    @Test
    fun a_quoted_boolean_is_refused_exactly_as_the_daemon_refuses_it() {
        // The one place this parser is stricter than the codebase's own `bool()` helper.
        // `JsonPrimitive.booleanOrNull` reads the *string* "true" as true, because it only inspects the
        // content; the Rust `as_bool()` does not. Accepting it here would have been a silent divergence.
        assertTrue(
            OrbitMedia.parseMute(body { put("op", "mute"); put("muted", "true") }).isFailure,
        )
        assertTrue(
            OrbitMedia.parseMute(body { put("op", "mute"); put("muted", 1) }).isFailure,
        )
    }

    @Test
    fun a_player_scope_is_refused_with_the_reason_rather_than_faked() {
        val e = OrbitMedia.parseMute(
            body { put("op", "mute"); put("scope", "player"); put("muted", true) },
        ).exceptionOrNull()!!.message!!
        // The reason has to say *why*, because the answer — that neither MPRIS nor an Android
        // `PlaybackInfo` has a mute bit — is not guessable from the outside.
        assertTrue(e, e.contains("no real mute"))
        assertTrue(e, e.contains("level"))
    }

    @Test
    fun another_op_is_not_mistaken_for_a_mute() {
        val e = OrbitMedia.parseMute(body { put("op", "command"); put("action", "pause") })
            .exceptionOrNull()!!.message!!
        assertTrue(e, e.contains("not a mute op"))
        assertTrue(OrbitMedia.parseMute(body { }).isFailure)
    }
}
