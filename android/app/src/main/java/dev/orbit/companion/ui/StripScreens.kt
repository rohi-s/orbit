package dev.orbit.companion.ui

import androidx.compose.animation.animateColorAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.absoluteOffset
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.companion.OrbitRoom
import kotlinx.coroutines.launch

/**
 * The LED strip's two sub-screens, reached from the room dial.
 *
 * Split from `Lights.kt` because that file had grown past 900 lines and these two share a vocabulary with
 * each other rather than with the light switches.
 *
 * ## What lives where, and why it is two screens rather than one
 *
 * * **Strip mode** — *what is driving the strip*: music, the screen, a held colour, or nothing. Plus the
 *   standing toggles, like whether it reacts to notifications.
 * * **Strip panel** — *what it looks like when the strip is driving itself*: colour, animation, palette,
 *   brightness, speed, intensity.
 *
 * **Corrected 2026-08-23.** The first build put the effect list on Strip *mode*, which was wrong and the
 * user said so: *"for the strip mode... we talekd about different mode of music (2 of that), hyperhdr, adn
 * other related? its not the animation, the animation of strip comes in the strip powere with color
 * picker."* A WLED effect is not a mode — it is one of the things the strip does while *no* external
 * source is driving it. Mode is the choice of **source**, and it is the higher-level decision: pick
 * "music" and the effect list stops mattering entirely, because the laptop is overwriting every pixel
 * twenty times a second.
 *
 * That also fixes a confusing consequence of the old arrangement. `LiveNotice` — "the laptop is streaming,
 * so your choice is being overwritten" — used to appear on the mode screen, where streaming is now the
 * *point*. It belongs only on Strip panel, where it is genuinely a warning.
 *
 * ## Effect ids are not list positions
 *
 * The device serves 103 effect slots, most of them the literal `RSVD` — Orbit Node implements a subset of
 * WLED's effects but keeps WLED's numbering, so `fx` 42 is Fireworks on both. The laptop filters the
 * placeholders out and each surviving entry carries its **original index** as its id. Never use the position
 * in this list as the id; it would light the strip with something other than what was tapped, which is the
 * hardest kind of bug to spot.
 *
 * ## Ambient overrides all of this, and the screens say so
 *
 * While the laptop streams pixels at the strip, an effect chosen here is overwritten frame by frame. The
 * device reports that as `live`, and both screens surface it rather than letting someone pick an effect that
 * visibly does nothing.
 */
@Composable
internal fun StripModePane(room: OrbitRoom.Room, dialCentre: Offset?) {
    val scope = rememberCoroutineScope()

    StripScaffold(room, dialCentre) {
        SectionHeading("Driven by")

        val chosen = OrbitRoom.stripSourceShown()
        // Not `room.stripSources`, and the difference is the point of this screen with the laptop off.
        //
        // The daemon's list is retained across a silent read so the selector never empties — which means
        // with the laptop *gone* the retained list still advertises music and screen-following as
        // available. `stripSourcesShown` swaps in the locally-known truth instead: the same five ids in the
        // same order, with the three the laptop has to run marked unavailable and carrying the reason. See
        // `OrbitDirect.localSources`.
        val sources = OrbitRoom.stripSourcesShown()
        if (sources.isEmpty()) {
            Text(
                "The laptop has not said which modes it offers yet.",
                style = Orbit.type.metricSmall,
                color = Orbit.colors.dim,
                modifier = Modifier.padding(start = 4.dp),
            )
        }
        for (source in sources) {
            SourceRow(
                label = source.label,
                selected = source.id == chosen,
                // The distinction the daemon goes to the trouble of reporting: a source can be chosen
                // and not running. Saying "chosen, not running" plus the reason is the whole value of
                // keeping `wanted` and `source` apart.
                running = source.id == room.stripSource,
                available = source.available,
                reason = source.reason,
            ) { scope.launch { OrbitRoom.setStripSource(source.id) } }
        }

        Spacer(Modifier.height(10.dp))
        SectionHeading("Reacts to")
        // The flash is the *laptop* noticing a notification and briefly driving the strip — there is no
        // setting on the device to change, so this is the one control on these screens with no direct
        // fallback at all. Said in the note rather than by disabling the row, matching the rule the rest of
        // the room follows: controls stay interactive and the status is carried separately.
        val direct = OrbitRoom.directNow()
        ToggleRow(
            label = "Notifications",
            note = if (direct) {
                "The laptop sends these, so this needs it awake and linked"
            } else {
                "A brief flash when something arrives"
            },
            on = OrbitRoom.stripNotifyFlashShown(),
        ) { scope.launch { OrbitRoom.setStripNotifyFlash(it) } }

        Spacer(Modifier.height(10.dp))
        RouteLine()
    }
}

/**
 * One selectable source.
 *
 * Three states, not two, and they are deliberately distinguishable at a glance: *chosen and running*
 * (accent border, "Running"), *chosen but not running* (accent border, the reason in the warning colour),
 * and *unavailable* (dimmed, its reason as plain text, still tappable). Tappable-while-unavailable is
 * intentional and matches the rest of the room controls — the user asked for every control to stay
 * interactive even when its device is not there, with the status carried separately rather than by
 * controls disabling themselves.
 */
@Composable
private fun SourceRow(
    label: String,
    selected: Boolean,
    running: Boolean,
    available: Boolean,
    reason: String?,
    onTap: () -> Unit,
) {
    val border by animateColorAsState(
        if (selected) Orbit.colors.accent else Color.Transparent,
        label = "sourceBorder",
    )
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(Orbit.colors.card)
            .border(1.dp, border, RoundedCornerShape(14.dp))
            .clickable { onTap() }
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                label,
                style = Orbit.type.metric,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                color = if (available) Orbit.colors.fg else Orbit.colors.dim,
            )
            // Only ever one line of explanation, and only when there is something to explain.
            val note = when {
                !available -> reason
                selected && !running -> reason ?: "Chosen, but not running"
                else -> null
            }
            if (note != null) {
                Text(
                    note,
                    style = Orbit.type.metricSmall,
                    color = if (available) Orbit.colors.warning else Orbit.colors.dim,
                )
            }
        }
        if (running) {
            Text("Running", style = Orbit.type.metricSmall, color = Orbit.colors.accentText)
        }
    }
}

/** A standing on/off preference, drawn as a pill so it does not read as a momentary button. */
@Composable
private fun ToggleRow(
    label: String,
    note: String?,
    on: Boolean,
    onSet: (Boolean) -> Unit,
) {
    val track by animateColorAsState(
        if (on) Orbit.colors.accent else Orbit.colors.dim.copy(alpha = 0.35f),
        label = "toggleTrack",
    )
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(Orbit.colors.card)
            .clickable { onSet(!on) }
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(label, style = Orbit.type.metric, color = Orbit.colors.fg)
            if (note != null) {
                Text(note, style = Orbit.type.metricSmall, color = Orbit.colors.dim)
            }
        }
        // Hand-drawn rather than Material's Switch, for the reason recorded about the laptop volume
        // slider: M3 draws its own anatomy and fights this theme. `absoluteOffset`, not padding —
        // padding on a sized Box shrinks the content instead of moving it.
        Box(
            Modifier
                .size(width = 44.dp, height = 26.dp)
                .clip(RoundedCornerShape(13.dp))
                .background(track),
            contentAlignment = Alignment.CenterStart,
        ) {
            Box(
                Modifier
                    .absoluteOffset(x = if (on) 21.dp else 3.dp)
                    .size(20.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .background(if (on) OnAccent else Orbit.colors.fg),
            )
        }
    }
}

@Composable
internal fun StripPanelPane(room: OrbitRoom.Room, dialCentre: Offset?) {
    val scope = rememberCoroutineScope()
    val effects by OrbitRoom.effects.collectAsState()
    val palettes by OrbitRoom.palettes.collectAsState()
    var query by remember { mutableStateOf("") }

    // Asked for on entry. Cheap, and the list changes only when the firmware does — but the firmware now
    // updates over the air, so caching it across sessions would outlive its truth with no way to notice.
    LaunchedEffect(Unit) { OrbitRoom.requestCatalogue() }

    StripScaffold(room, dialCentre) {
        // Here it *is* a warning: everything on this screen is the strip driving itself, and none of it
        // survives a frame of ambient. On the mode screen the same streaming is the point.
        if (room.stripLive) LiveNotice()

        SectionHeading("Colour")
        Swatches(OrbitRoom.stripColorShown()) { (r, g, b) ->
            scope.launch { OrbitRoom.setStripColor(r, g, b) }
        }

        Spacer(Modifier.height(6.dp))
        LabelledBar("Brightness", OrbitRoom.stripBrightnessShown() ?: 128) {
            scope.launch { OrbitRoom.setStrip(brightness = it) }
        }

        Spacer(Modifier.height(10.dp))
        SectionHeading("Animation")
        SearchField(query, "Search animations") { query = it }

        val shown = remember(effects, query) {
            if (query.isBlank()) effects
            else effects.filter { it.name.contains(query, ignoreCase = true) }
        }
        val currentEffect = OrbitRoom.stripEffectShown()

        if (effects.isEmpty()) {
            Text(
                "The strip has not sent its animation list yet.",
                style = Orbit.type.metricSmall,
                color = Orbit.colors.dim,
                modifier = Modifier.padding(start = 4.dp),
            )
        }

        // A real list, not a Column of a hundred rows: at 103 effect slots a non-lazy list measures every
        // one on every recomposition, and a recomposition happens twice a second while the room polls.
        LazyColumn(
            Modifier.fillMaxWidth().height(240.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            items(shown, key = { it.id }) { slot ->
                PickRow(slot.name, selected = slot.id == currentEffect) {
                    scope.launch { OrbitRoom.setStripLook(effect = slot.id) }
                }
            }
        }

        Spacer(Modifier.height(4.dp))
        LabelledBar("Speed", OrbitRoom.stripSpeedShown() ?: 128) {
            scope.launch { OrbitRoom.setStripLook(speed = it) }
        }
        LabelledBar("Intensity", OrbitRoom.stripIntensityShown() ?: 128) {
            scope.launch { OrbitRoom.setStripLook(intensity = it) }
        }

        Spacer(Modifier.height(10.dp))
        SectionHeading("Palette")
        val currentPalette = OrbitRoom.stripPaletteShown()
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            for (slot in palettes) {
                PickRow(slot.name, selected = slot.id == currentPalette) {
                    scope.launch { OrbitRoom.setStripLook(palette = slot.id) }
                }
            }
        }

        Spacer(Modifier.height(10.dp))
        RouteLine()
        Spacer(Modifier.height(18.dp))
    }
}

/**
 * The shared frame: the unreachable case, and the arc partition.
 *
 * Both screens clip against the room dial's circle, which is what "make the arc partition properly in the
 * other screens" asks for. The clip is applied by [DialCutBox], and it is a no-op for content that does not
 * reach the dial — so it can be applied uniformly rather than each screen deciding whether it is close
 * enough.
 */
@Composable
private fun StripScaffold(
    room: OrbitRoom.Room,
    dialCentre: Offset?,
    content: @Composable () -> Unit,
) {
    DialCutBox(dialCentre, Modifier.fillMaxSize().padding(horizontal = 14.dp)) {
        // Scrolls, because Strip panel now carries colour, brightness, a searchable animation list, two
        // bars and the palettes. Note the LazyColumn inside has a *fixed* height for exactly this reason:
        // a lazy list of unbounded height inside a scrollable parent is an infinite-constraint crash.
        Column(
            Modifier.verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // A line, not a replacement for the screen.
            //
            // The whole pane used to be swapped for "The strip is not answering" whenever the last read
            // came back empty — and the strip's HTTP server stops answering *whenever the daemon is
            // streaming to it*, which is most of the time anyone is on these screens. The result was the
            // reported flicker: controls vanishing and returning every couple of seconds.
            //
            // `stripAnswering` means "this reading is not fresh", not "the strip is gone", and the model
            // now keeps the last values it did report — so there is always something correct to draw.
            if (!room.stripAnswering) StaleNotice()
            // The refusal notice belongs here as well as on the Lights pane, and its absence was a real
            // gap: a direct strip write that fails — the strip not answering, a source the phone cannot
            // drive — set `failure` with a perfectly good sentence that had nowhere to appear on the two
            // screens where strip commands are actually sent.
            room.failure?.let { Notice("That did not go through", it) }
            content()
        }
    }
}

/**
 * Says the last reading was not fresh, without taking the screen away.
 *
 * Deliberately quieter than [LiveNotice]: ambient overwriting your choice is something you need to act on,
 * whereas a stale read resolves itself and is routine while the strip is being streamed to.
 */
@Composable
private fun StaleNotice() {
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(Orbit.colors.card)
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            "Showing the last known state — the strip is busy and did not answer.",
            style = Orbit.type.metricSmall,
            color = Orbit.colors.dim,
        )
    }
}

/** Says that ambient is driving the strip, so anything chosen here is being overwritten. */
@Composable
private fun LiveNotice() {
    val c = Orbit.colors
    Row(
        Modifier
            .fillMaxWidth()
            .background(c.accentSoft, RoundedCornerShape(Orbit.radii.tile))
            .padding(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(OrbitIcons.Strip, null, Modifier.size(16.dp), tint = c.accentText)
        Text(
            "The laptop is streaming to the strip, so an effect chosen here is overwritten. " +
                "Stop ambient lighting to use these.",
            style = Orbit.type.metricSmall,
            color = c.accentText,
            modifier = Modifier.padding(start = 9.dp),
        )
    }
}

@Composable
private fun SectionHeading(text: String) {
    Text(
        text.uppercase(),
        style = Orbit.type.section,
        modifier = Modifier.padding(start = 4.dp, top = 2.dp),
    )
}

/** One selectable name. Selection is a border and a tint, matching the source picker's rows. */
@Composable
private fun PickRow(name: String, selected: Boolean, onTap: () -> Unit) {
    val c = Orbit.colors
    val outline by animateColorAsState(
        if (selected) c.accent else c.accentLine.copy(alpha = 0.18f),
        orbitSpec(OrbitMotion.MORPH, overshoot = false),
        label = "pickOutline",
    )
    Row(
        Modifier
            .fillMaxWidth()
            .background(
                if (selected) c.accentSoft else c.card,
                RoundedCornerShape(Orbit.radii.tile),
            )
            .border(1.dp, outline, RoundedCornerShape(Orbit.radii.tile))
            .clickable(onClick = onTap)
            .padding(horizontal = 13.dp, vertical = 11.dp),
    ) {
        Text(
            name,
            fontSize = 13.sp,
            fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
            color = if (selected) c.accentText else c.fg,
            maxLines = 1,
        )
    }
}

/**
 * Twelve colour swatches, as the design canvas specifies.
 *
 * Twelve rather than a picker wheel: a wheel is a precision instrument for a task nobody performs precisely,
 * and it needs a two-dimensional drag inside a screen that already has a dial on its right edge. Hue is
 * chosen here and brightness has its own bar.
 */
@Composable
private fun Swatches(current: Triple<Int, Int, Int>?, onPick: (Triple<Int, Int, Int>) -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
        SWATCHES.chunked(6).forEach { row ->
            Row(horizontalArrangement = Arrangement.spacedBy(7.dp), modifier = Modifier.fillMaxWidth()) {
                row.forEach { rgb ->
                    val (r, g, b) = rgb
                    val chosen = current == rgb
                    Box(
                        Modifier
                            .size(44.dp)
                            .background(Color(r, g, b), RoundedCornerShape(Orbit.radii.tile))
                            .border(
                                width = if (chosen) 2.5.dp else 1.dp,
                                // The selection ring is drawn in the app's ink rather than the swatch's own
                                // colour, so it is visible on a dark swatch and on a bright one alike.
                                color = if (chosen) Orbit.colors.fg else Orbit.colors.accentLine.copy(alpha = 0.25f),
                                shape = RoundedCornerShape(Orbit.radii.tile),
                            )
                            .clickable { onPick(rgb) },
                    )
                }
            }
        }
    }
}

/** A labelled 0–255 bar, sending on drag end. */
@Composable
private fun LabelledBar(label: String, value: Int, onSet: (Int) -> Unit) {
    val c = Orbit.colors
    var local by remember(value) { mutableFloatStateOf(value / 255f) }
    var dragging by remember { mutableStateOf(false) }
    val shown = if (dragging) local else value / 255f

    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text(label, style = Orbit.type.metricSmall, color = c.dim, modifier = Modifier.padding(end = 10.dp))
        // The shared bar — see [OrbitTrack]. This was the third hand-rolled copy of the same 5 dp
        // track and 14 dp thumb, and the one whose colours had already drifted from the others
        // (`c.chip` here against `c.track` on Home).
        //
        // The send-on-release rule is kept and is not a detail: every intermediate value is an HTTP
        // POST to a device whose web server is already contended by the pixel stream, so a continuous
        // send makes the strip lag the finger badly. `onChange` therefore only moves the local value
        // and `onCommit` is what talks to the strip — which is also why a *tap* works correctly, since
        // the track fires both for a tap.
        OrbitTrack(
            value = shown,
            modifier = Modifier.weight(1f),
            onChange = { v -> dragging = true; local = v },
            onCommit = { v ->
                dragging = false
                onSet((v * 255).toInt().coerceIn(0, 255))
            },
        )
        // No percentage — see the note in Home's volume row. These bars carry a label already
        // ("Brightness", "Speed"), so the fill is the only thing the number was adding.
    }
}

@Composable
private fun SearchField(value: String, hint: String, onChange: (String) -> Unit) {
    val c = Orbit.colors
    Row(
        Modifier
            .fillMaxWidth()
            .background(c.card, RoundedCornerShape(Orbit.radii.tile))
            .padding(horizontal = 12.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(OrbitIcons.Search, null, Modifier.size(15.dp), tint = c.dim)
        androidx.compose.foundation.text.BasicTextField(
            value = value,
            onValueChange = onChange,
            singleLine = true,
            textStyle = androidx.compose.ui.text.TextStyle(color = c.fg, fontSize = 13.sp),
            cursorBrush = androidx.compose.ui.graphics.SolidColor(c.accent),
            modifier = Modifier.weight(1f).padding(start = 9.dp),
            decorationBox = { inner ->
                if (value.isEmpty()) {
                    Text(hint, style = Orbit.type.metricSmall, color = c.dim)
                }
                inner()
            },
        )
        if (value.isNotEmpty()) {
            Box(
                Modifier.size(28.dp).clickable { onChange("") },
                contentAlignment = Alignment.Center,
            ) {
                Icon(OrbitIcons.Close, "Clear the search", Modifier.size(14.dp), tint = c.dim)
            }
        }
    }
}

/**
 * Twelve colours worth having on a bias-lighting strip.
 *
 * Chosen for what they do to a wall behind a monitor rather than for evenly-spaced hues: warm whites and
 * ambers because that is what most people leave a bias light on, then saturated hues for when it is the
 * point rather than the backdrop. Pure blue is included and pure green is not — green casts badly on a
 * white wall and reads as a fault.
 */
private val SWATCHES = listOf(
    Triple(255, 255, 255), // white
    Triple(255, 214, 170), // warm white
    Triple(255, 160, 0),   // amber — the strip's own default
    Triple(255, 96, 0),    // deep orange
    // Pure red, and it has to be pure.
    //
    // This was `(255, 32, 64)` — `#FF2040` — reported as *"the red color from the palette appeared to be
    // pink. the grb is not configured well."* The colour order was not the problem and nothing in the
    // daemon touches a requested colour (`Light::set_color` hands the bytes straight to `set_all`; the
    // gamma work is confined to the screen-following path). The strip was faithfully reproducing a
    // swatch that genuinely is pink.
    //
    // Why it survived: at 44 dp against a dark background `#FF2040` reads as red, and 64 counts of blue
    // is invisible. Washed across ninety-nine LEDs it is unmistakably pink. A swatch has to be judged at
    // the size it will actually be seen, and that size is a wall.
    Triple(255, 0, 0),     // red
    Triple(255, 0, 160),   // magenta
    Triple(180, 0, 255),   // violet
    Triple(96, 64, 255),   // indigo
    Triple(0, 96, 255),    // blue
    Triple(0, 200, 255),   // cyan
    Triple(0, 255, 180),   // teal
    Triple(140, 255, 60),  // lime
)
