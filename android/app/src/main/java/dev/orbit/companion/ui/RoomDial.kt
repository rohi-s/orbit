package dev.orbit.companion.ui

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.sin

/**
 * A circular, infinite dial pinned to the right edge, for choosing between room sub-screens.
 *
 * ## What it is
 *
 * A full circle, most of it off the right edge of the screen — which is what makes it read as a dial
 * rather than a list. Its geometry never changes; what changes is how much of it is populated:
 *
 * * **At rest** three entries are visible — previous, current (highlighted), next. Enough to say "there is
 *   more this way" without becoming a menu.
 * * **While held** the window widens to five, so the destination is legible before the finger lifts.
 *
 * It is **circular**: dragging past the last entry arrives at the first, in both directions, with no end
 * stops and nothing rubber-banding.
 *
 * ## Three things that are silently wrong if done the obvious way
 *
 * 1. **`Math.floorMod`, not `%`.** Kotlin's `%` returns a negative result for a negative left operand, so
 *    dragging *upward* past zero would index backwards off the list. This is the entire difference between
 *    a circular dial and one that crashes at the seam.
 * 2. **The angle accumulates; only the index wraps.** Wrapping the angle to one revolution makes the dial
 *    visibly jump when it crosses the seam, because the shortest rotation between two angles is not the
 *    rotation the finger performed.
 * 3. **Entries are positioned by angle, not by list slot.** The visible window grows from three to five
 *    *during* a gesture. Positioning by slot would re-shuffle every entry the moment the window changed;
 *    positioning by angle means the two extra entries simply fade in where they already were.
 *
 * ## Why release commits, rather than switching live
 *
 * The user left this open — "or maybe switch the screen as well at the same time". Preview is live and the
 * *mount* is not, because every sub-screen that mounts asks for its own state, and one of those requests
 * reaches an ESP8266 that must not be polled. The label under the finger updates continuously; the content
 * behind changes once.
 *
 * ## Why the handle is narrow at rest
 *
 * These screens scroll vertically and this dial is driven by a vertical drag. They cannot both own the
 * gesture, and Android resolves that by giving a whole gesture to whoever took its `ACTION_DOWN` — the same
 * property the trackpad's joystick relies on rather than arbitrating. So the resting target is deliberately
 * a narrow strip: wide enough to grab, narrow enough that a scroll started near the right edge still
 * reaches the content. Only the engaged dial overhangs.
 */
@Composable
fun RoomDial(
    entries: List<Pair<String, androidx.compose.ui.graphics.vector.ImageVector>>,
    selected: Int,
    modifier: Modifier = Modifier,
    /**
     * How engaged the dial is, 0..1, reported as it animates.
     *
     * Exists so the parent can blur the content behind — the thing being blurred is not in this
     * composable's subtree, so this is the only place the value can come from. A callback rather than a
     * hoisted state holder: the dial owns the value and the parent only observes it.
     */
    onEngagement: (Float) -> Unit = {},
    onSelect: (Int) -> Unit,
) {
    if (entries.isEmpty()) return
    val c = Orbit.colors
    val density = LocalDensity.current
    val view = LocalView.current

    // Turns, accumulated. One unit is one entry. Never wrapped — see the class note.
    var turns by remember(entries.size) { mutableFloatStateOf(selected.toFloat()) }
    var engaged by remember { mutableStateOf(false) }
    // The last index a haptic fired for, so a tick happens once per detent crossed rather than per frame.
    var ticked by remember { mutableStateOf(selected) }

    // Follow an externally chosen index (a deep link, or the first composition) without fighting a drag.
    if (!engaged && Math.floorMod(Math.round(turns), entries.size) != selected) {
        turns = selected.toFloat()
    }

    val open by animateFloatAsState(
        if (engaged) 1f else 0f,
        orbitSpec(OrbitMotion.MORPH),
        label = "dialOpen",
    )
    // Magnetic detents: the dial is pulled toward whole entries as it turns.
    //
    // Asked for as "a sticky thing or magnet thing where when traversing, the screen name auto aligns in
    // middle like its being magneticcaly pulled to centered area". Implemented by biasing the *rendered*
    // position toward the nearest whole entry while still following the finger — the raw `turns` is what the
    // gesture writes and what the selection is read from, so the magnet changes how it feels without
    // changing where it lands.
    //
    // [MAGNET] is the strength. At 0 the dial tracks the finger exactly and feels slippery; at 1 it snaps
    // between entries and the drag feels broken because nothing moves until it jumps. The value is a
    // compromise and the two failure modes are in both directions, which is why it is named.
    val magnetised = if (engaged) {
        val nearest = Math.round(turns).toFloat()
        turns + (nearest - turns) * MAGNET
    } else {
        Math.round(turns).toFloat()
    }
    // Eased, so the dial settles into a detent rather than stopping dead on release.
    val shownTurns by animateFloatAsState(
        magnetised,
        orbitSpec(OrbitMotion.MORPH),
        label = "dialTurns",
    )

    // Reported every time it changes, so the parent's blur tracks the same curve as the dial's own growth
    // rather than a second animation that drifts out of step with it.
    LaunchedEffect(open) { onEngagement(open) }

    val visible = if (open > 0.5f) VISIBLE_OPEN else VISIBLE_REST
    // ── the geometry, derived so the arc's ends land exactly on the screen edge ──
    //
    // Three attempts got this wrong in three different ways, so the rule is written out. The centre is
    // **off-screen to the right** by [CENTRE_OFFSET] — the user's clarification: "i didnt mean litrelly when
    // i said that the cetnre shoul dbe on the ed[g]e, it can be outside the phone". What must touch the edge
    // is the arc's *ends*, not its centre.
    //
    // Given a centre `k` past the edge and a radius `R`, a point at angle `a` from straight-left sits
    // `R·cos(a) − k` in from the edge. So:
    //
    //   * the selected entry (a = 0) sits `R − k` in — that is [DEPTH_REST], how deep the arc reaches;
    //   * the ends touch the edge where `R·cos(a) = k`, i.e. at `a = acos(k/R)`.
    //
    // That last line is the whole fix. The sweep is not a constant to be tuned: it is whatever makes the
    // ends meet the edge, and the entries then divide it. Making the band a full 180° instead turned the
    // arc into a semicircle, which was worse — "it was lookign good as an arc, it just needed to shift ro
    // right".
    val depth = lerpDp(DEPTH_REST, DEPTH_OPEN, open)
    val radius = CENTRE_OFFSET + depth
    // Hoisted rather than recomputed in the Canvas: the labels are positioned against the band's inner
    // rim, so the number that draws the rim and the number that places the text have to be one number.
    val bandNow = lerpDp(BAND, BAND_OPEN, open)
    val halfSweepDeg = Math.toDegrees(
        kotlin.math.acos((CENTRE_OFFSET.value / radius.value).coerceIn(0f, 1f).toDouble())
    ).toFloat()
    // Half an entry of margin at each end, so the outermost icon is not sliced by the screen edge.
    // `(visible - 1) / 2` is the count of entries from the centre to the outermost one — one when three are
    // shown, two when five are. It is **not** `visible / 2`, and that off-by-a-half is why the icons kept
    // landing short of the edge: it made the spacing 27.4° where the annotation wants 39°, and no amount of
    // adjusting the radius or offset could fix a divisor that was wrong.
    //
    // Checked against the user's marked positions: this gives the selected icon at (648, 852) and its
    // neighbour at (700, 705), which are the two red circles to the pixel.
    val anglePerEntry = halfSweepDeg / ((visible - 1) / 2f + END_MARGIN)

    // A single always-running phase, used for every held-state animation.
    //
    // One driver rather than several: the bubbles and the bloom pulse have to agree, and two independent
    // infinite transitions drift apart within a few seconds. It runs regardless of `engaged` and is simply
    // multiplied by `open`, so nothing is drawn when the dial is idle — cheaper than starting and stopping
    // an animation, and it means the motion is already at speed the instant a finger lands rather than
    // accelerating from zero.
    val phase by rememberInfiniteTransition(label = "dialPhase").animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 2400, easing = LinearEasing),
        ),
        label = "phase",
    )

    // Two boxes, and the split is the point.
    //
    // The first version made the drawing area and the touch strip the same 30 dp box, which left the
    // labels nowhere to render — they were clipped to "Light", "Strip", "Schedu" against the screen edge.
    // The *drawn* dial needs room; the *touchable* strip must stay narrow so a scroll starting near the
    // right edge still reaches the content rather than turning the dial. So: a wide box that draws and
    // catches nothing, and a narrow one inside it that catches everything.
    Box(
        modifier.fillMaxHeight().width(DRAW_W),
        contentAlignment = Alignment.CenterEnd,
    ) {
        // The gesture covers the whole **band**, not a strip at the screen edge.
        //
        // It used to be a 30 dp edge strip, which meant the dial could only be grabbed by its very rim
        // even though the whole arc looks grabbable — the user's correction: "the touch point can be
        // anywhere on the dial, not only the right most edge".
        //
        // The subtlety is that this box is much wider than the band, and everything in it that is *not*
        // the band has to keep working — the room controls are under there. So the gesture is written with
        // `awaitEachGesture` rather than `detectVerticalDragGestures`: a touch is tested against the
        // annulus first, and if it misses, the event is **left unconsumed** and falls through to whatever
        // is beneath. A `detect*` helper would have consumed the down before anyone could ask where it was.
        Box(
            Modifier
                // Sized to the **band**, not to the drawing area.
                //
                // `matchParentSize()` here was a serious bug: the drawing box is `DRAW_W` (230 dp) wide and
                // full height, and Compose delivers a touch to the topmost child that hits and has a
                // pointer-input modifier. This dial is added last in `LightsScreen`, so it was on top and
                // swallowed every touch in the right 230 dp of the screen, top to bottom — the content
                // underneath never saw them. Returning early without consuming does not help: by then the
                // hit test has already chosen its target.
                //
                // The user saw the whole screen dead except the fan's `−` button, which is the one control
                // whose left edge pokes out past the box. So the touchable area is now the band's own extent,
                // derived from the geometry so it cannot drift from what is drawn: the band reaches
                // `(R − CENTRE_OFFSET) + band/2` in from the edge and spans `±R·sin(halfSweep)` vertically,
                // both taken at the **engaged** size since that is the larger.
                .align(Alignment.CenterEnd)
                .width(TOUCH_W)
                .height(TOUCH_H)
                .pointerInput(entries.size) {
                    // The **same** centre the arc is drawn about — off-screen to the right by
                    // CENTRE_OFFSET. It used to be `size.width` alone, which put the touchable ring
                    // 110 dp to the left of the visible one: the arc moved when the geometry was
                    // corrected and the hit test did not follow it. Reported as the touch point being
                    // "still in the older position", which is exactly what it was.
                    val centre = Offset(
                        size.width + with(density) { CENTRE_OFFSET.toPx() },
                        size.height / 2f,
                    )
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        val rPx = with(density) { radius.toPx() }
                        val bandPx = with(density) { lerpDp(BAND, BAND_OPEN, open).toPx() }
                        val d = (down.position - centre).getDistance()
                        // Generous on the inner side: the band is 40 dp and a finger aiming at a label
                        // lands a little inside it more often than outside.
                        if (d < rPx - bandPx || d > rPx + bandPx * 0.75f) {
                            return@awaitEachGesture   // not the dial — leave it for the content
                        }
                        down.consume()
                        engaged = true
                        var lastY = down.position.y
                        while (true) {
                            val event = awaitPointerEvent()
                            val ch = event.changes.firstOrNull { it.id == down.id } ?: break
                            if (!ch.pressed) break
                            val dy = ch.position.y - lastY
                            lastY = ch.position.y
                            ch.consume()
                            // Upward drag advances. Divided by a fixed travel per entry so the feel does
                            // not depend on screen height.
                            turns -= dy / with(density) { TRAVEL_PER_ENTRY.toPx() }
                            val now = Math.floorMod(Math.round(turns), entries.size)
                            if (now != ticked) {
                                ticked = now
                                // The only feedback that a detent was crossed. With no end stops there is
                                // nothing else to tell a finger it moved by one rather than by three.
                                view.performHapticFeedback(
                                    android.view.HapticFeedbackConstants.CLOCK_TICK
                                )
                            }
                        }
                        engaged = false
                        onSelect(Math.floorMod(Math.round(turns), entries.size))
                    }
                }
        )

        // The dial's body: a band the labels sit *inside*, with edges and a highlighted segment.
        //
        // A single hairline arc was not enough — the labels read as text that happened to be curved. The
        // user asked for the dial itself to be visible: "put decent border or background of entire dial
        // containing other two screen names". So the band is drawn at the same radius the labels are
        // placed on, thick enough to contain them, which is what makes them look mounted on a rim rather
        // than floating near one.
        //
        // Drawn across whatever content is underneath rather than in a reserved gutter — a dial given its
        // own column reads as a scrollbar.
        Canvas(Modifier.fillMaxSize()) {
            val r = with(density) { radius.toPx() }
            // Thicker when engaged: at rest it holds a 20 dp icon; engaged it must hold icon plus label.
            val band = with(density) { bandNow.toPx() }
            val hair = with(density) { 1.dp.toPx() }
            // Centre on the right edge, vertically centred: the same point the labels are placed around.
            // Off-screen to the right by CENTRE_OFFSET — see the geometry note above.
            val centre = Offset(size.width + with(density) { CENTRE_OFFSET.toPx() }, size.height / 2f)
            fun ring(rad: Float, colour: Color, width: Float, from: Float = 90f, sweep: Float = 180f) {
                drawArc(
                    color = colour,
                    startAngle = from,
                    sweepAngle = sweep,
                    useCenter = false,
                    topLeft = Offset(centre.x - rad, centre.y - rad),
                    size = Size(rad * 2, rad * 2),
                    // Rounded, not butt caps: square ends made the band look like a ribbon someone had cut
                    // rather than a segment of a dial.
                    style = Stroke(width = width, cap = StrokeCap.Round),
                )
            }

            // The band spans the **whole visible half**, edge to edge.
            //
            // This is the geometry correction that mattered. The centre sits on the screen's right edge (it
            // may even be off-screen, which is fine) and what the user actually asked for is that "the dial
            // arc's end can touch the screen edge". An arc whose ends touch the edge *is* a 180° sweep about
            // a centre on that edge — anything less leaves the visible gap that made the dial look like it
            // was floating in from nowhere.
            //
            // So the sweep is fixed at 180° and the **entries divide it**, rather than the entries setting
            // the sweep. That inverts the previous rule and is why `anglePerEntry` is derived below instead
            // of being a constant: three entries take 60° each, five take 36°, and either way the band runs
            // from edge to edge.
            val from = 180f - halfSweepDeg
            val sweep = halfSweepDeg * 2f

            // A ring, not a filled sector.
            //
            // The sector was tried and rejected — "its pizza slice which is looking bad". The ring is the
            // right shape, and the reason the first attempt at it failed was never the shape: a 40 dp band
            // cannot contain the words "Strip mode", so the labels overhung it. That is solved by putting
            // an **icon** on the ring at rest and showing text only once the dial is engaged and wide
            // enough to hold it — the user's own suggestion, and what reconciles the better shape with the
            // labels the screens need.
            ring(r, c.card.copy(alpha = 0.90f + 0.10f * open), band, from, sweep)
            // The segment behind the current entry, brighter — "mainly the current screen", as asked. A
            // sector rather than the whole band, which is the same idiom the trackpad joystick uses to say
            // "this one" rather than "somewhere around here".
            // The highlight is one entry wide **including its round caps**, not one entry of sweep.
            //
            // A round cap adds `atan((band/2) / r)` of angle beyond each end of the sweep — 9.7° at rest
            // and 14.6° once the band has grown to 74 dp, which is *more* than half the 25.3° an entry
            // gets when five are shown. So a segment given a full entry of sweep reached a quarter of the
            // way past its neighbours' icons: measured on a screencap, the clock and strip icons sat half
            // inside the purple. That is the one thing the user ruled out — the unselected entries belong
            // "within the non purple area of the dial".
            //
            // Subtracting the caps keeps the purple inside its own entry at any thickness. When the dial
            // is open there is nothing left but the caps, so the highlight becomes a disc behind the
            // selected icon — which is how the user drew it on the annotation: a circle with a cross in
            // it, and the note "the circle with cross is the one where i wanna show the icon whose screen
            // will be selected".
            val capDeg = Math.toDegrees(kotlin.math.atan(((band / 2f) / r).toDouble())).toFloat()
            val highlight = (anglePerEntry - 2f * capDeg).coerceAtLeast(1.5f)
            ring(
                r,
                lerp(c.accentSoft, c.accent.copy(alpha = 0.26f), open),
                band,
                from = 180f - highlight / 2f,
                sweep = highlight,
            )
            // ── held-state animation ──────────────────────────────────────────────
            // Everything below is scaled by `open`, so an idle dial draws none of it.
            if (open > 0.01f) {
                // A bloom either side of the band, drawn as overlapping arcs with falling alpha.
                //
                // Not a blur and not a radial-gradient brush. Blur was rejected on frame cost in the
                // joystick work; a gradient would have to be rebuilt every frame because the glow
                // breathes, and a per-frame gradient is the same rejection for the same reason. Arcs are
                // plain geometry and there are ten of them.
                val breathe = 0.5f + 0.5f * kotlin.math.sin(phase * 2f * Math.PI.toFloat())
                // Spread by a **fixed** distance, not by the band's thickness. It used to be
                // `band * (0.5 + i·0.34)`, which was fine while the band was 40 dp and absurd once the
                // engaged band grew past 100: the glow reached nearly 200 dp and rendered as concentric
                // ripples across half the screen. A glow hugs the thing it belongs to; its size is a
                // property of the glow, not of what it surrounds.
                //
                // The **overlap** is what makes it read as light rather than as rings. Three arcs spaced
                // further apart than they were wide still banded: measured off a screencap, the radial
                // brightness outside the rim went 37 → 46 → 33 → 38 → 29, i.e. it rose, dipped and rose
                // again over 27 dp. Each arc is now [GLOW_OVERLAP] times as wide as the step between
                // arcs, so every radius is lit by two or three of them and the falloff is monotonic.
                val step = with(density) { GLOW_STEP.toPx() }
                val w = step * GLOW_OVERLAP
                for (i in 0 until GLOW_RINGS) {
                    // From `i = 0`, so the first arc is centred **on** the rim rather than outside it.
                    // Starting at 1 left a measurable dip in the first 3 dp — the brightest ring began
                    // just inside the band, where the band's own fill hides it, and the outside of the rim
                    // got only the tail of it.
                    val spread = band / 2f + step * i
                    // 1 at the rim, 0 past the outermost arc. Squared, because a linear ramp still has a
                    // visible edge where it reaches zero.
                    val fall = 1f - i / GLOW_RINGS.toFloat()
                    val fade = open * GLOW_ALPHA * fall * fall * (0.7f + 0.3f * breathe)
                    if (fade <= 0f) continue
                    ring(r + spread, c.accent.copy(alpha = fade), w, from, sweep)
                    // Dimmer on the far side: that half runs off the screen edge, so a symmetric glow
                    // reads as brighter there than here.
                    ring(r - spread, c.accent.copy(alpha = fade * 0.6f), w, from, sweep)
                }
            }

            // Both rims, so the ring is a defined band rather than a fading smear.
            ring(r + band / 2f, c.accentLine.copy(alpha = 0.34f + 0.30f * open), hair, from, sweep)
            ring(r - band / 2f, c.accentLine.copy(alpha = 0.20f + 0.22f * open), hair, from, sweep)
        }

        // Each visible entry, placed by its own angle. `offset` is signed distance in entries from the
        // current position, so -1 is the one above and +1 the one below, and the fractional part is
        // whatever the finger is doing between detents.
        val half = visible / 2
        for (offset in -half..half) {
            val slot = Math.round(shownTurns).toInt() + offset
            val idx = Math.floorMod(slot, entries.size)
            // Distance from dead centre, fractional. 0 at the selected entry, 1 at its neighbour.
            val dist = slot - shownTurns
            val a = dist * anglePerEntry
            // Fades with distance so the ends of the window do not stop abruptly, and fades in as the
            // window widens on engage.
            val edge = (1f - abs(dist) / (half + 0.5f)).coerceIn(0f, 1f)
            val alpha = edge * (if (abs(dist) > VISIBLE_REST / 2) open else 1f)
            if (alpha <= 0.01f) continue

            val rad = Math.toRadians(a.toDouble())
            // **The circle's centre is on the right edge of the screen**, not off it.
            //
            // The first version placed the centre `radius` to the right of the screen, so the arc was a
            // shallow sliver and the entries barely moved inward — it read as a curved list. With the
            // centre on the edge, the visible half is a true semicircle reaching `radius` into the screen:
            // the selected entry sits at the deepest point and its neighbours swing back toward the edge
            // above and below it. That is what makes it a dial.
            //
            // So: `cos` gives depth from the edge (full radius at the selected entry, zero at ±90°), and
            // `sin` gives vertical travel. Note this is `-radius * cos(a)`, not `-radius * (1 - cos(a))`
            // — the difference between the two is precisely where the centre is.
            // In from the right edge by `R·cos(a) − k`; negative because the offset runs leftward.
            val dx = -((radius.value * cos(rad)).toFloat() - CENTRE_OFFSET.value)
            val dy = (radius.value * sin(rad)).toFloat()
            val current = abs(dist) < 0.5f

            // An icon always; the label only once the dial is open enough to hold it.
            //
            // This is what makes the ring shape work. Text on a 40 dp band overhung it in every direction;
            // an icon sits in it comfortably, and by the time the label appears the band has grown to hold
            // both. The user's suggestion, and what reconciled the shape they preferred with the labels the
            // screens need.
            // Icon and label are placed **separately**, from the same `dx`/`dy`.
            //
            // They were one `Row` rotated as a unit, which put its two ends at different heights so the
            // label sat above or below the icon it belongs to. Sharing a `dy` is what stops that. The
            // rest of the "mismatch" was not in this loop at all: see [offsetDp], which was displacing
            // every element by its own size, so the icon and its label — different sizes — could not
            // agree even when the arithmetic here was right.
            val iconPx = lerpDp(
                if (current) 22.dp else 18.dp,
                if (current) ICON_OPEN else ICON_OPEN * 0.78f,
                open,
            )
            val lean = a * kotlin.math.min(1f, abs(dist))

            Icon(
                entries[idx].second,
                contentDescription = entries[idx].first,
                modifier = Modifier
                    .offsetDp(dx.dp, dy.dp)
                    .size(iconPx)
                    .rotate(lean),
                tint = (if (current) c.accentText else c.dim).copy(alpha = alpha),
            )
            // Where a label's **right edge** goes, measured leftward from its icon's centre.
            //
            // Two different rules, because the annotation shows two different things. The selected label
            // is out beyond the dial altogether — "the text is outside the dial but most wieght/size" —
            // while the others tuck against it. The unselected gap is derived from the band's own
            // thickness rather than guessed, so they clear the inner rim by [LABEL_CLEAR] and no more
            // however thick the band is at this moment; a fixed 9 dp put them half inside the band,
            // straddling the rim they should be sitting outside.
            // ── the labels: two treatments, one switch ────────────────────────────────────
            //
            // [LABEL_STYLE] picks between them and nothing else reads it, so reverting is that one
            // line and not a reconstruction. Asked for in those terms: "preserve what is done, comment
            // it or something, and then try to do the animated rotated text as it was".
            //
            // What differs between them is **only the text** — its gap from the icon, its size, and
            // whether it leans with the arc. Neither touches the icons: their placement was measured
            // against the user's annotated frame and confirmed ("the unengaged dial is fixed"), and
            // `iconPx`/`dx`/`dy`/`lean` above are shared by both styles unchanged.
            //
            // How focused this entry is: 1 at dead centre, 0 at its neighbour and beyond.
            //
            // Deliberately a continuous function of `dist` rather than the `current` step at
            // |dist| < 0.5. `dist` is derived from `shownTurns`, which is already an
            // `animateFloatAsState`, so everything driven by `focus` inherits that animation for free
            // and there is no second spec to fall out of step with the dial's own motion. The step is
            // exactly what made the old label snap between its two sizes in one frame.
            val focus = (1f - abs(dist)).coerceIn(0f, 1f)
            val rotating = LABEL_STYLE == LabelStyle.ROTATING
            val labelGap = if (rotating) {
                // As it was: the selected label out past the dial entirely, the rest tucked against
                // the rim. Preserved verbatim — this is the line the fallback replaces.
                if (current) iconPx / 2 + SELECTED_LABEL_GAP else bandNow / 2 + LABEL_CLEAR
            } else {
                // Grown in place rather than pushed out — "instead of moving far, we will increase the
                // size when in focus". One rule for every label, so the focused one does not move at
                // all relative to its neighbours; [FOCUS_GAP] is only the extra clearance a larger
                // label needs off the outer rim, and it is lerped by `focus` rather than switched.
                bandNow / 2 + LABEL_CLEAR + FOCUS_GAP * focus
            }
            val labelSp = if (rotating) {
                (if (current) 17f else 12f) * (0.75f + 0.35f * open)
            } else {
                // Continuous in `focus`, which is the point: with the distance given up, the size *is*
                // the emphasis, so it must not arrive in one frame. It also reaches further than the
                // old 17 sp, because it is now carrying emphasis the 124 dp used to carry.
                (LABEL_SP_REST + (LABEL_SP_FOCUS - LABEL_SP_REST) * focus) * (0.75f + 0.35f * open)
            }
            val labelWeight = if (rotating) {
                if (current) FontWeight.Bold else FontWeight.Normal
            } else {
                // Ramped alongside the size, for the same reason. A weight that steps while the size
                // is mid-ramp pops halfway through, which reads as a glitch rather than as emphasis.
                FontWeight(
                    (FontWeight.Normal.weight +
                        (FontWeight.Bold.weight - FontWeight.Normal.weight) * focus)
                        .toInt().coerceIn(1, 1000)
                )
            }
            // Same argument as the weight: with the size continuous, a stepped colour is the one
            // remaining thing that would still snap.
            val labelInk = if (rotating) {
                if (current) c.accentText else c.dim
            } else {
                lerp(c.dim, c.accentText, focus)
            }
            if (open > 0.02f) {
                Text(
                    entries[idx].first,
                    fontSize = labelSp.sp,
                    fontWeight = labelWeight,
                    maxLines = 1,
                    color = labelInk.copy(alpha = alpha * open),
                    modifier = Modifier
                        .offsetDp(dx.dp - labelGap, dy.dp, anchorRight = true)
                        // ROTATING: leans with the arc about its **own centre**, by the same
                        // `a · min(1, |dist|)` the icons use — which is why a label straightens as it
                        // arrives at the centre and is fully turned once it is a whole entry away.
                        // Rotation about the element's own centre is what `Modifier.rotate` does and is
                        // what makes this safe to add here: it changes no layout bound, so the measured
                        // placement above is untouched.
                        //
                        // GROWING: upright, and the constant is multiplied in rather than merely
                        // documented so the decision lives in the render.
                        .rotate(if (rotating) lean * LABEL_TILT else 0f),
                )
            }
        }

    }
}

/** Entries shown when the dial is idle: previous, current, next. */
private const val VISIBLE_REST = 3

/** Entries shown while a finger is on it. */
private const val VISIBLE_OPEN = 5

/**
 * Which of the two label treatments is live. **Flip this one line to swap them; nothing else reads it.**
 *
 * Both are kept on purpose. The user asked for exactly one more attempt at the rotated text and named the
 * fallback in the same breath: "i want to give it a single try in fixing it. preserve what is done, comment
 * it or something, and then try to do the animated rotated text as it was [...] if it works well, we will
 * finalize it, else we will revert to current one".
 *
 * Neither style touches the icons. That was explicit — "keep the icon as they are placed right now, only
 * touch the text placement" — and it is enforced structurally: `iconPx`, `dx`, `dy` and `lean` are computed
 * once, above the branch, and the [LabelStyle] switch is read only by the `Text`.
 *
 * ## The attempt was made, and this is what it looked like
 *
 * [LabelStyle.ROTATING] was built and screenshotted on the device in the real engaged state (held with a
 * zero-length `input swipe`, captured mid-hold). It reads badly, for three reasons and only the first was
 * anticipated:
 *
 * 1. **The magnitude at the ends.** `anglePerEntry` is `acos(81/142) / 2.185` = 25.3°, so the neighbours
 *    sit at 25.3° and the outermost pair at 50.6°. "Strip panel" at 50.6° is a word you tilt your head
 *    for — the same verdict as last time, now with the number attached.
 * 2. **The two sides lean opposite ways**, because the tilt follows the arc. Four labels at +50, +25, −25
 *    and −50 read as scattered rather than as arranged, which is the opposite of what a dial is for.
 * 3. **Rotation eats the rim clearance**, and this one is geometry rather than taste. [LABEL_CLEAR] is
 *    7 dp because an upright label needs `h/2` of room off the inner rim. A label rotated by θ needs
 *    `(w·sin θ + h·cos θ) / 2`, and for a ~95 dp-wide "Strip panel" at 50.6° that is ~45 dp. So the
 *    rotated labels cross the hairline rim they are supposed to sit outside — visible in the screenshot
 *    on both "Schedules" and "Strip panel". Fixing it would mean moving the text, which is the one thing
 *    the brief ruled out.
 *
 * The focused label gains nothing either way: `lean` is `a · min(1, |dist|)`, which is ~0 at dead centre,
 * so the entry the eye is actually on is upright in both styles.
 *
 * So [LabelStyle.GROWING] is live, which is the fallback the user pre-approved. ROTATING is one word away
 * if they want to see it themselves.
 */
private val LABEL_STYLE = LabelStyle.GROWING

/** The two label treatments. See [LABEL_STYLE] for why both exist. */
private enum class LabelStyle {
    /**
     * Labels lean with the arc, by `a · min(1, |dist|)` about each label's own centre, so a label
     * straightens as it arrives at the centre. The behaviour from before [LABEL_TILT] was set to zero.
     *
     * The known objection, which is what the one attempt is testing against: the outermost entries sit
     * ~50° round when the dial is open, and the verdict on that last time was "the text orientation is
     * weird".
     */
    ROTATING,

    /**
     * Labels stay upright and the focused one **grows in place**.
     *
     * Today's treatment plus the two changes the user pre-approved for it: "instead of moving far, we will
     * increase the size when in focus - and also add a smooth transition when changing size". So
     * [SELECTED_LABEL_GAP]'s 124 dp is not used here at all — the focused label sits [FOCUS_GAP] further
     * out than its neighbours and no more — and the size ramps continuously with `focus` rather than
     * switching at the halfway mark.
     */
    GROWING,
}

/**
 * How much of its entry's own angle a label is tilted by under [LabelStyle.ROTATING].
 *
 * 1 means the label leans exactly as far as its icon does. It is a separate knob from the style so the
 * attempt can be softened rather than only accepted or rejected — a half-lean is a real third option, and
 * the reason the tilt was rejected before was its magnitude at the ends of the window, not its existence.
 *
 * Under [LabelStyle.GROWING] this is not read: the render passes a literal zero, so the upright decision
 * lives in the render and not only in a comment.
 */
private const val LABEL_TILT = 1f

/**
 * How much further out the focused label sits than its neighbours, under [LabelStyle.GROWING].
 *
 * Small, and that is the whole change: the user has said twice that the *growth* is wanted and the extra
 * distance is not. Measured against the geometry rather than chosen — at the engaged size the band's outer
 * rim is 98 dp in from the screen edge and the selected icon's centre is 61 dp in, so an unfocused gap of
 * `BAND_OPEN / 2 + LABEL_CLEAR` = 44 dp already puts the focused label's right edge 7 dp clear of the rim.
 * This is the further clearance a label roughly twice the height needs to look equally clear of it, and it
 * lands 14 dp out. [SELECTED_LABEL_GAP] put it 104 dp out.
 */
private val FOCUS_GAP = 7.dp

/** A label's size when it is a whole entry or more from the centre, under [LabelStyle.GROWING]. */
private const val LABEL_SP_REST = 12f

/**
 * A label's size at dead centre, under [LabelStyle.GROWING].
 *
 * Larger than the 17 sp the pushed-out version used, because it is now carrying the emphasis that the
 * 124 dp of distance used to carry. Bounded by the band it has to look mounted against: a 22 sp line is
 * about 26 dp tall inside a 74 dp band, which still reads as sitting beside the dial rather than spanning
 * it.
 */
private const val LABEL_SP_FOCUS = 22f

/** Finger travel that advances one entry. Fixed in dp so the feel is the same on any screen. */
private val TRAVEL_PER_ENTRY = 46.dp

/** The dial's radius, idle and engaged. Larger when engaged, so the arc opens out under the finger. */
/**
 * How far past the right edge of the screen the arc's centre sits.
 *
 * This is what makes it a shallow arc hugging the edge rather than a semicircle bulging out of it. A centre
 * *on* the edge forces a 180° sweep for the ends to touch, which is the semicircle that was rejected.
 */
/**
 * Spare arc past the outermost entry, measured in entries.
 *
 * Every number in this block is **measured from the user's annotated screenshot**, not chosen: they marked
 * the three icon positions and the geometry follows from them. Solving for a centre `k` past the edge and
 * radius `R` that put the selected entry 36 dp in and its neighbour 39° round gives R = 117 dp, k = 81 dp,
 * and a half-sweep of 46.2°.
 *
 * This is the arc left *past* the outermost entry, so the outermost icon is not sliced by the screen edge:
 * 46.2° of sweep over a 39° spacing is 1.185 entries, of which 1 reaches the neighbour and 0.185 is spare.
 */
private const val END_MARGIN = 0.185f

/**
 * How far the selected entry's label sits left of its **icon's edge**.
 *
 * Much larger than the other labels' gap, because on the annotated frame the selected label is out beyond
 * the dial's inner rim entirely — "the text is outside the dial but most wieght/size" — while the
 * unselected ones sit tucked against their own icons.
 *
 * Measured, not chosen: on the annotation the selected label's right edge is at x 355 and the icon the
 * user ringed is centred at x 597, so the gap is (597 − 355)/1.75 px per dp = 138 dp from the icon's
 * centre, and 124 dp from its edge at a 34 dp icon. 96 dp was a guess and left the label overlapping the
 * band's inner rim, which is the one thing the user's note about it rules out.
 */
/*
 * Read only by [LabelStyle.ROTATING]. Under the live [LabelStyle.GROWING] the focused label is not pushed
 * out at all — see [FOCUS_GAP] — because the extra distance is the half of this the user rejected: "instead
 * of moving far, we will increase the size when in focus". The measurement above is kept because it is the
 * measurement, and the style it belongs to is one word away.
 */
private val SELECTED_LABEL_GAP = 124.dp

private val CENTRE_OFFSET = 81.dp

/**
 * How far the arc reaches in from the edge at its deepest point, at rest and while held.
 *
 * The expansion is deliberately modest — "the dial enlarges a lot. it should enlarge this much. reduce that
 * ratio [...] the dial shouldnt move too much to the left and stay aligned to right side when engaged".
 * Growing the depth rather than the radius is what keeps it anchored: the ends stay on the edge either way,
 * and only the belly moves.
 */
// The arc's half-height is `sqrt(d·(d + 2k))` for depth `d` and offset `k` — worth writing down, because
// it is why the first numbers made an arc 400 dp tall that ran through the cards above and below it.
// Raising the offset to "shift it right" *increases* the height unless the depth comes down with it.
/**
 * How strongly the dial is pulled toward whole entries while turning.
 *
 * Loose on purpose. 0.62 was tried and the verdict was "the magnet is too strong. we gotta make it loose.
 * it can be way more loose i dont mind" — a strong magnet fights the finger, which reads as the dial
 * resisting rather than helping. At this strength it only nudges toward a detent near one and otherwise
 * tracks the drag.
 */
private const val MAGNET = 0.18f

/** How far each glow arc sits outside the last. Small and fixed — see the note at the draw site. */
private val GLOW_STEP = 4.dp

/** How many glow arcs. Together with [GLOW_STEP] this is how far the glow reaches: 5 × 4 dp. */
private const val GLOW_RINGS = 5

/**
 * Each glow arc's width as a multiple of [GLOW_STEP].
 *
 * Above 1 is the whole point: at 1 the arcs merely touch and the seams show as concentric rings, which is
 * the banding the previous version was measured to have. At 2.6 every radius is covered by two or three
 * arcs and the sum falls off smoothly.
 */
private const val GLOW_OVERLAP = 2.6f

/**
 * Peak alpha of a single glow arc.
 *
 * Low, because [GLOW_OVERLAP] arcs stack: the brightest radius carries roughly two and a half times this.
 */
private const val GLOW_ALPHA = 0.05f

/** Icon size when the dial is fully engaged — sized to fill its share of the widened band. */
private val ICON_OPEN = 34.dp

private val DEPTH_REST = 36.dp
private val DEPTH_OPEN = 61.dp

/** The touchable strip. Narrow on purpose — see the class note on not stealing the content's scroll. */
private val HANDLE_W = 30.dp

/**
 * How much room the *drawn* dial gets: the engaged radius plus a label's width.
 *
 * Deliberately generous, and deliberately overlapping the content rather than reserving a gutter beside
 * it — the user's brief was that "the dial can take decent space and other element builds across it".
 * A dial that is given only its own column reads as a scrollbar.
 */
private val DRAW_W = 230.dp

/**
 * The touchable region: the band's own extent, with a little margin.
 *
 * Derived rather than chosen, and taken at the engaged size because that is the larger of the two. Getting
 * this wrong is not a cosmetic matter — a touch box bigger than the band steals every touch beneath it,
 * which is precisely what `matchParentSize()` did.
 *
 * Width: the band's outer edge is `(R − CENTRE_OFFSET) + band/2` in from the screen edge, which at the
 * engaged radius (81 + 61 = 142 dp) and band (74 dp) is 61 + 37 = 98 dp.
 * Height: `2 · R · sin(acos(CENTRE_OFFSET / R))` = 2 · 142 · 0.822 ≈ 233 dp.
 */
private val TOUCH_W = 98.dp + 14.dp
private val TOUCH_H = 233.dp + 18.dp

/**
 * How far an unselected label clears the band's inner rim.
 *
 * Small: they are meant to read as belonging to the dial, just not as being mounted inside it. What this
 * must not be is zero — a label whose right edge is exactly on the rim looks like a mistake, because the
 * rim is a hairline and the text's own side bearing is not quite nothing.
 */
private val LABEL_CLEAR = 7.dp

/**
 * Thickness of the dial's body.
 *
 * Sized to contain a label rather than chosen by eye: the labels are placed on the circle of radius
 * `radius`, so the band has to straddle that circle by at least half a line's height on each side or the
 * text sits on its rim instead of inside it.
 */
// **Do not thicken this to make the fan dial's arc thicker.** That request — "i wanted it to be thicker
// like the visible arc, the distance between inner arc and outer arc" — was about the *fan speed* dial in
// `ui/Lights.kt`, not this navigation dial, and it was once actioned here by mistake (BAND 40 -> 54,
// DEPTH_REST 36 -> 29 to keep the outer edge put). The cost was not cosmetic: the icons sit on the band's
// centre line and [DEPTH_REST] is one of the constants their resting positions are derived from, so it
// moved every resting icon 7 dp outward — off the positions measured from the user's annotated screenshot
// and confirmed as "the unengaged dial is fixed". Both numbers are back where the annotation puts them,
// which is also the pair that makes [END_MARGIN]'s arithmetic come out: 81 + 36 = 117 dp of radius and
// acos(81/117) = 46.2° of half-sweep.
private val BAND = 40.dp

/** The ring's thickness when engaged — enough for an icon and its label side by side. */
private val BAND_OPEN = 74.dp

private fun lerpDp(a: androidx.compose.ui.unit.Dp, b: androidx.compose.ui.unit.Dp, t: Float) =
    a + (b - a) * t

/**
 * Places its content at a point measured **from the box's right edge and vertical centre** — the dial's
 * own frame of reference, since that is where the arc's centre sits.
 *
 * ## The bug this exists to not have
 *
 * It used to report the *placeable's* size as its own (`layout(placeable.width, placeable.height)`) and
 * then offset inside that. The parent `Box` aligns its children `CenterEnd`, so every entry was first
 * moved to the box's right edge **by its own size** and only then offset — putting an element of width
 * `w` and height `h` at `boxRight − w + x`, `centreY − h/2 + y` instead of at `boxRight + x`, `centreY + y`.
 *
 * That is why the icons kept landing left of the band they are supposed to sit in, and why nudging the
 * geometry could never fix it: the error was **each element's own size**, so every entry was wrong by a
 * different amount and the labels were wrong by however long their text happened to be. Measured on a
 * screencap: the 22 dp resting icon sat 39 px inside the band's centre line, exactly its own width, and
 * the 34 dp engaged icon sat 58 px in, exactly *its* own width.
 *
 * So the node now fills the box and places its content absolutely within it. The offsets then mean what
 * they say whatever the parent's alignment is, and whatever size the content turns out to be.
 *
 * The measurement is deliberately unconstrained in width: a label constrained to the box's width would
 * wrap or ellipsise to nothing. Content is allowed to land outside the box — nothing here clips, and the
 * selected label is deliberately further left than the box is wide.
 */
private fun Modifier.offsetDp(
    x: androidx.compose.ui.unit.Dp,
    y: androidx.compose.ui.unit.Dp,
    /**
     * When true, `x` is the content's **right** edge rather than its centre.
     *
     * Labels grow leftward out of a dial that lives on the right edge, so anchoring them by their right
     * edge keeps their distance from the icon fixed regardless of how long the word is. Icons are centred
     * (the default) because their position *is* the point on the arc.
     */
    anchorRight: Boolean = false,
) = this.then(
    Modifier.layout { measurable, constraints ->
        val placeable = measurable.measure(constraints.copy(minWidth = 0, maxWidth = Int.MAX_VALUE))
        // Fills the box, so the origin below is the box's own edge rather than wherever the parent's
        // alignment has already pushed this node.
        // Bounded in both axes by construction — the dial's own box is `fillMaxHeight().width(DRAW_W)`.
        // Falling back to the placeable's size rather than asserting, because an unbounded parent would
        // otherwise turn a misplaced label into a crash, and this is a decoration.
        val w = if (constraints.hasBoundedWidth) constraints.maxWidth else placeable.width
        val h = if (constraints.hasBoundedHeight) constraints.maxHeight else placeable.height
        layout(w, h) {
            val originX = w      // the box's right edge
            val originY = h / 2  // its vertical centre — the arc's centre line
            val dx = if (anchorRight) placeable.width else placeable.width / 2
            // `place`, not `placeRelative`: these positions are tied to a physical screen edge the dial
            // is drawn against, so mirroring them for RTL would put the content where the dial is not.
            placeable.place(
                originX + x.roundToPx() - dx,
                originY + y.roundToPx() - placeable.height / 2,
            )
        }
    }
)
