package dev.orbit.companion.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.expandHorizontally
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkHorizontally
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.LocalIndication
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.absoluteOffset
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.companion.OrbitBus
import kotlinx.coroutines.delay

/**
 * Media — say what you want to hear, and the transport for whatever is already on.
 *
 * The laptop half of this is `daemon/src/plugin/watch.rs` and it is finished: `yt-dlp` searches, so there
 * is no API key, no OAuth, no quota and no account tied to anyone's identity, and the hits are the search
 * page's own video results, which is why promoted slots never appear. This screen is the phone half —
 * [WatchClient] carries the wire details and the reason `sameTab` is never asked for.
 *
 * ## Why what is playing leads, and search follows
 *
 * Because the tab is opened for both reasons and only one of them is a *task*. Searching is something you
 * came here to do and it needs one field; controlling what is already on is something you came here to
 * *see*, and it needs the whole transport — five buttons, a draggable playhead, the times, and the name
 * of the source they belong to. The compact row this used to show could do none of that, and it sat below
 * a search box, so the thing you were most likely to want was the thing furthest down the page.
 *
 * Home keeps the compact form ([MediaCard]) and now leads to this one, which is the split that makes both
 * worth having: a glance and a pause there, the real controls here.
 *
 * State is shared, not duplicated: [rememberLaptopMedia] is the single reader, and its own note explains
 * which half of it comes off the `deskmedia` wire and which half off the `MediaSession`.
 */
@Composable
fun MediaScreen(
    /** Bumped by the shell when Home's "Find something" button routed here. Focuses the field. */
    focusRequest: Int,
    onMessage: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val c = Orbit.colors
    val (media, controls) = rememberLaptopMedia()
    val search by WatchClient.search.collectAsState()
    val solo by WatchClient.solo.collectAsState()
    val lastPlay by WatchClient.lastPlay.collectAsState()
    val up by OrbitBus.linkUp.collectAsState()
    val focus = remember { FocusRequester() }

    // `solo` starts null and is the laptop's to know (`watch.rs` initialises it true). Asked for on every
    // fresh link, because a session that has just come up has told us nothing.
    LaunchedEffect(up) { if (up) WatchClient.requestState() }

    // Focus only when Home actually sent us here, never on a plain swipe onto the tab: raising the
    // keyboard because someone's thumb crossed a page boundary would cover the results they came to read.
    // `focusRequest` starts at 0 and the shell only ever increments it, so the initial composition is
    // skipped by construction.
    LaunchedEffect(focusRequest) {
        if (focusRequest > 0) runCatching { focus.requestFocus() }
    }

    // The watchdog. `watch.rs` bounds its own search at 25 s and always replies, so silence past 30
    // means the reply died with the link — and a spinner with no end is the one outcome worse than a
    // failure message.
    LaunchedEffect(search) {
        val running = search as? WatchClient.Search.Running ?: return@LaunchedEffect
        delay(30_000)
        WatchClient.timedOut(running.query, "30s")
    }

    // One line per play, and it is the *laptop's* answer rather than an optimistic assumption. The new-tab
    // fact is stated because it is true and because `sameTabHonoured` is always false today. Taken rather
    // than read, so swiping back onto this tab does not replay the last video's message — see [takePlay].
    LaunchedEffect(lastPlay) {
        val p = WatchClient.takePlay() ?: return@LaunchedEffect
        onMessage(
            when {
                !p.ok -> p.error ?: "The laptop could not open it"
                p.sameTabHonoured -> "Playing — reused the tab Orbit opened last time"
                else -> "Playing on the laptop, in a new browser tab"
            }
        )
    }

    Column(
        modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(
            "PLAYING ON THE LAPTOP",
            style = Orbit.type.section,
            modifier = Modifier.padding(start = 4.dp, top = 4.dp),
        )
        NowPlayingBlock(media, controls)

        // Only when there is a choice. One source and this composes to nothing at all — see
        // [SourcePicker] for why a list of one is worse than no list. The lines are formatted here,
        // in a composition that the one-second tick already reaches, for the reason [SourceLine]'s
        // note measures out.
        SourcePicker(
            lines = sourceLines(media.sources),
            shownId = media.nowPlaying?.playerId,
            onFocus = { DeskPlayers.focus(it) },
        )

        VolumeRow(media, controls)

        Text(
            "SEARCH AND PLAY",
            style = Orbit.type.section,
            modifier = Modifier.padding(start = 4.dp, top = 6.dp),
        )
        SearchField(focus, enabled = up, search = search)

        SoloRow(solo)

        Results(search, onPlay = { WatchClient.play(it.id) })

        Text(
            // The one work-in-progress fact this screen has, said once and in the right place. `watch.rs`
            // accepts a same-tab request and answers honestly that it did not honour it; reusing a tab is
            // a different mechanism in every browser.
            //
            // The behaviour is stated; the apology for a missing feature is not. "Reusing the last one is
            // not implemented" read as an unfinished app rather than as information — someone who wants
            // to know what a tap will do is answered by the first sentence alone.
            "Each result opens in a new browser tab on the laptop.",
            style = Orbit.type.metricSmall,
            color = c.dim,
            modifier = Modifier.padding(horizontal = 4.dp, vertical = 2.dp),
        )
        Box(Modifier.height(12.dp))
    }
}

/**
 * The lead card, or the fact that there is nothing to lead with.
 *
 * The same two-`AnimatedVisibility` shape Home's block uses, and for the same reason its note gives: the
 * two states are wildly different heights, so a crossfade would either clip one or animate three things
 * for one event. Here the difference is larger still — a ~270dp card against a two-line row — which is
 * exactly why the empty state cannot just be an omission: this is the top of the tab, and a hole at the
 * top of a tab reads as a screen that failed to load.
 *
 * The empty state carries no "Find something" button, unlike Home's. The search field is the next thing
 * down the page; a button whose whole job is to scroll you 80dp would be a control that says nothing the
 * layout has not already said.
 */
@Composable
private fun NowPlayingBlock(media: LaptopMedia, controls: LaptopMediaControls) {
    val c = Orbit.colors
    val now = media.nowPlaying

    // The last non-null snapshot, kept so the card still has a title and a playhead to draw during the
    // shrink — by then `media.nowPlaying` is already null and reading it directly would blank every line
    // of the card on the first frame of the exit. Written during composition, and the `!=` guard is what
    // makes that safe: it takes every new value and writes nothing once it matches, so it settles in one
    // extra pass rather than looping. Home's block has the same pair of lines and the measured symptom
    // of getting the key wrong is recorded there.
    var last by remember { mutableStateOf<LaptopMedia.NowPlaying?>(null) }
    if (now != null && now != last) last = now

    AnimatedVisibility(
        visible = now != null,
        enter = expandVertically(orbitSpec(OrbitMotion.EXPAND)) +
            fadeIn(orbitSpec(OrbitMotion.EXPAND, overshoot = false)),
        exit = shrinkVertically(orbitSpec(OrbitMotion.MORPH)) +
            fadeOut(orbitSpec(OrbitMotion.TAP, overshoot = false)),
    ) {
        last?.let { NowPlayingCard(it, controls) }
    }
    AnimatedVisibility(
        visible = now == null,
        enter = expandVertically(orbitSpec(OrbitMotion.EXPAND)) +
            fadeIn(orbitSpec(OrbitMotion.EXPAND, overshoot = false)),
        exit = shrinkVertically(orbitSpec(OrbitMotion.MORPH)) +
            fadeOut(orbitSpec(OrbitMotion.TAP, overshoot = false)),
    ) {
        Row(
            Modifier
                .fillMaxWidth()
                .background(c.card, RoundedCornerShape(Orbit.radii.heroLarge))
                .padding(horizontal = 18.dp, vertical = 16.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(OrbitIcons.Note, null, Modifier.size(20.dp), tint = c.dim)
            Column(
                Modifier.weight(1f).padding(start = 14.dp),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text("Nothing playing on the laptop", fontSize = 14.sp, color = c.fg, maxLines = 1)
                Text(
                    // Two different absences, and which one it is changes what the user should do next.
                    if (media.needsNotificationAccess && media.sources.isEmpty()) {
                        "the laptop has not reported any players, and notification access is missing too"
                    } else {
                        "no MPRIS player is running — search below and it will appear here"
                    },
                    style = Orbit.type.metricSmall,
                    maxLines = 2,
                )
            }
        }
    }
}

/**
 * The field, and the button that undoes a search.
 *
 * `BasicTextField` rather than `OutlinedTextField`: Material's text fields carry a 56dp minimum height, a
 * floating label and their own container colours, none of which match a design whose every other input is
 * a flat rounded row. This is 48dp, the app's own card colour, and one accent cursor.
 *
 * ## What "clear" clears
 *
 * The results, not just the text. Emptying the box while five stale hits stayed on screen would leave the
 * tab in a state it can reach no other way — a query that is not there and results that are — and that
 * reads as the button having half worked. So the tap resets [WatchClient]'s search state to `Idle` as
 * well, which is the state the tab was in before anything was typed, and `Results`' own shrink animation
 * carries the list away.
 *
 * ## Clear does not move the keyboard, in either direction
 *
 * Someone clearing a query is usually about to type a different one, so dropping focus would cost them a
 * tap. But `Modifier.clickable` takes focus when it is pressed, which would have dropped it anyway — so
 * focus is re-requested explicitly, and **only if the field had it**. Re-requesting unconditionally would
 * raise the keyboard for someone who had already dismissed it and come back to tidy the screen, which is
 * the opposite of the tap they made.
 *
 * The button only exists once there is something to clear. An always-present × on an empty field is a
 * control that does nothing, which is the same fault as an enabled transport button for a capability the
 * source does not have.
 */
@Composable
private fun SearchField(
    focus: FocusRequester,
    enabled: Boolean,
    /** Read only to decide whether there is a result on screen left to clear. */
    search: WatchClient.Search,
) {
    val c = Orbit.colors
    var text by remember { mutableStateOf("") }
    var focused by remember { mutableStateOf(false) }
    val submit = { if (text.isNotBlank()) WatchClient.query(text) else false }

    Row(
        Modifier
            .fillMaxWidth()
            .height(48.dp)
            .background(c.card, RoundedCornerShape(Orbit.radii.pill))
            .padding(start = 16.dp, end = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(OrbitIcons.Search, null, Modifier.size(18.dp), tint = c.dim)
        Box(
            Modifier
                .weight(1f)
                .padding(start = 12.dp, end = 4.dp),
            contentAlignment = Alignment.CenterStart,
        ) {
            if (text.isEmpty()) {
                Text(
                    if (enabled) "Search and play on the laptop" else "The laptop is not connected",
                    style = Orbit.type.metricSmall,
                    maxLines = 1,
                )
            }
            BasicTextField(
                value = text,
                onValueChange = { text = it },
                enabled = enabled,
                singleLine = true,
                textStyle = TextStyle(fontSize = 14.sp, color = c.fg),
                cursorBrush = SolidColor(c.accent),
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                keyboardActions = KeyboardActions(onSearch = { submit() }),
                // Height on the *row*, not here. A `BasicTextField` given a fixed height draws its text
                // at the top of it — measured on the device, the query sat a line above the placeholder
                // it replaced. Letting it wrap its content lets the Box centre it, and the row keeps the
                // 48dp so the field's outline does not change height as you type.
                modifier = Modifier
                    .fillMaxWidth()
                    .onFocusChanged { focused = it.isFocused }
                    .focusRequester(focus),
            )
        }
        // Present when there is either text or a result on screen. The second half matters: after a
        // search the keyboard is usually gone and the box still holds the query, and after `Idle` there
        // is nothing left to undo — so the button's life is exactly the span in which it has an effect.
        ClearButton(
            visible = text.isNotEmpty() || search !is WatchClient.Search.Idle,
            onClick = {
                text = ""
                WatchClient.clearSearch()
                if (focused) runCatching { focus.requestFocus() }
            },
        )
        SearchButton(enabled = enabled && text.isNotBlank(), onClick = { submit() })
    }
}

/**
 * The ×.
 *
 * Appears and disappears by width rather than by presence, so the field's other two children do not slide
 * sideways under a thumb that is aiming at one of them. 32dp against the platform's 48dp minimum is a
 * deliberate exception and the only one in this file: it lives inside a 48dp row whose full height is
 * hittable, and a 48dp target here would have pushed the accent button off the end of the pill.
 */
@Composable
private fun ClearButton(visible: Boolean, onClick: () -> Unit) {
    val c = Orbit.colors
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.86f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "clear-press",
    )
    AnimatedVisibility(
        visible = visible,
        enter = expandHorizontally(orbitSpec(OrbitMotion.TAP)) +
            fadeIn(orbitSpec(OrbitMotion.TAP, overshoot = false)),
        exit = shrinkHorizontally(orbitSpec(OrbitMotion.TAP)) +
            fadeOut(orbitSpec(OrbitMotion.TAP, overshoot = false)),
    ) {
        Box(
            Modifier
                .scale(press)
                .size(32.dp)
                .clickable(
                    interactionSource = interactions,
                    indication = LocalIndication.current,
                    onClick = onClick,
                ),
            contentAlignment = Alignment.Center,
        ) {
            Icon(OrbitIcons.Close, "Clear the search", Modifier.size(15.dp), tint = c.dim)
        }
    }
}

@Composable
private fun SearchButton(enabled: Boolean, onClick: () -> Unit) {
    val c = Orbit.colors
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.9f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "search-press",
    )
    Box(
        Modifier
            .scale(press)
            .size(38.dp)
            // Dimmed rather than hidden when there is nothing to search for, so the field does not
            // change width as you type the first character.
            .background(
                if (enabled) c.accent else c.accent.copy(alpha = 0.28f),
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
        Icon(OrbitIcons.Chevron, "Search", Modifier.size(16.dp), tint = Color.White)
    }
}

/**
 * One-plays-at-a-time.
 *
 * The daemon calls it `solo` and it means: pause every running MPRIS player before opening the new one.
 * Worth a switch because the alternative — two things playing at once out of the laptop's speakers — is
 * the failure it exists to prevent, and because `watch.rs` makes it best-effort and non-fatal, so the
 * user is the one who decides whether it matters.
 */
@Composable
private fun SoloRow(solo: Boolean?) {
    val c = Orbit.colors
    Row(
        Modifier
            .fillMaxWidth()
            .background(c.card, RoundedCornerShape(Orbit.radii.card))
            .padding(start = 16.dp, end = 10.dp, top = 4.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(1.dp)) {
            Text("One at a time", fontSize = 13.5f.sp, color = c.fg)
            Text(
                // Null is not drawn as "off". The switch would be sitting in a position the laptop never
                // reported, which is the same class of lie as an invented volume level.
                solo?.let { if (it) "pauses anything already playing" else "leaves other players alone" }
                    ?: "the laptop has not said yet",
                style = Orbit.type.metricSmall,
                maxLines = 1,
            )
        }
        Switch(
            checked = solo == true,
            enabled = solo != null,
            onCheckedChange = { WatchClient.setSolo(it) },
            colors = SwitchDefaults.colors(
                checkedThumbColor = Color.White,
                checkedTrackColor = c.accent,
                uncheckedTrackColor = c.track,
                uncheckedBorderColor = c.line,
            ),
        )
    }
}

/**
 * The searching row: the sentence, and something that moves.
 *
 * The sentence was already here, and the complaint it was meant to answer — *"a tap produces silence
 * until results arrive"* — survived it, because a line of static text among other lines of static text
 * is not read as *happening*. Motion is what says "working"; the words say what is being worked on.
 *
 * A sweeping bar rather than a spinner, and its height is fixed: the row must not change size while it
 * runs. Anything that grows or shrinks under a thumb resting on the screen is the flicker loop the
 * desktop popup already learned about the hard way, and a bar at a constant 2 dp cannot cause it.
 */
@Composable
private fun SearchingRow(query: String) {
    val c = Orbit.colors
    Column(
        verticalArrangement = Arrangement.spacedBy(6.dp),
        modifier = Modifier.padding(horizontal = 4.dp, vertical = 6.dp),
    ) {
        Text(
            "Searching the laptop for “$query” — yt-dlp takes a second or two",
            style = Orbit.type.metricSmall,
        )
        // Accumulated per frame rather than driven by an infinite tween, for the reason the status
        // rings recorded: a tween that is restarted or rate-multiplied snaps when it wraps, and a
        // sweep that jumps backwards reads as a stall in the very indicator that exists to deny one.
        var phase by remember { mutableFloatStateOf(0f) }
        LaunchedEffect(Unit) {
            var last = 0L
            while (true) {
                withFrameNanos { now ->
                    if (last != 0L) phase = (phase + (now - last) / 1_100_000_000f) % 1f
                    last = now
                }
            }
        }
        Box(
            Modifier
                .fillMaxWidth()
                .height(2.dp)
                .clip(RoundedCornerShape(Orbit.radii.pill))
                .background(c.track),
        ) {
            // A short segment travelling left to right. `BoxWithConstraints` would give the exact
            // pixel width, but a fraction-based offset needs no measurement pass and this is a 2 dp
            // decoration, not a layout.
            Box(
                Modifier
                    .fillMaxHeight()
                    .fillMaxWidth(0.28f)
                    .absoluteOffset(x = 0.dp)
                    .graphicsLayer {
                        // Travels a full width plus its own length, so it enters and leaves rather
                        // than appearing and vanishing at the edges.
                        translationX = (phase * (size.width / 0.28f + size.width)) - size.width
                    }
                    .clip(RoundedCornerShape(Orbit.radii.pill))
                    .background(c.accent),
            )
        }
    }
}

@Composable
private fun Results(search: WatchClient.Search, onPlay: (WatchClient.Hit) -> Unit) {
    val c = Orbit.colors
    // Not an AnimatedContent between the four states: they are wildly different heights (one line against
    // five rows), and the honest treatment of a *list arriving* is that it grows. The searching row and
    // the failure row are both one line, so the swap between those two is a height change of zero.
    AnimatedVisibility(
        visible = search !is WatchClient.Search.Idle,
        enter = expandVertically(orbitSpec(OrbitMotion.EXPAND)) +
            fadeIn(orbitSpec(OrbitMotion.EXPAND, overshoot = false)),
        exit = shrinkVertically(orbitSpec(OrbitMotion.MORPH)) +
            fadeOut(orbitSpec(OrbitMotion.TAP, overshoot = false)),
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            when (search) {
                is WatchClient.Search.Idle -> Unit
                is WatchClient.Search.Running -> SearchingRow(search.query)
                is WatchClient.Search.Failed -> InlineNotice(
                    visible = true,
                    headline = "Search failed",
                    // The laptop's own sentence. `watch.rs` writes these for a person — "yt-dlp is not
                    // installed on the laptop", "nothing found for “…”" — and re-wording them here would
                    // lose the one that tells you what to install.
                    detail = search.why,
                )
                is WatchClient.Search.Done -> {
                    Text(
                        "TOP ${search.hits.size} FOR “${search.query.uppercase()}”",
                        style = Orbit.type.section,
                        modifier = Modifier.padding(start = 4.dp),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    for (hit in search.hits) ResultRow(hit) { onPlay(hit) }
                    Text(
                        // Stated because it was a requirement and because it is satisfied by the choice
                        // of tool rather than by filtering: yt-dlp reports the search page's video
                        // results, so a promoted slot has no way to appear in this list.
                        "Organic results — yt-dlp reads the search page's own video list, so promoted " +
                            "slots never appear.",
                        style = Orbit.type.metricSmall,
                        color = c.dim,
                        modifier = Modifier.padding(horizontal = 4.dp),
                    )
                }
            }
        }
    }
}

@Composable
private fun ResultRow(hit: WatchClient.Hit, onPlay: () -> Unit) {
    val c = Orbit.colors
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.98f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "result-press",
    )
    Row(
        Modifier
            .scale(press)
            .fillMaxWidth()
            .background(c.card, RoundedCornerShape(Orbit.radii.tile))
            .clickable(
                interactionSource = interactions,
                indication = LocalIndication.current,
                onClick = onPlay,
            )
            .padding(start = 13.dp, end = 8.dp, top = 10.dp, bottom = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                hit.title,
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = c.fg,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                buildString {
                    hit.channel?.let { append(it) }
                    // Null means a live stream — yt-dlp prints NA and the daemon passes the null
                    // through, so "live" is a fact here rather than a fallback for a missing number.
                    if (isNotEmpty()) append(" · ")
                    append(hit.secs?.let { runtime(it) } ?: "live")
                },
                style = Orbit.type.metricSmall.tnum(),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Box(
            Modifier
                .size(36.dp)
                .background(c.accentSoft, RoundedCornerShape(Orbit.radii.pill)),
            contentAlignment = Alignment.Center,
        ) {
            Icon(OrbitIcons.Play, null, Modifier.size(14.dp), tint = c.accentText)
        }
    }
}
