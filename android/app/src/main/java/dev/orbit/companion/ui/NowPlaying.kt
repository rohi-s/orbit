package dev.orbit.companion.ui

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.LocalIndication
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.withFrameNanos
import androidx.compose.runtime.FloatState
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.scale
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.layout
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.runtime.mutableLongStateOf

/*
 * ## Why the ±5s glyphs get no translation, measured rather than assumed
 *
 * [OrbitIcons.Back5] and [OrbitIcons.Forward5] are the one pair in the set whose ink is not centred in
 * its own box, and the arithmetic is in that icon's note: the arc is a 275.2° sweep centred on (10,10)
 * with r 6.6, so on its own it is exactly centred, and the arrowhead then adds ink up to y = 1.6, which
 * with the 0.8 stroke halo reaches 0.8 against 17.4 at the bottom. Ink box centre 9.1 against a viewport
 * centre of 10, and Compose positions an `ImageVector` by its viewport — so on paper the mark is drawn
 * 0.9/20 of its height too high, which at the 19dp glyph Home draws is 0.855dp, or 1.5px on this device.
 *
 * On paper. Applying that 0.9/20 as a downward offset was built and screenshotted, and it made things
 * worse. Measured off the render at 411dp/720px, taking the play/pause disc's centre as the reference
 * (it is a perfect circle butted against these buttons in the same row, so the row's centre line is
 * exact) and deriving the arc's own centre from its ink extremes within each button:
 *
 * ```
 *                          arc radius   ring centre    ink-box centre
 *                                       vs button      vs button
 *   no offset                12.00px      +1.0px         -0.5px
 *   offset 0.9/20 down       12.00px      +2.0px         +0.5px
 * ```
 *
 * Two things the arithmetic did not predict. The ink-box error renders as 0.5px, not 1.5px, because a
 * 19dp icon rasterises into a 33px box for a 20-unit viewport and the arrowhead's tip antialiases below
 * the threshold. And the *ring* — the form the eye actually locks onto, and the thing the report was
 * about ("based on the circular icon used") — already sits 1px below the button's centre from raster
 * parity alone. So the offset moved the ring from 1px low to 2px low to buy a half-pixel on a bounding
 * box, which is the wrong trade: it degraded the dominant form to improve a measure of the mark's tab.
 *
 * The correction is therefore zero, and deliberately zero rather than forgotten. At these sizes the whole
 * asymmetry is one pixel of translation and the display cannot resolve its sign; the number to use if
 * these are ever drawn much larger (0.9/20 of the glyph, ink-box centring, with the ring's parity checked
 * against it) is written down above so it does not have to be re-derived. The defect the report was
 * actually about was the digit, and that one measured +2.3dp — see [SkipButton].
 */

/**
 * The big now-playing card — the Media tab's lead — and the source picker and transport buttons it
 * shares with Home.
 *
 * ## What is real on this card
 *
 * All of it, or it is not drawn. Previous and next are MPRIS `Next`/`Previous` on the source the card is
 * pointed at; ±5s is an absolute `SetPosition` computed against the extrapolated playhead (the wire has
 * no relative seek — see [LaptopMediaControls.skip]); the bar is draggable exactly when the source said
 * `CanSeek` *and* gave a length to seek within. A control the source cannot perform is drawn dim and is
 * not clickable, rather than removed: `CanGoNext` flickers on some sources as a page or a playlist
 * changes under them, and a transport row whose buttons appear and disappear moves the play button out
 * from under the thumb that was aiming at it. Measured on this laptop: Firefox playing a YouTube video
 * reports `can: pause seek` and nothing else, so previous and next are dim here and always have been.
 *
 * The one capability that is *hidden* rather than dimmed is the playhead itself, and that is a different
 * case: a progress bar with no duration has no proportion to draw, so there is no dim version of it to
 * show. It is absent, and the position figure alone stays.
 *
 * ## No album art, and no invented one
 *
 * `deskmedia` carries no art field — not a gap in the parse, there is nothing on the wire. So the tile
 * is a marked placeholder: the set's own note glyph inside a **dashed** outline, at the size real art
 * would be. Dashed rather than solid because at 76dp a solid outline reads as a frame around a picture
 * that failed to load, and a dashed one reads as a space deliberately left. The card carries its weight
 * from the title, the bar and the transport row instead, which is where a person actually looks.
 *
 * ## Nothing here animates a number
 *
 * `Motion.kt`'s rule, applied: the bar and the two clock figures are the same fact in two forms, and
 * tweening the bar would put them in visible disagreement for 200 ms out of every second. Only the press
 * scales and the focus tint animate, both over [OrbitMotion.TAP]/[OrbitMotion.MORPH].
 */
@Composable
internal fun NowPlayingCard(
    now: LaptopMedia.NowPlaying,
    controls: LaptopMediaControls,
    modifier: Modifier = Modifier,
) {
    val c = Orbit.colors
    Column(
        modifier
            .fillMaxWidth()
            .background(c.card, RoundedCornerShape(Orbit.radii.heroLarge))
            .padding(18.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Row(verticalAlignment = Alignment.Top) {
            // The landing spot for the cover that flies here from Home — see `ArtFlight.kt`.
            ArtTile(76.dp, now.art, Modifier.artFlightTarget())
            Column(
                Modifier
                    .weight(1f)
                    .padding(start = 14.dp, top = 2.dp),
                verticalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Text(
                    now.title,
                    fontSize = 17.sp,
                    fontWeight = FontWeight.Bold,
                    color = c.fg,
                    lineHeight = 21.sp,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                now.source?.let {
                    Text(it, style = Orbit.type.metricSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                // The source's name, because "playing on the laptop" does not say *what* is playing it,
                // and with two sources on the bus that is the fact the user needs before they touch a
                // button. Absent rather than guessed on the session path, where it is already inside the
                // line above.
                now.appName?.let {
                    Text(
                        it,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                        color = c.accentText,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier
                            .background(c.accentSoft, RoundedCornerShape(Orbit.radii.pill))
                            .padding(horizontal = 9.dp, vertical = 4.dp),
                    )
                }
            }
        }

        Playhead(now, controls)

        // Centred with fixed spacing, not spread across the card.
        //
        // `SpaceEvenly` is right at 411dp and wrong the moment the card is wider: in landscape the card is
        // over 1300px and the five controls ended up ~230px apart, which reads as five unrelated buttons
        // rather than one transport. A transport is a *group* — the spacing between its members should not
        // depend on how much room the container happens to have.
        //
        // 18dp between neighbours keeps the 44dp targets clear of each other while leaving the pair either
        // side of play close enough to be understood as belonging to it.
        Row(
            Modifier.fillMaxWidth().padding(top = 2.dp),
            horizontalArrangement = Arrangement.spacedBy(18.dp, Alignment.CenterHorizontally),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            StepButton(OrbitIcons.Previous, "Previous", now.canPrev, 44.dp, 17.dp) {
                controls.previous()
            }
            SkipButton(forward = false, enabled = now.canSeek, button = 48.dp, glyph = 21.dp) {
                controls.skip(forward = false)
            }
            PlayPauseButton(
                playing = now.playing,
                // A source that says it cannot pause can still be *started*, so only the pausing
                // direction is gated. MPRIS also reports `CanPlay` and it is deliberately not used:
                // `OrbitDeskMedia` always advertises ACTION_PLAY on the session, so honouring `CanPlay`
                // on the wire path only would make the same button live on one path and dead on the
                // other for the same source. Assumed, not measured — no player seen here has reported
                // CanPlay false.
                enabled = !now.playing || now.canPause,
                button = 62.dp,
                glyph = 24.dp,
            ) { controls.playPause() }
            SkipButton(forward = true, enabled = now.canSeek, button = 48.dp, glyph = 21.dp) {
                controls.skip(forward = true)
            }
            StepButton(OrbitIcons.Next, "Next", now.canNext, 44.dp, 17.dp) {
                controls.next()
            }
        }
    }
}

/**
 * The album-art space — real art when there is any, marked as empty when there is not.
 *
 * The header here used to say there was no art field on the wire, which stopped being true when the
 * browser extension began publishing per-tab artwork (MPRIS supplies some too, occasionally). The body
 * comment below already described the current behaviour; only this paragraph was stale.
 *
 * `internal`, because the compact card on Home draws the same tile at a smaller size. It used to draw
 * its own hardcoded placeholder, carrying its own copy of the same out-of-date claim, which is why the
 * artwork appeared on the large card and not the small one — the same fact written twice, and only one
 * copy corrected.
 */
@Composable
internal fun ArtTile(side: Dp, url: String?, modifier: Modifier = Modifier) {
    val c = Orbit.colors
    val radius = if (side >= 60.dp) 16.dp else 11.dp
    // Real art when there is any, the marked placeholder when there is not.
    //
    // The placeholder is not a fallback for a *failed* load — it is what "nothing on the wire" looks like,
    // and for a long time that was the only case. The header above still described that as permanent; the
    // browser extension changed it by publishing per-tab artwork, and MPRIS occasionally supplies some too.
    //
    // A failed fetch also lands here, and that is deliberate: from the card's point of view "no art" and
    // "art that would not load" are the same fact, and a broken-image state would be a third appearance for
    // no benefit.
    val art = rememberArt(url)
    Box(
        modifier
            .size(side)
            .background(c.artBg, RoundedCornerShape(radius))
            .then(
                if (art == null) {
                    Modifier.drawBehind {
                        drawRoundRect(
                            color = c.artLine,
                            cornerRadius = CornerRadius(radius.toPx()),
                            style = Stroke(
                                width = 1.dp.toPx(),
                                // 4-on-4-off at 1dp: fine enough to read as a dashed edge at 76dp and
                                // coarse enough not to alias into a solid line on this device's density.
                                pathEffect = PathEffect.dashPathEffect(
                                    floatArrayOf(4.dp.toPx(), 4.dp.toPx()), 0f,
                                ),
                            ),
                        )
                    }
                } else {
                    Modifier
                }
            ),
        contentAlignment = Alignment.Center,
    ) {
        if (art != null) {
            Image(
                bitmap = art,
                contentDescription = null,
                // Crop, not fit: covers are square-ish but thumbnails are not — YouTube's are 16:9, and
                // letterboxing one inside a rounded square looks like a mistake rather than a choice.
                contentScale = ContentScale.Crop,
                modifier = Modifier.size(side).clip(RoundedCornerShape(radius)),
            )
        } else {
            Icon(OrbitIcons.Note, null, Modifier.size(side * 0.34f), tint = c.dim)
        }
    }
}

/**
 * The bar and the two figures, and the drag that seeks.
 *
 * One gesture handler for both tap and drag rather than a tap detector plus a drag detector: a tap is a
 * press and a release with no movement between them, so treating every press as the start of a drag and
 * committing on release covers both with one path and no slop threshold to cross. A slop threshold is
 * exactly what makes a bar feel unresponsive to a single tap.
 *
 * The dragged position is held locally until release, for the reason the volume slider holds its own: the
 * laptop republishes its state after every op, and a bar that waited for that round trip would jump
 * backwards under the thumb. After release the optimistic position covers the gap — see
 * [DeskPlayers.optimisticPositionMs] and `OrbitDeskMedia.applyOptimisticPosition`, one per command path.
 */
@Composable
private fun Playhead(now: LaptopMedia.NowPlaying, controls: LaptopMediaControls) {
    val c = Orbit.colors
    val duration = now.durationMs
    var dragFraction by remember { mutableStateOf<Float?>(null) }

    // A source with no length has no proportion to draw. The position still ticks, so the figure stays
    // and the bar does not appear — a full-width bar with nothing behind it would claim the laptop had
    // told us something it had not.
    if (duration <= 0) {
        Text(
            "${clock(now.positionMs)} · the source reports no length, so there is nothing to seek within",
            style = Orbit.type.metricSmall,
            maxLines = 2,
        )
        return
    }

    // Read in the draw and layout phases only (the fill's `drawBehind`, the thumb's `offsetFraction`), so
    // the glide invalidates two small nodes per frame and never recomposes the card.
    val glide = rememberGlidingFraction(now.positionMs, duration, now.playing)
    val fraction = { dragFraction ?: glide.floatValue }
    val seekable = now.canSeek

    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Box(
            Modifier
                .fillMaxWidth()
                // 26dp of touch height around a 4dp bar. The bar is the smallest thing on the card and
                // a 4dp target is unhittable; the extra height is transparent.
                .height(26.dp)
                .then(
                    if (!seekable) Modifier else Modifier.pointerInput(duration, now.playerId) {
                        awaitEachGesture {
                            val down = awaitFirstDown(requireUnconsumed = false)
                            val width = size.width.toFloat().coerceAtLeast(1f)
                            var x = down.position.x
                            dragFraction = (x / width).coerceIn(0f, 1f)
                            while (true) {
                                val event = awaitPointerEvent()
                                val change = event.changes.firstOrNull { it.id == down.id } ?: break
                                if (!change.pressed) break
                                x = change.position.x
                                dragFraction = (x / width).coerceIn(0f, 1f)
                                // Consumed so the Media tab's vertical scroll and the shell's pager do
                                // not also act on a gesture that is clearly aimed at the bar.
                                change.consume()
                            }
                            val target = ((x / width).coerceIn(0f, 1f) * duration).toLong()
                            controls.seekTo(target)
                            dragFraction = null
                        }
                    }
                ),
            contentAlignment = Alignment.CenterStart,
        ) {
            Box(
                Modifier
                    .fillMaxWidth()
                    .height(4.dp)
                    .background(c.track, RoundedCornerShape(Orbit.radii.pill))
                    // Glides between the one-second ticks; the figures below still step. See
                    // [rememberGlidingFraction] for why the bar is the exception to `Motion.kt`'s rule.
                    .drawBehind { drawFill(c.accent, fraction()) },
            )
            if (seekable) {
                // The grab handle, drawn only when there is something to grab. It sits *on* the fill
                // edge, so it is offset by the fraction of the remaining width — done in the layout
                // phase via the lambda form, which is also what keeps a drag from recomposing the card.
                Box(
                    Modifier
                        .offsetFraction(fraction)
                        .size(12.dp)
                        .background(c.accent, RoundedCornerShape(Orbit.radii.pill)),
                )
            }
        }
        Row(Modifier.fillMaxWidth()) {
            Text(clock(now.positionMs), style = Orbit.type.metricSmall)
            Text(
                clock(duration),
                style = Orbit.type.metricSmall,
                textAlign = TextAlign.End,
                modifier = Modifier.weight(1f),
            )
        }
    }
}

/**
 * The playhead as a fraction of the track, gliding between the one-second position ticks.
 *
 * ## Why the bar glides when `Motion.kt` says the playhead must not animate
 *
 * The rule is about **values that are read**, and it still holds for the figures: `2:31` steps to `2:32`
 * and is never tweened. The bar was held to the same rule on the argument that a tweened bar and a
 * stepped clock would disagree. The user chose on 2026-09-25 to relax it for the bar alone, and the
 * argument turns out to point the other way: the clock is *floored* to the second, so a bar that jumps
 * once a second is the one that is wrong for most of each second, and a gliding bar is simply where the
 * track actually is.
 *
 * It is extrapolation, not a tween: position + time since the snapshot, at 1×, never more than
 * [GLIDE_CAP_MS] ahead of the last tick, so a stalled feed stops the bar rather than letting it run
 * on. Paused, unknown length, or reduced motion, and it is exactly the old stepped value.
 */
@Composable
internal fun rememberGlidingFraction(positionMs: Long, durationMs: Long, playing: Boolean): FloatState {
    val glide = remember { mutableFloatStateOf(0f) }
    val still = reducedMotion()
    LaunchedEffect(positionMs, durationMs, playing, still) {
        fun at(ms: Long) = if (durationMs > 0) (ms.toFloat() / durationMs).coerceIn(0f, 1f) else 0f
        glide.floatValue = at(positionMs)
        if (!playing || still || durationMs <= 0) return@LaunchedEffect
        val start = withFrameNanos { it }
        while (true) {
            val t = withFrameNanos { it }
            val ahead = ((t - start) / 1_000_000).coerceAtMost(GLIDE_CAP_MS)
            glide.floatValue = at(positionMs + ahead)
        }
    }
    return glide
}

/** A tick is due every 1000 ms; a little slack so one late tick does not make the bar hesitate. */
private const val GLIDE_CAP_MS = 1_250L

/** The accent fill of a track, as a pill from the start edge. */
internal fun androidx.compose.ui.graphics.drawscope.DrawScope.drawFill(color: Color, fraction: Float) {
    val w = size.width * fraction.coerceIn(0f, 1f)
    if (w <= 0f) return
    drawRoundRect(
        color,
        size = androidx.compose.ui.geometry.Size(w, size.height),
        cornerRadius = CornerRadius(size.height / 2f),
    )
}

/**
 * Place a thumb at [fraction] of the track, inset so its own width stays inside the ends.
 *
 * A deferred `offset`, so dragging invalidates layout and not composition: the same reason the nav pill's
 * position is read in the layout phase (`Shell.kt`). Without it a drag recomposes the whole card sixty
 * times a second to move one dot.
 *
 * Still `internal` and still used, but no longer by `Home.kt`: the volume bars all moved to
 * [OrbitTrack], which has no thumb to place. What is left is the **playhead**, which keeps one on
 * purpose — a seek bar's thumb is a position readout, not a grab handle, and removing it would take
 * away the one thing that says where in the track you are.
 */
internal fun Modifier.offsetFraction(fraction: () -> Float): Modifier =
    this.then(
        Modifier.layout { measurable, constraints ->
            val placeable = measurable.measure(constraints)
            val travel = (constraints.maxWidth - placeable.width).coerceAtLeast(0)
            layout(placeable.width, placeable.height) {
                placeable.place((travel * fraction().coerceIn(0f, 1f)).toInt(), 0)
            }
        }
    )

/**
 * ±5s. The arc is the icon and the "5" is real text on top of it, which is how the design draws it — an
 * `ImageVector` cannot carry a glyph, and rendering the digit as an outline would make it the one number
 * on the screen that does not scale with the user's font size.
 *
 * ## The centring bug, and the number that proves it fixed
 *
 * The digit was placed with `Modifier.padding(top = 5.dp)`, and padding makes the *padded* element the
 * thing a centred box centres — so the digit itself ended up well below the middle of a ring whose usable
 * inner radius is only 9.7px at this glyph size. Measured on the device, against the arc's own centre
 * derived from its ink extremes in the same screenshot:
 *
 * ```
 *   digit centre - ring centre     with padding(top = 5.dp)   +4.0px  (+2.3dp)
 *                                  with no padding            -1.0px  (-0.6dp)
 * ```
 *
 * +4.0px is 41% of the ring's inner radius, and it was low enough that the digit's ink *merged with the
 * ring's bottom stroke* — the measurement could not separate them, finding two runs of ink down the
 * glyph's centre column where a centred digit gives three. That is the report.
 *
 * The fix is to stack the digit on the icon with no padding at all, which puts it on the arc's own
 * centre, and Roboto obliges: a single line's box is almost exactly optically centred, because its
 * ascent of 0.927em and descent of 0.244em straddle a 0.711em cap height and leave the ink centre
 * 0.014em above the box centre — 0.1dp at 7sp, below the pixel grid. The residual -1.0px is one pixel of
 * rasterisation at 1.75x, and 1px is the smallest correction this display can express.
 */
@Composable
internal fun SkipButton(
    forward: Boolean,
    enabled: Boolean,
    button: Dp,
    glyph: Dp,
    onClick: () -> Unit,
) {
    val c = Orbit.colors
    TransportSlot(button, enabled, onClick) { pressScale ->
        Box(
            // No translation. The arrowhead does make this mark's ink box top-heavy, and correcting it
            // was measured to move the ring further off centre than it fixed — see the note above the
            // file's first declaration for the two screenshots that decided it.
            Modifier.scale(pressScale),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                if (forward) OrbitIcons.Forward5 else OrbitIcons.Back5,
                if (forward) "Forward 5 seconds" else "Back 5 seconds",
                Modifier.size(glyph),
                tint = c.fg.copy(alpha = if (enabled) 1f else DISABLED_ALPHA),
            )
            Text(
                "5",
                // No padding of any kind, which is the whole fix — see this function's note. 7sp at a
                // 19dp glyph was the design's ratio, kept proportional so the digit does not outgrow the
                // ring on the larger button.
                fontSize = (glyph.value * 7f / 19f).sp,
                color = c.fg.copy(alpha = if (enabled) 1f else DISABLED_ALPHA),
            )
        }
    }
}

/**
 * Play/pause, with the press acknowledged.
 *
 * The glyph swap itself is *not* animated. A play triangle and a pause bar are different shapes, and
 * every way of tweening between them (crossfade, rotate, scale) makes the button briefly show neither
 * state — on a control whose whole job is to tell you which one you are in. The press scale is the
 * feedback; the icon changes on the frame the state does.
 */
@Composable
internal fun PlayPauseButton(
    playing: Boolean,
    enabled: Boolean,
    button: Dp,
    glyph: Dp,
    onClick: () -> Unit,
) {
    val c = Orbit.colors
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.9f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "playpause-press",
    )
    Box(
        Modifier
            .scale(press)
            .size(button)
            .background(
                // Dimmed ground rather than a dimmed glyph on a full-strength ground: this is the one
                // filled button in the row, and its fill is what makes it read as the primary control.
                if (enabled) c.accent else c.accent.copy(alpha = 0.3f),
                RoundedCornerShape(Orbit.radii.pill),
            )
            .clickable(
                interactionSource = interactions,
                indication = LocalIndication.current,
                enabled = enabled,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            if (playing) OrbitIcons.Pause else OrbitIcons.Play,
            if (playing) "Pause" else "Play",
            Modifier.size(glyph),
            tint = Color.White,
        )
    }
}

/** Previous and next. Dim and unclickable when the source says it cannot — see [NowPlayingCard]. */
@Composable
internal fun StepButton(
    icon: ImageVector,
    label: String,
    enabled: Boolean,
    button: Dp,
    glyph: Dp,
    onClick: () -> Unit,
) {
    val c = Orbit.colors
    TransportSlot(button, enabled, onClick) { pressScale ->
        Icon(
            icon,
            label,
            Modifier.size(glyph).scale(pressScale),
            tint = c.fg.copy(alpha = if (enabled) 1f else DISABLED_ALPHA),
        )
    }
}

/**
 * The shared body of an unfilled transport button: the hit area, the press scale, and the disabled state.
 *
 * `clickable(enabled = false)` rather than simply not attaching a click: it is what puts `Disabled` into
 * the node's semantics, so TalkBack says "dimmed" instead of announcing a button that does nothing when
 * pressed.
 */
@Composable
private fun TransportSlot(
    button: Dp,
    enabled: Boolean,
    onClick: () -> Unit,
    content: @Composable (pressScale: Float) -> Unit,
) {
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.88f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "transport-press",
    )
    Box(
        Modifier
            .size(button)
            .clickable(
                interactionSource = interactions,
                indication = LocalIndication.current,
                enabled = enabled,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        content(press)
    }
}

/**
 * How far a control is dimmed when the source cannot perform it.
 *
 * 0.34 rather than Material's 0.38: these glyphs are 1.6-stroke line art on a card ground, and at 0.38
 * the disabled next button was still reading as pressable against `Orbit.colors.card` on the dark
 * palette. Checked on the device against the enabled pair beside it.
 */
private const val DISABLED_ALPHA = 0.34f

/**
 * One row's worth of the source picker, already turned into strings.
 *
 * Built by the caller rather than read from [DeskPlayers.Player] inside the row, and that is not
 * indirection for its own sake — it is what makes the row's clock tick. Compose skips a composable whose
 * parameters are unchanged, and a `Player` is only *replaced* when a wire packet arrives; the laptop
 * sends one on change, so a source playing steadily sends none at all. A row handed the same `Player`
 * was therefore skipped on every one-second tick and its clock froze at whatever the last packet said.
 * Measured on the device with two sources playing: the row read 24:20 while the card above it, whose
 * snapshot is rebuilt on the tick, read 24:31 — eleven seconds apart, on the same screen, about the same
 * source. Passing a formatted [clock] in means the parameter changes when the second does, so the row
 * recomposes for the same reason the card does.
 *
 * Threading a tick counter down instead was tried first and did not work: it made [SourcePicker]
 * recompose and [SourceRow] still skip, because the counter stopped at the parent.
 */
internal data class SourceLine(
    val id: String,
    /** The source's own MPRIS `Identity`, verbatim. */
    val name: String,
    val nowPlaying: String,
    /** MPRIS's own word, lower-cased. */
    val status: String,
    val playing: Boolean,
    /** `24:20 / 30:00`, or null when the source reports no length. */
    val clock: String?,
    /** This player's own level, 0..1, or null when it does not report one. */
    val volume: Float? = null,
)

/**
 * Format the sources for the picker. Call from composition, so the clocks are re-read on every tick.
 *
 * Stopped sources are dropped: [DeskPlayers.pick] refuses to put one on the card, so a row for one would
 * be a row whose tap did nothing visible.
 */
internal fun sourceLines(sources: List<DeskPlayers.Player>): List<SourceLine> =
    sources.filterNot { it.stopped }.map { p ->
        SourceLine(
            id = p.id,
            name = p.identity,
            nowPlaying = p.title ?: "nothing loaded",
            status = p.status.lowercase().ifBlank { "unknown" },
            playing = p.playing,
            clock = if (p.durationMs > 0) {
                "${clock(p.livePositionMs())} / ${clock(p.durationMs)}"
            } else {
                null
            },
            volume = p.volume?.toFloat(),
        )
    }

/**
 * The sources, when there is a choice to make — and one source's volume, when there is not.
 *
 * ## Why the *list* appears at two and not at one
 *
 * A list of one is a list that looks broken — it asks the user to choose between a single option, and it
 * pushes the search field down a row to do it. With one source the big card *is* the choice, so the
 * chooser collapses away.
 *
 * ## Why something is still drawn at one
 *
 * *"also if single player is there, there is no media player volume bar."*
 *
 * The sentence above — *"the list collapses away entirely and nothing is lost"* — was true when a row
 * offered only **selection**. It stopped being true the moment the row also carried the source's own
 * volume, because that is not a choice between alternatives; it is the only place that level can be
 * reached. Collapsing the list took the control away with it, and the single-player case is the common
 * one.
 *
 * So at one source the chooser is gone and the volume bar stays: no heading, no tap, no selection
 * outline, just the bar. Nothing is offered that would be a lie — there is nothing to choose.
 *
 * ## Why the rows are not labelled by kind
 *
 * Each row says its own name — "Mozilla Firefox", "VLC media player" — and the heading says what tapping
 * does, not what the things are. That is deliberate: MPRIS today gives one player per *application*
 * (measured: a second YouTube tab in Firefox produced no second player, because Firefox publishes one
 * instance per browser process), and the WebExtension already on this project's plan would add per-tab
 * sources to the same list. A heading that said "apps" would have to be rewritten then; one that says
 * what the tap does will not, and neither will these rows.
 */
@Composable
internal fun SourcePicker(
    lines: List<SourceLine>,
    /** The source the card is actually showing, so the highlight cannot disagree with the card. */
    shownId: String?,
    onFocus: (String) -> Unit,
) {
    if (lines.isEmpty()) return

    // One source: its volume, and nothing else. Drawn without the row's card, border or click target,
    // because every one of those says "there is something to pick here" and there is not.
    if (lines.size == 1) {
        val only = lines[0]
        // Still conditional on the source reporting a level. An absent one means the player has no
        // volume of its own, and a bar would invent one — the same rule the rows follow.
        only.volume?.let { level ->
            PlayerVolume(level) { DeskPlayers.setPlayerVolume(only.id, it) }
        }
        return
    }

    // Order fixed on first sight, not re-derived from what is playing. See [rememberFirstSeenOrder].
    val ordered = rememberFirstSeenOrder(lines)

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(
            "TAP TO CONTROL A DIFFERENT SOURCE",
            style = Orbit.type.section,
            modifier = Modifier.padding(start = 4.dp),
        )
        for (line in ordered) SourceRow(line, line.id == shownId) { onFocus(line.id) }
    }
}

/**
 * The sources in the order they were **first seen**, and thereafter never again.
 *
 * *"the list of source playing kind of shuffles themselves based on teh playing media. but i want to
 * keep their position fixed once they are in the list."*
 *
 * The daemon's order is derived from playback state, which is exactly the thing that changes while you
 * are looking at the list — so pausing Firefox moved it under your thumb and the next tap hit VLC. A
 * list in a poor order is better than a list that moves, because a poor order can still be learned.
 *
 * Held here rather than fixed in the daemon on purpose: the daemon's order is *correct* for what it is
 * for — it answers "which player should the card show", and `DeskPlayers.pick` needs that. This is a
 * presentation concern, and only this list has it.
 *
 * **An id that leaves keeps its slot.** A source that stops and comes back — a browser reopened, a
 * player restarted — returns to where it was rather than to the end, which is the same promise stated
 * for the case that is easier to notice. Nothing is ever evicted; the map is bounded by the number of
 * distinct players seen in one session, which is single digits.
 *
 * Anything somehow unseen sorts last rather than first: appending an unknown is a smaller surprise than
 * displacing everything the user has already learned the position of.
 */
@Composable
private fun rememberFirstSeenOrder(lines: List<SourceLine>): List<SourceLine> {
    val order = remember { mutableMapOf<String, Int>() }
    // Assigned in the incoming order, so the very first frame — when every id is new — keeps whatever
    // order the daemon gave, and only later arrivals are appended.
    for (line in lines) order.getOrPut(line.id) { order.size }
    return lines.sortedBy { order[it.id] ?: Int.MAX_VALUE }
}

@Composable
private fun SourceRow(line: SourceLine, focused: Boolean, onTap: () -> Unit) {
    val c = Orbit.colors
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.98f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "source-press",
    )
    // The one thing on this row that animates, and it is a colour rather than a number: the selection
    // moving between two rows is one object changing place, which is the desktop island's language.
    val outline by animateColorAsState(
        targetValue = if (focused) c.accentLine else c.line,
        animationSpec = orbitSpec(OrbitMotion.MORPH, overshoot = false),
        label = "source-outline",
    )
    Column(
        Modifier
            .scale(press)
            .fillMaxWidth()
            .background(
                if (focused) c.accentSoft else c.card,
                RoundedCornerShape(Orbit.radii.tile),
            )
            .border(1.dp, outline, RoundedCornerShape(Orbit.radii.tile))
            .clickable(
                interactionSource = interactions,
                indication = LocalIndication.current,
                onClick = onTap,
            )
            .padding(start = 13.dp, end = 13.dp, top = 10.dp, bottom = 10.dp),
        verticalArrangement = Arrangement.spacedBy(9.dp),
    ) {
        Row(
            Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
        // Green means playing, and it is the same green the laptop's panel uses for "connected" — the
        // semantic colours are shared between the two surfaces on purpose (`Theme.kt`).
        Box(
            Modifier
                .size(7.dp)
                .background(
                    if (line.playing) c.connected else c.dim,
                    RoundedCornerShape(Orbit.radii.pill),
                ),
        )
        Column(
            Modifier.weight(1f).padding(start = 11.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                line.name,
                fontSize = 13.sp,
                fontWeight = FontWeight.Bold,
                color = c.fg,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                line.nowPlaying,
                style = Orbit.type.metricSmall,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Column(horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                line.status,
                fontSize = 11.sp,
                color = if (line.playing) c.okText else c.dim,
                maxLines = 1,
            )
            line.clock?.let { Text(it, style = Orbit.type.metricSmall, maxLines = 1) }
        }
        }
        // This player's own volume, on its own row.
        //
        // Per source rather than one slider for the laptop, because with the browser extension a source is
        // now a *tab*: three tabs are three players, each with its own level — something MPRIS could not
        // express at all, since it publishes one instance per browser process. Drawn only when the source
        // reports a level; an absent one means the player has no volume of its own and a slider would
        // invent one.
        line.volume?.let { level ->
            PlayerVolume(level) { DeskPlayers.setPlayerVolume(line.id, it) }
        }
    }
}

/**
 * One player's volume, as a slim bar.
 *
 * Hand-drawn for the reason recorded on the strip's brightness bar: M3's `Slider` draws an active track, a
 * gap, a bar thumb, another gap, an inactive track and a stop-indicator dot, and those are structural
 * rather than tintable. A plain filled bar is what the rest of this UI looks like.
 *
 * Held locally while dragging and released to the laptop's own report afterwards — the same pattern the
 * master slider and the playhead use, because a bar that waited for the round trip jumps backwards under
 * the finger.
 */
@Composable
private fun PlayerVolume(level: Float, onSet: (Float) -> Unit) {
    val c = Orbit.colors
    var local by remember(level) { mutableFloatStateOf(level) }
    var dragging by remember { mutableStateOf(false) }
    val shown = if (dragging) local else level

    Row(verticalAlignment = Alignment.CenterVertically) {
        Icon(OrbitIcons.Speaker, null, Modifier.size(15.dp), tint = c.dim)
        // The shared bar — [OrbitTrack]. This was the fourth copy of the same hand-drawn track, and it
        // is the one that sat two rows from Home's, which is what the user meant by the two pages not
        // matching. Thinner here on purpose: it is one row of a per-source list rather than the page's
        // main control, and the component takes the thickness as a parameter for exactly that.
        //
        // Sent continuously as well as on release, unlike the strip's bars: this op is lossy by design
        // and cheap, and a volume that only moved on release would feel like a text field.
        // Throttled on the same rule as the laptop's own bar, and for the same reason: the drawing
        // follows the finger, the wire does not need to. The release send is unconditional so the
        // level you let go at is the one that sticks.
        var lastSentAt by remember { mutableLongStateOf(0L) }
        OrbitTrack(
            value = shown,
            modifier = Modifier.padding(start = 9.dp).weight(1f),
            thickness = 10.dp,
            touchHeight = 34.dp,
            onChange = { v ->
                dragging = true
                local = v
                val now = System.currentTimeMillis()
                if (now - lastSentAt >= 70L) {
                    lastSentAt = now
                    onSet(v)
                }
            },
            onCommit = { v ->
                dragging = false
                local = v
                lastSentAt = System.currentTimeMillis()
                onSet(v)
            },
        )
    }
}
