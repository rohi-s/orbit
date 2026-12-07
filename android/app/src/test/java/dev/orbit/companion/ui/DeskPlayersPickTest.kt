package dev.orbit.companion.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * Which source the Media card points at.
 *
 * Every case here is a sequence that actually happened on the phone. The headline is
 * [pausing_the_thing_you_were_listening_to_does_not_hand_the_card_away]: *"if multiple player were
 * played, but they are paused, and then if i play another and then pauses it, the player auto switches
 * to some other player"*.
 *
 * Worth testing rather than eyeballing for the reason the slider was: the wrong behaviour looks
 * perfectly reasonable in the code — `firstOrNull { it.status == "Paused" }` reads like "the paused one"
 * — and is obvious only with three sources and a finger.
 */
class DeskPlayersPickTest {

    private fun p(id: String, status: String) = DeskPlayers.Player(
        id = id,
        identity = id,
        status = status,
        title = null,
        artist = null,
        positionMs = 0,
        anchorMs = 0,
        durationMs = 0,
        canPause = true,
        canNext = false,
        canPrev = false,
        canSeek = false,
    )

    /** The laptop sorts playing-first and is stable, so a paused list keeps its enumeration order. */
    private val firefox = p("firefox", "Paused")
    private val vlc = p("vlc", "Paused")
    private val spotify = p("spotify", "Paused")

    @Test
    fun anything_playing_wins() {
        val list = listOf(firefox, p("vlc", "Playing"), spotify)
        assertEquals("vlc", DeskPlayers.pick(list, null, null)?.id)
    }

    @Test
    fun a_tap_outranks_even_something_that_is_playing() {
        // The pin is the user's explicit choice. A source starting up must not steal the card from it.
        val list = listOf(firefox, p("vlc", "Playing"), spotify)
        assertEquals("spotify", DeskPlayers.pick(list, "spotify", null)?.id)
    }

    /**
     * The bug. Three paused sources; VLC is the one that was just playing and has just been paused.
     * Without the last-played tiebreak the card jumps to Firefox, because Firefox is simply first in
     * the laptop's order — which is MPRIS enumeration order and has nothing to do with what you touched.
     */
    @Test
    fun pausing_the_thing_you_were_listening_to_does_not_hand_the_card_away() {
        val list = listOf(firefox, vlc, spotify)
        assertEquals("vlc", DeskPlayers.pick(list, null, "vlc")?.id)
        // And the old behaviour, kept as the contrast: with no memory it really does pick Firefox.
        assertEquals("firefox", DeskPlayers.pick(list, null, null)?.id)
    }

    @Test
    fun a_tap_still_beats_what_played_last() {
        val list = listOf(firefox, vlc, spotify)
        assertEquals("spotify", DeskPlayers.pick(list, "spotify", "vlc")?.id)
    }

    @Test
    fun the_last_played_source_is_ignored_once_it_leaves_the_list() {
        // The app quit. Falling through to the first paused source is right; there is nothing else.
        val list = listOf(firefox, spotify)
        assertEquals("firefox", DeskPlayers.pick(list, null, "vlc")?.id)
    }

    /**
     * Stopped is not paused, and the difference matters: a stopped player has nothing loaded, so a
     * remote for it is a surface for nothing. The memory must not resurrect one.
     */
    @Test
    fun a_stopped_source_is_never_chosen_even_if_it_played_last() {
        val list = listOf(firefox, p("vlc", "Stopped"))
        assertEquals("firefox", DeskPlayers.pick(list, null, "vlc")?.id)
    }

    @Test
    fun nothing_is_chosen_when_everything_is_stopped() {
        val list = listOf(p("firefox", "Stopped"), p("vlc", "Stopped"))
        assertNull(DeskPlayers.pick(list, null, "vlc"))
        assertNull(DeskPlayers.pick(emptyList(), null, null))
    }

    /** A pin on an id that is not in the list must fall through rather than blank the card. */
    @Test
    fun a_stale_pin_falls_through_to_the_rest_of_the_chain() {
        val list = listOf(firefox, vlc)
        assertEquals("vlc", DeskPlayers.pick(list, "gone", "vlc")?.id)
    }

    /**
     * [DeskPlayers.noteWhatIsPlaying] must leave the memory alone when nothing is playing — that call
     * happens on every packet, including the one that reports the pause, and clearing it there would
     * undo the whole fix one packet after it worked.
     */
    @Test
    fun a_list_with_nothing_playing_does_not_erase_the_memory() {
        DeskPlayers.noteWhatIsPlaying(listOf(p("vlc", "Playing"), firefox))
        assertEquals("vlc", DeskPlayers.lastPlaying.value)
        DeskPlayers.noteWhatIsPlaying(listOf(vlc, firefox, spotify))
        assertEquals("vlc", DeskPlayers.lastPlaying.value)
        // A different source starting does replace it.
        DeskPlayers.noteWhatIsPlaying(listOf(vlc, p("spotify", "Playing")))
        assertEquals("spotify", DeskPlayers.lastPlaying.value)
    }

    @Test
    fun an_empty_list_leaves_the_memory_alone() {
        DeskPlayers.noteWhatIsPlaying(listOf(p("vlc", "Playing")))
        DeskPlayers.noteWhatIsPlaying(emptyList())
        assertEquals("vlc", DeskPlayers.lastPlaying.value)
    }
}
