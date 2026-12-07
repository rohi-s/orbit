package dev.orbit.companion.ui

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.unit.dp

/**
 * The icon set, built from the approved design's own path data.
 *
 * The `d` attributes below are copied out of `design/Phone.dc.html` rather than matched by eye against
 * a stock icon font. That is the point: the design draws a 20×20 line set at 1.6 stroke, and the
 * `material-icons` set is a 24×24 *filled* set — mixing them is what makes an app look assembled from
 * two kits. Copying the path data keeps the shapes identical to the thing that was approved, and costs
 * no dependency at all.
 *
 * Every icon is stroked black and tinted at the point of use, which is how `Icon(tint = …)` works:
 * `ColorFilter.tint` recolours the rasterised result, strokes included.
 */
object OrbitIcons {

    // --- the shell -------------------------------------------------------------------------------
    val Home = stroked("Home", "M3.4 8.6L10 3l6.6 5.6V17H3.4z")
    val Media = stroked(
        "Media",
        "M6.4 15.2V5.6l9-2v9.2",
        "M6.4 15.2a2 2 0 1 1-2.6-1.9",
        "M15.4 12.8a1.8 1.8 0 1 1-2.4-1.7",
    )
    val Mirror = stroked("Mirror", "M2.6 4.2h14.8v9.4H2.6zM7 17h6")
    val Clip = stroked("Clip", "M6 3h8v14H6zM8.4 3h3.2v2.2H8.4z")
    val More = stroked("More", "M10 4.6v.01M10 10v.01M10 15.4v.01")
    val Settings = stroked(
        "Settings",
        "M10 1.8v2.4M10 15.8v2.4M2.6 10h2.4M15 10h2.4M4.8 4.8l1.7 1.7M13.5 13.5l1.7 1.7" +
            "M15.2 4.8l-1.7 1.7M6.5 13.5l-1.7 1.7",
        "M12.6 10a2.6 2.6 0 1 1-5.2 0 2.6 2.6 0 0 1 5.2 0z",
    )

    /**
     * Search, and the two glyphs that point at it.
     *
     * Not in `design/Phone.dc.html` — the design has no search field, because search-and-play did not
     * exist when it was drawn. Constructed to the same rules instead (20×20 box, 1.6 stroke, round caps)
     * rather than pulled from an icon font, which is the thing the file header is about: a 24×24 filled
     * magnifier next to these would be visibly from another kit.
     */
    val Search = stroked("Search", "M12.4 8.6a3.8 3.8 0 1 1-7.6 0 3.8 3.8 0 0 1 7.6 0z", "M11.4 11.4l4 4")
    val Chevron = stroked("Chevron", "M7.6 4.4l6 5.6-6 5.6")

    /**
     * Clear the search field.
     *
     * Two crossing strokes on the same 20×20 box, spanning 5.8–14.2 so the ink box is exactly centred —
     * the one thing a glyph inside a small round button has to get right, and the reason the ±5s marks
     * needed a correction (see [Back5]).
     */
    val Close = stroked("Close", "M5.8 5.8l8.4 8.4", "M14.2 5.8l-8.4 8.4")
    val Refresh = stroked(
        "Refresh",
        "M16.4 10a6.4 6.4 0 1 1-2.1-4.7",
        "M16.6 2.6v3.4h-3.4",
    )

    /**
     * The trackpad's hidden controls, and the two states of full screen.
     *
     * Icon-only because the whole point of them is to not be there: the pad is the surface, and three
     * labelled buttons under it were what the design was asked to get rid of. Same 20×20 box and 1.6
     * stroke as everything else, so they sit with the set rather than beside it.
     */
    val Keys = stroked(
        "Keys",
        "M2.4 5.4h15.2v9.2H2.4z",
        "M5.8 8.8h.01M9.4 8.8h.01M13 8.8h.01",
        "M6.6 11.8h6.8",
    )
    /** An I-beam. A "T" would read as bold-text formatting, which is not what this opens. */
    val Type = stroked("Type", "M7.6 4h4.8M7.6 16h4.8", "M10 4v12")

    /**
     * A keyboard: a slab with three rows of keys and a space bar.
     *
     * Distinct from [Type], which is a text caret, because the two sit next to each other and mean
     * different things — text versus keystrokes. Two glyphs that both said "typing" would make the pair
     * unreadable, which is the whole reason this is not just a second caret.
     */
    val Keyboard = stroked(
        "Keyboard",
        "M2.6 5.4h14.8v9.2H2.6z",
        "M5 8h1M8 8h1M11 8h1M14 8h1",
        "M5 10.6h1M8 10.6h1M11 10.6h1M14 10.6h1",
        "M6.6 12.9h6.8",
    )
    val Expand = stroked(
        "Expand",
        "M3.4 7.6V3.4h4.2M12.4 3.4h4.2v4.2M16.6 12.4v4.2h-4.2M7.6 16.6H3.4v-4.2",
    )
    val Collapse = stroked(
        "Collapse",
        "M7.6 3.4v4.2H3.4M16.6 7.6h-4.2V3.4M12.4 16.6v-4.2h4.2M3.4 12.4h4.2v4.2",
    )

    // --- the status card -------------------------------------------------------------------------
    val Laptop = stroked("Laptop", "M1.8 3.6h16.4v10.4H1.8zM6.6 17h6.8")
    /** Notifications showing on the laptop. The bell and its clapper. */
    val Bell = stroked("Bell", "M5.4 13.8V9.2a4.6 4.6 0 0 1 9.2 0v4.6l1.4 1.4H4z", "M8.4 17.4h3.2")
    /** The same bell, struck through: Do Not Disturb. Shares the outline so the two swap in place. */
    val BellOff = stroked(
        "BellOff",
        "M5.4 13.8V9.2a4.6 4.6 0 0 1 9.2 0v4.6l1.4 1.4H4z",
        "M8.4 17.4h3.2",
        "M3.2 3.2l13.6 13.6",
    )
    /** This phone, for the one row where the phone itself is the subject — mirroring its screen. */
    val Phone = stroked("Phone", "M6 2.4h8v15.2H6z", "M9 15h2")
    /** The power glyph on the WAKE button. */
    val Wake = stroked("Wake", "M10 2.6v6.8", "M14.8 5.4a6.6 6.6 0 1 1-9.6 0")
    /**
     * The crescent the same button wears once the laptop is up and the press means "sleep".
     *
     * A moon rather than a second power glyph: the button changes what it *does*, so it has to change
     * what it looks like. Two readings of one power symbol would be a button whose meaning you have to
     * infer from a chip somewhere else on the card.
     */
    val Sleep = stroked("Sleep", "M15.4 12.6A6.4 6.4 0 0 1 7.4 4.6a6.6 6.6 0 1 0 8 8z")
    /** A padlock, for the tile that wakes the laptop's login screen. */
    /** A cross, for dismissing a media card the laptop is no longer behind. */
    val Dismiss = stroked("Dismiss", "M5.6 5.6l8.8 8.8", "M14.4 5.6l-8.8 8.8")

    /** Headphones — the laptop's sound, sent to this phone. */
    val Headphones = stroked(
        "Headphones",
        "M3.6 12.4v-2a6.4 6.4 0 0 1 12.8 0v2",
        "M3.6 11.6h2.6v5H4.8a1.2 1.2 0 0 1-1.2-1.2zM16.4 11.6h-2.6v5h1.4a1.2 1.2 0 0 0 1.2-1.2z",
    )
    val Unlock = stroked(
        "Unlock",
        "M4.4 9.2h11.2v7.4H4.4zM7.2 9.2V6.4a2.8 2.8 0 0 1 5.6 0",
    )

    // --- quick actions ---------------------------------------------------------------------------
    val Trackpad = stroked("Trackpad", "M2.6 2.6h14.8v14.8H2.6zM14.2 2.6v14.8")
    val Scan = stroked("Scan", "M2.8 6.4V3.6h2.8M14.4 3.6h2.8v2.8M17.2 13.6v2.8h-2.8M5.6 16.4H2.8v-2.8")
    /**
     * An upload arrow, where the design drew a tick.
     *
     * The only deliberate departure from the design's path data. The mockup's "Send file" tile carries a
     * checkmark, which reads as "done" on a button whose whole job is "start" — almost certainly a slip
     * while assembling the grid. Everything else here is verbatim.
     */
    val SendFile = stroked("SendFile", "M10 14.4V3.8", "M6 7.8L10 3.8l4 4", "M3.6 16.6h12.8")
    /**
     * The four room sub-screens that had no icon yet, drawn on the same 20x20 grid as the rest.
     *
     * `roomcontrol` used GNOME symbolic names (`alarm-symbolic`, `display-brightness-symbolic`) rather
     * than assets, so there was nothing to import — these are drawn to match this set's own line weight
     * and cap style instead of being pulled in at a different visual density.
     */
    /** An LED strip: a run with its pixels. For strip *modes*. */
    val Strip = stroked(
        "Strip",
        "M2.6 10h14.8",
        "M5.4 7.6v4.8M10 7.6v4.8M14.6 7.6v4.8",
    )

    /** Air conditioner: a wall unit with air moving out of it. */
    val Ac = stroked(
        "Ac",
        "M3 4.4h14a1 1 0 0 1 1 1v4.2a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1V5.4a1 1 0 0 1 1-1z",
        "M5.2 13.6c1.4 0 1.4 1.8 2.8 1.8",
        "M10 13.6c1.4 0 1.4 1.8 2.8 1.8",
    )

    /** A palette, for colour and animation selection. */
    val Palette = stroked(
        "Palette",
        "M10 2.6a7.4 7.4 0 0 0 0 14.8c1.2 0 1.6-.8 1.6-1.6 0-1.6 1-2 2.2-2h1.2a2.4 2.4 0 0 0 2.4-2.4A7.4 7.4 0 0 0 10 2.6z",
        "M6.6 7.4h.01M9.4 5.8h.01M12.6 6.8h.01M6.2 11h.01",
    )

    /** A clock, for schedules and alarms. */
    val Schedule = stroked(
        "Schedule",
        "M10 3.2a6.8 6.8 0 1 0 0 13.6 6.8 6.8 0 0 0 0-13.6z",
        "M10 6.6V10l2.6 1.6",
    )

    /**
     * A ceiling fan, drawn so it reads correctly **while spinning**.
     *
     * Three blades at 120°, not four at 90°: a four-blade rotor with a symmetric silhouette looks stationary
     * at certain speeds, because every quarter turn is identical. Three-fold symmetry has no such
     * coincidence at the rates this animates through, so the rotation is always legible as rotation.
     *
     * The hub is a separate closed path, so it stays put as a visual anchor while the blades sweep.
     */
    val Fan = stroked(
        "Fan",
        // Hub.
        "M10 8.4a1.6 1.6 0 1 0 0 3.2 1.6 1.6 0 0 0 0-3.2z",
        // Three blades, at 90°, 210° and 330°.
        "M10 8.4c0-2.6.6-4.4 2.2-4.4 1.5 0 2 1.6 1 3-.8 1.2-2 1.9-3.2 1.4z",
        "M8.6 10.8c-2.2 1.3-3.9 1.9-4.7.5-.7-1.3.4-2.6 2-2.7 1.4-.1 2.6.5 2.7 1.8z",
        "M11.4 10.8c2.2 1.3 3.4 2.7 2.6 4-.8 1.3-2.4.9-3.2-.5-.7-1.2-.7-2.6.6-3.3z",
    )

    /**
     * A crescent, for the night light.
     *
     * Not a dimmer version of the bulb: at 24 dp a "less bright bulb" is indistinguishable from the bulb,
     * and these two sit side by side. A different object is legible where a different intensity is not.
     */
    val NightLight = stroked(
        "NightLight",
        "M12.6 3.4a7 7 0 1 0 4 12.3 8.2 8.2 0 0 1-4-12.3z",
    )

    val Lights = stroked(
        "Lights",
        "M7.4 15.4h5.2M8.2 17.6h3.6",
        "M10 2.4a5 5 0 0 1 3 9v2.4H7v-2.4a5 5 0 0 1 3-9z",
    )
    val Webcam = stroked("Webcam", "M2.4 4.4h15.2v11.2H2.4z", "M13.4 10a3.4 3.4 0 1 1-6.8 0 3.4 3.4 0 0 1 6.8 0z")

    // --- the media controller --------------------------------------------------------------------
    /** The album-art placeholder's own glyph — a note, marked as a placeholder by the dashed box round it. */
    val Note = stroked(
        "Note",
        "M9.4 14.6V4.8l8.2-1.8v9.6",
        "M9.4 14.6a2.6 2.6 0 1 1-5.2 0 2.6 2.6 0 0 1 5.2 0z",
        "M17.6 12.6a2.2 2.2 0 1 1-4.4 0 2.2 2.2 0 0 1 4.4 0z",
    )
    /**
     * Back 5s: the arc only. The "5" is real text on top, exactly as the design draws it.
     *
     * **These two are the one pair in the set whose ink is not centred in its own box**, and the
     * arithmetic is worth writing down because `NowPlaying.kt` had to decide what to do about it. The arc
     * is a 275.2° sweep of a circle centred on (10,10) with r 6.6, so on its own it is exactly centred —
     * the stroke reaches 3.4−0.8 = 2.6 on the left and 16.6+0.8 = 17.4 on the right, and the same top and
     * bottom. The arrowhead then adds ink at (6.6,1.6), which with the 0.8 stroke halo reaches y = 0.8. So
     * the ink box is y ∈ [0.8, 17.4] — centred on 9.1, which is 0.9 units *above* the viewport's own
     * centre of 10. Compose positions an `ImageVector` by its viewport, so on paper the mark is drawn
     * 0.9/20 of its height too high, in both glyphs, and horizontally symmetric in both.
     *
     * Translating by that 0.9 was built and screenshotted and made the *ring* sit further off centre than
     * it fixed, so no correction is applied. `NowPlaying.kt`'s own note carries the two measurements.
     */
    val Back5 = stroked("Back5", "M9.4 3.4A6.6 6.6 0 1 1 3.4 10", "M6.6 1.6L9.4 3.4 7.2 5.8")
    val Forward5 = stroked("Forward5", "M10.6 3.4A6.6 6.6 0 1 0 16.6 10", "M13.4 1.6L10.6 3.4l2.2 2.4")
    val Speaker = stroked("Speaker", "M3.4 7.6h2.6L10 4v12l-4-3.6H3.4z", "M13.2 7.8c1 1.1 1 3.3 0 4.4")

    /**
     * The same cone with a cross where the sound wave was.
     *
     * The body is shared with [Speaker] deliberately: the two swap in place on one tap, and a glyph
     * whose outline also changed would read as a different control rather than the same one in its
     * other state.
     */
    val SpeakerMuted = stroked(
        "SpeakerMuted",
        "M3.4 7.6h2.6L10 4v12l-4-3.6H3.4z",
        "M13 8l3.6 4",
        "M16.6 8l-3.6 4",
    )

    /** Filled, because a transport button reads as a control only when it is solid. */
    val Play = filled("Play", "M6 3.4l9.4 6.6L6 16.6z")
    val Pause = filled("Pause", "M6 3.6h2.8v12.8H6zM11.2 3.6H14v12.8h-2.8z")

    /**
     * Previous and next, drawn to this set rather than borrowed.
     *
     * Filled to match [Play] and [Pause] — the three are one row of transport buttons and a stroked
     * skip next to a filled play reads as two kits. Deliberately shorter than [Play]: 11.2 units against
     * its 13.2, because they are the secondary controls in that row and equal height made the play
     * button stop being the obvious one. Both ink boxes span x ∈ [4.6, 15.4], so unlike the ±5s pair
     * above these two need no optical correction — the bar and the triangle balance about the centre by
     * construction.
     */
    val Previous = filled("Previous", "M15.4 4.4L8.2 10L15.4 15.6zM4.6 4.4h2.2v11.2H4.6z")
    val Next = filled("Next", "M4.6 4.4L11.8 10L4.6 15.6zM13.2 4.4h2.2v11.2h-2.2z")

    private fun stroked(name: String, vararg paths: String): ImageVector =
        ImageVector.Builder(name, 20.dp, 20.dp, 20f, 20f).apply {
            for (p in paths) {
                addPath(
                    pathData = addPathNodes(p),
                    // No fill at all: several of these paths are open arcs, and a fill would web them
                    // shut. The design's SVGs say `fill="none"` for the same reason.
                    fill = null,
                    stroke = SolidColor(Color.Black),
                    strokeLineWidth = 1.6f,
                    strokeLineCap = StrokeCap.Round,
                    strokeLineJoin = StrokeJoin.Round,
                )
            }
        }.build()

    private fun filled(name: String, path: String): ImageVector =
        ImageVector.Builder(name, 20.dp, 20.dp, 20f, 20f).apply {
            addPath(pathData = addPathNodes(path), fill = SolidColor(Color.Black))
        }.build()
}
