package dev.orbit.companion.ui

import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.LocalIndication
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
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
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.scale
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.layoutId
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.companion.MirrorOutActivity
import dev.orbit.companion.OrbitBus
import dev.orbit.companion.OrbitCommands
import dev.orbit.companion.OrbitDeskAudio
import dev.orbit.companion.OrbitDeskMedia
import dev.orbit.companion.OrbitScreenMirror
import dev.orbit.companion.OrbitService
import dev.orbit.companion.ScanActivity
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import androidx.compose.ui.draw.clip
import androidx.compose.runtime.mutableLongStateOf

/**
 * Home — the link, the six things you actually launch, and what has crossed over.
 *
 * Everything on this screen is either measured now or absent. There is no placeholder value anywhere in
 * it: the round-trip figure is an em dash when it cannot be measured (see [measureRttMs]), and the
 * album-art box is drawn as a dashed placeholder because the `deskmedia` payload carries no art field at
 * all and inventing a cover would be inventing data.
 *
 * The one thing that looks like decoration and is not: the accent wash behind the status card. It is the
 * same violet the desktop panel uses for "active", so the card is tinted when the phone is linked and
 * the tint is the fastest thing on the screen to read.
 *
 * ## The headline battery figure is the laptop's
 *
 * It used to be this phone's own, which was the one number on the screen its owner could already read in
 * their status bar. The laptop's charge could not be shown because nothing sent it — `battery.rs` read
 * sysfs and had no way to speak on the link. It has one now (`battery-laptop`), so the metric row shows
 * the laptop and this phone's own charge has moved to a footer line, where it is still useful and no
 * longer pretending to be the interesting fact. See [LaptopBattery].
 *
 * ## Nothing playing is a state, not a hole
 *
 * The media card used to vanish when no MPRIS player existed. That was honest and left a card-sized void
 * in the middle of the screen. It is now a compact row that says so and carries the one button that fixes
 * it, through to search-and-play on the Media tab.
 */
@Composable
fun HomeScreen(
    /** Measured once by the shell, because its app bar shows the same two facts this card does. */
    facts: LinkFacts,
    /**
     * Landscape. Home reflows into two columns rather than shifting sideways under the rail.
     *
     * A single 800dp-wide column would be a page of full-width cards holding one line each, and prose
     * measured across 800dp is genuinely harder to read than the same prose across 400 — the eye loses
     * the line it was on. So the link and the launchers take one column and what has crossed over takes
     * the other, which also puts the two things you *act* on nearest the rail.
     */
    wide: Boolean,
    /** Shown as a snackbar by the shell. Used for every outcome a tap has, including refusals. */
    onMessage: (String) -> Unit,
    /** Take the user to the Media tab with the search field focused. The way out of "nothing playing". */
    onOpenSearch: () -> Unit,
    /**
     * The Media tab, without touching the search field.
     *
     * The same mechanism as [onOpenSearch] — the shell's own page scroll — with the focus counter left
     * alone, and that difference is the point: "Find something" is a request to type, so it raises the
     * keyboard; tapping the thing that is already playing is a request to *see* the full transport, and
     * raising the keyboard over the card the user just asked for would cover it. `MediaScreen`'s own note
     * makes the same argument about not focusing on a plain swipe.
     */
    onOpenMedia: () -> Unit,
    /** The Lights destination, which is a real screen now rather than a snackbar full of JSON. */
    onOpenLights: () -> Unit,
    /** The Trackpad destination, which now holds the real pad rather than a link to it. */
    onOpenTrackpad: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val (media, controls) = rememberLaptopMedia()
    val laptopBattery = rememberLaptopBattery()

    val link: @Composable ColumnScope.() -> Unit = {
        StatusCard(facts, laptopBattery, onMessage)
        Text(
            "QUICK ACTIONS",
            style = Orbit.type.section,
            modifier = Modifier.padding(start = 4.dp, top = 4.dp),
        )
        QuickActions(onMessage, onOpenLights, onOpenTrackpad, wide)
    }
    val rest: @Composable ColumnScope.() -> Unit = {
        MediaBlock(media, controls, onOpenSearch, onOpenMedia)
        VolumeRow(media, controls)
        ClipboardSection(onMessage)
    }

    if (wide) {
        // One scroll for both columns: they are two halves of one screen, and independently scrolling
        // halves would mean the status card could be off screen while the clipboard was not.
        Row(
            modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 4.dp),
            horizontalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                link()
                Box(Modifier.height(8.dp))
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                rest()
                Box(Modifier.height(8.dp))
            }
        }
    } else {
        Column(
            modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            link()
            rest()
            // Breathing room under the last card. The nav bar is a sibling, not an overlay, so this is
            // only about not having a card touch it.
            Box(Modifier.height(12.dp))
        }
    }
}

// -------------------------------------------------------------------------------------------------
// Status
// -------------------------------------------------------------------------------------------------

@Composable
private fun StatusCard(
    facts: LinkFacts,
    laptopBattery: LaptopBattery.Snapshot?,
    onMessage: (String) -> Unit,
) {
    val c = Orbit.colors
    // The last thing WAKE said, shown on the card rather than in a snackbar. See [InlineNotice] for why.
    var wakeNotice by remember { mutableStateOf<EspNotice?>(null) }

    Column(
        Modifier
            .fillMaxWidth()
            .background(c.accentSoft, RoundedCornerShape(Orbit.radii.hero)),
    ) {
        StatusHead(
            facts = {
                Column {
                    // The name and the link chip share one line, and the chip is placed by [StatusHead]
                    // rather than living in a right-hand column of its own. That column used to be taller
                    // than this one, so `CenterVertically` pushed the name down and left a band of empty
                    // card above it.
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Box(
                            Modifier
                                .size(46.dp)
                                .background(c.accent, RoundedCornerShape(15.dp)),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(OrbitIcons.Laptop, null, Modifier.size(23.dp), tint = Color.White)
                        }
                        Column(
                            Modifier
                                .weight(1f)
                                .padding(horizontal = 12.dp),
                        ) {
                            Text(
                                facts.laptopName ?: "No laptop paired",
                                fontSize = 17.sp,
                                fontWeight = FontWeight.Bold,
                                color = c.fg,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                // The laptop's own name and address, not a description of it. The design's
                                // "Fedora · your laptop" was placeholder text — the phone is never told
                                // which distribution the laptop runs, and guessing it would be the one
                                // invented value on this screen.
                                facts.laptopAddr?.hostAddress?.let { "laptop · $it" }
                                    ?: "open More to find and trust one",
                                style = Orbit.type.metricSmall,
                                color = c.accentText,
                                maxLines = 1,
                            )
                        }
                    }

                    Box(Modifier.height(14.dp))

                    Row(horizontalArrangement = Arrangement.spacedBy(20.dp)) {
                        Metric(
                            // The interface name when it is one we do not classify, rather than a
                            // confident "Wi-Fi": the whole value of this field is that it distinguishes
                            // the tether from Wi-Fi, so a wrong label is worse than an ugly one.
                            if (facts.up) facts.transport.label else "down",
                            "transport",
                        )
                        Metric(facts.rttMs?.let { "${it}ms" } ?: "—", "round trip")
                        LaptopBatteryMetric(laptopBattery, linkUp = facts.up)
                    }

                    // This phone's own charge, kept because it is genuinely useful — it is just not the
                    // headline. Only when it is known; a "— %" here would be a broken-looking version of
                    // a fact we have no reason not to have.
                    facts.batteryPct?.let { pct ->
                        Box(Modifier.height(10.dp))
                        Text(
                            buildString {
                                append("this phone ").append(pct).append('%')
                                if (facts.charging == true) append(" · charging")
                                laptopBattery?.healthPct?.let {
                                    // The laptop's battery health, `charge_full / charge_full_design` on
                                    // this machine. It sits with the phone figure because it is the same
                                    // kind of secondary fact, and because it moves over months.
                                    append("  ·  laptop health ").append(Math.round(it)).append('%')
                                }
                            },
                            style = Orbit.type.metricSmall.tnum(),
                        )
                    }
                }
            },
            chip = { LinkChip(facts) },
            wake = {
                WakeButton(
                    linkUp = facts.up,
                    onResult = { wakeNotice = it },
                    onMessage = onMessage,
                )
            },
        )

        LaptopQuietRow(
            modifier = Modifier.padding(start = CARD_PAD, end = CARD_PAD, bottom = CARD_PAD),
            onMessage = onMessage,
        )

        val notice = wakeNotice
        InlineNotice(
            visible = notice != null,
            headline = notice?.headline ?: "",
            detail = notice?.detail,
            kind = notice?.kind ?: NoticeKind.WARNING,
            // Tappable to dismiss. It is a standing fact about the network, so it does not time out —
            // but once read there is no reason to keep a band of amber on the card.
            onDismiss = { wakeNotice = null },
            // Below the block WAKE is centred in, deliberately. Inside it, the notice would grow the band
            // and push the button down onto the amber, and the button would sit on top of the text.
            modifier = Modifier.padding(start = CARD_PAD, end = CARD_PAD, bottom = CARD_PAD),
        )
    }
}

/**
 * The laptop's Do Not Disturb, on the card that is about the laptop.
 *
 * Asked for on 2026-09-28: hide the notifications showing on the laptop, from the phone. A row rather
 * than a tile in Quick Actions because it is a *state* of the laptop, and every other fact about the
 * laptop lives on this card; the tiles below are launchers.
 *
 * A chip, not a switch — the user's verdict on toggles for the room controls applies — and the chip says
 * the state in words: **Showing** or **Hidden**. A tap asks for the other one, explicitly (never
 * "toggle"), and the chip shows `…` until the laptop reports back, because the laptop is the one who
 * knows. If it has not answered within a few seconds, the row says so rather than pretending.
 */
@Composable
private fun LaptopQuietRow(modifier: Modifier = Modifier, onMessage: (String) -> Unit) {
    val c = Orbit.colors
    val view = LocalView.current
    val quiet = rememberLaptopDnd()
    var asked by remember { mutableStateOf<Boolean?>(null) }
    // The ask is answered when the reported state matches it; the chip then shows the fact, not the wish.
    LaunchedEffect(quiet, asked) {
        val want = asked ?: return@LaunchedEffect
        if (quiet == want) {
            asked = null
            return@LaunchedEffect
        }
        kotlinx.coroutines.delay(4_000)
        if (asked == want) {
            asked = null
            onMessage("The laptop did not confirm Do Not Disturb — it may not have changed")
        }
    }
    val known = quiet != null
    val pending = asked != null
    Row(
        modifier
            .fillMaxWidth()
            .background(c.card.copy(alpha = 0.6f), RoundedCornerShape(Orbit.radii.tile))
            .clickable(enabled = known && !pending) {
                val want = !(quiet ?: false)
                Haptic.toggle(view, turningOn = want)
                if (LaptopDnd.set(want)) asked = want
                else onMessage("Could not reach the laptop")
            }
            .padding(horizontal = 12.dp, vertical = 9.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(
            if (quiet == true) OrbitIcons.BellOff else OrbitIcons.Bell,
            null,
            Modifier.size(18.dp),
            tint = if (known) c.fg else c.dim,
        )
        Column(Modifier.weight(1f).padding(start = 10.dp)) {
            Text(
                "Notifications on the laptop",
                fontSize = 13.sp,
                fontWeight = FontWeight.SemiBold,
                color = if (known) c.fg else c.dim,
            )
            Text(
                when (quiet) {
                    true -> "Do Not Disturb — banners hidden, still listed"
                    false -> "Tap to hide them while you work"
                    null -> "Laptop not answering"
                },
                style = Orbit.type.metricSmall,
                maxLines = 1,
            )
        }
        val (label, bg, fg) = when {
            pending -> Triple("…", c.chip, c.fg)
            quiet == true -> Triple("Hidden", c.accentSoft, c.accentText)
            quiet == false -> Triple("Showing", c.chip, c.fg)
            else -> Triple("—", c.chip, c.dim)
        }
        Text(
            label,
            fontSize = 12.sp,
            fontWeight = FontWeight.Bold,
            color = fg,
            modifier = Modifier
                .background(bg, RoundedCornerShape(Orbit.radii.pill))
                .padding(horizontal = 11.dp, vertical = 5.dp),
        )
    }
}

/** The status card's own inset. Named because [StatusHead] has to do the padding's arithmetic itself. */
private val CARD_PAD = 18.dp

/** The gap between the facts column and the chip/WAKE column. */
private val HEAD_GUTTER = 10.dp

/**
 * The card's head: facts on the left, the chip on the name's line, and WAKE centred in the band that runs
 * from **the chip's bottom edge to the card's bottom edge**.
 *
 * ## Why this is a `Layout` and not a Row of two Columns
 *
 * That band is not expressible with the standard containers. The first attempt was a right-hand `Column`
 * holding the chip and a weighted `Box` for the button, which centres WAKE in *the Row's* remaining
 * height — and the Row's height is the facts column's height, not the card's. The user's report was
 * precise about the difference: the button was landing in the middle of the whole card instead of the
 * middle of the band below the chip. `Alignment` cannot express "midway between one sibling's bottom edge
 * and the parent's bottom edge" either, because an alignment resolves against the parent alone.
 *
 * Measuring it here makes the rule exact and checkable: `place` puts WAKE's centre at
 * `bandTop + (height - bandTop) / 2`, where `bandTop` is the chip's bottom edge and `height` is the
 * card's. Verified on the device by pixel measurement rather than by eye — the distance from the chip's
 * bottom edge to the button's top edge equals the distance from the button's bottom edge to the card's.
 *
 * The band contains the metric row, so WAKE shares its vertical extent. That is expected: the metrics are
 * on the left and the reserved gutter keeps the two from touching.
 */
@Composable
private fun StatusHead(
    facts: @Composable () -> Unit,
    chip: @Composable () -> Unit,
    wake: @Composable () -> Unit,
) {
    Layout(
        content = {
            Box(Modifier.layoutId(HeadSlot.FACTS)) { facts() }
            Box(Modifier.layoutId(HeadSlot.CHIP)) { chip() }
            Box(Modifier.layoutId(HeadSlot.WAKE)) { wake() }
        },
        modifier = Modifier.fillMaxWidth(),
    ) { measurables, constraints ->
        val pad = CARD_PAD.roundToPx()
        val gutter = HEAD_GUTTER.roundToPx()

        val chipPlaceable = measurables.first { it.layoutId == HeadSlot.CHIP }.measure(Constraints())
        val wakePlaceable = measurables.first { it.layoutId == HeadSlot.WAKE }.measure(Constraints())

        // Reserve the wider of the two for the whole facts column, not just for the chip's own line. The
        // metric row and the phone-battery footer both sit under the button, and a footer that ran beneath
        // it would be text with a button on top of it.
        val reserved = maxOf(chipPlaceable.width, wakePlaceable.width) + gutter
        val factsPlaceable = measurables.first { it.layoutId == HeadSlot.FACTS }.measure(
            Constraints(maxWidth = (constraints.maxWidth - pad * 2 - reserved).coerceAtLeast(0))
        )

        val width = constraints.maxWidth
        val height = maxOf(
            factsPlaceable.height + pad * 2,
            // Never shorter than a chip with a whole button below it, so the band cannot collapse to less
            // than the thing it has to centre.
            pad + chipPlaceable.height + wakePlaceable.height + pad,
        )

        layout(width, height) {
            factsPlaceable.place(pad, pad)
            chipPlaceable.place(width - pad - chipPlaceable.width, pad)
            val bandTop = pad + chipPlaceable.height
            wakePlaceable.place(
                x = width - pad - wakePlaceable.width,
                y = bandTop + (height - bandTop - wakePlaceable.height) / 2,
            )
        }
    }
}

private enum class HeadSlot { FACTS, CHIP, WAKE }

@Composable
private fun Metric(value: String, label: String) {
    Column(verticalArrangement = Arrangement.spacedBy(1.dp)) {
        Text(value, style = Orbit.type.metric)
        Text(label, style = Orbit.type.metricSmall)
    }
}

/**
 * The laptop's charge — the card's headline battery figure.
 *
 * Four distinguishable states, because collapsing them would send someone to fix the wrong thing:
 * no link at all, linked but the laptop has not answered yet, a desktop with no battery, and a real
 * percentage. Not animated, for the reason `Motion.kt` states: it is a number people read.
 */
@Composable
private fun LaptopBatteryMetric(snapshot: LaptopBattery.Snapshot?, linkUp: Boolean) {
    when {
        !linkUp -> Metric("—", "laptop battery")
        snapshot == null -> Metric("—", "asking the laptop")
        !snapshot.available -> Metric("none", "no laptop battery")
        snapshot.pct == null -> Metric("—", "laptop reported none")
        else -> Metric("${snapshot.pct}%", snapshot.label)
    }
}

/**
 * Three states, not two.
 *
 * "Paired but down" and "never paired" are different problems with different fixes, and a single
 * "disconnected" would send someone to re-run a pairing flow they do not need — the mistake §3.2 is
 * written against. The colours are the semantic ones, so they mean here what they mean on the laptop.
 */
@Composable
private fun LinkChip(facts: LinkFacts) {
    val c = Orbit.colors
    val (dot, ink, ground, label) = when {
        facts.up -> Quad(c.connected, c.okText, c.okSoft, "linked")
        facts.paired -> Quad(c.warning, c.warning, c.warning.copy(alpha = 0.16f), "connecting")
        else -> Quad(c.noDaemon, c.noDaemon, c.noDaemon.copy(alpha = 0.16f), "not paired")
    }
    Row(
        Modifier
            .background(ground, RoundedCornerShape(Orbit.radii.pill))
            .padding(horizontal = 12.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(Modifier.size(7.dp).background(dot, RoundedCornerShape(Orbit.radii.pill)))
        Text(label, fontSize = 12.sp, fontWeight = FontWeight.Bold, color = ink)
    }
}

private data class Quad(val a: Color, val b: Color, val c: Color, val d: String)

/**
 * WAKE / SLEEP — square, because it is one discrete act rather than a setting.
 *
 * **One button with two meanings, chosen by whether the link is up**, which is what the user asked
 * for: "if the pc is awake that button will act as suspend button". The two halves take opposite
 * routes, and that is not an implementation detail — it is the only arrangement that works:
 *
 * * **Asleep (`linkUp == false`) — WAKE, straight to the ESP.** See [EspLink]: the daemon lives on the
 *   machine being woken, so routing WAKE through it would mean the button worked exactly when it was
 *   not needed and failed exactly when it was.
 * * **Awake (`linkUp == true`) — SLEEP, through the daemon.** Wake-on-LAN has no opposite; only the
 *   laptop can suspend itself. It runs the `suspend` built-in in `daemon/src/plugin/commands.rs`, which
 *   is a built-in precisely so this button cannot be silently broken by an edit to `commands.json`.
 *
 * Suspend asks first. `confirm` is set on the daemon side too, but the dialog is here rather than
 * driven from the command list: the list arrives over the link and the question is whether to *drop*
 * the link, so a button that depended on a synced list to know it was dangerous would be trusting the
 * thing it is about to switch off.
 *
 * See [EspLink] for why this talks to the ESP and not to the laptop. What matters here is that the
 * refusal is still a *fact* and not a shrug — it just no longer needs eight seconds of snackbar to say
 * it. The outcome goes to [InlineNotice] on the card ("Not on the ESP's network", and the two addresses
 * that are the whole diagnosis); only success also gets a snackbar, because a magic packet leaving is a
 * transient event with nothing standing to show. A button that dimmed for a moment and did nothing is how
 * this feature was previously indistinguishable from broken.
 *
 * The press animation is 96 ms of scale, `OrbitMotion.TAP`. It exists because this button's whole failure
 * mode is a 2 s wait with no feedback — the ESP's connect timeout — so the press has to be acknowledged
 * on the frame it happens. The busy state then pulses the icon between two opacities at the RING cadence,
 * and its reduced-motion form is the dimmed icon standing still, which still reads as "working".
 */
@Composable
private fun WakeButton(
    linkUp: Boolean,
    onResult: (EspNotice) -> Unit,
    onMessage: (String) -> Unit,
) {
    val view = LocalView.current
    val ctx = LocalContext.current
    val c = Orbit.colors
    val scope = rememberCoroutineScope()
    var busy by remember { mutableStateOf(false) }
    var asking by remember { mutableStateOf(false) }
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()

    // 0.93, not 0.9: at 52dp the smaller figure reads as the button jumping rather than yielding.
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.93f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "wake-press",
    )
    // The busy pulse. `reducedMotion` is consulted directly rather than through `orbitSpec`, because a
    // *repeating* animation has no end state to snap to — the honest degrade is not to run it at all and
    // to leave the icon at the dim end, which is the still form of "working".
    val still = reducedMotion()
    val pulse by androidx.compose.animation.core.animateFloatAsState(
        targetValue = if (busy) 0.55f else 1f,
        animationSpec = if (busy && !still) {
            androidx.compose.animation.core.infiniteRepeatable(
                animation = androidx.compose.animation.core.tween(
                    OrbitMotion.RING, easing = OrbitMotion.EaseOutQuad,
                ),
                repeatMode = androidx.compose.animation.core.RepeatMode.Reverse,
            )
        } else {
            orbitSpec(OrbitMotion.TAP, overshoot = false)
        },
        label = "wake-busy",
    )

    Box(
        Modifier
            .scale(press)
            .size(52.dp)
            .background(if (busy) c.accentSoft else c.card, RoundedCornerShape(Orbit.radii.ring))
            .clickable(
                interactionSource = interactions,
                indication = LocalIndication.current,
                enabled = !busy,
            ) {
                if (linkUp) {
                    // Nothing is sent yet. The whole point of the dialog is that the press is not the act.
                    asking = true
                } else {
                    busy = true
                    scope.launch {
                        val r = EspLink.wake(ctx)
                        when (r) {
                            is EspLink.Result.Sent -> {
                                onMessage("Magic packet sent to the laptop's MAC by the ESP.")
                                onResult(espNotice(r, "Magic packet sent"))
                            }
                            // A refusal and an unreachable device are both standing facts about the
                            // network or the firmware, so both go to the card and neither gets a
                            // snackbar.
                            else -> onResult(espNotice(r, "Magic packet sent"))
                        }
                        busy = false
                    }
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(2.dp),
            modifier = Modifier.alpha(if (busy) pulse else 1f),
        ) {
            Icon(
                if (linkUp) OrbitIcons.Sleep else OrbitIcons.Wake,
                null,
                Modifier.size(20.dp),
                tint = if (busy) c.accentText else c.fg,
            )
            Text(
                when {
                    busy -> "…"
                    linkUp -> "SLEEP"
                    else -> "WAKE"
                },
                fontSize = 8.5f.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = 0.3f.sp,
                color = c.dim,
            )
        }
    }

    if (asking) {
        AlertDialog(
            onDismissRequest = { asking = false },
            title = { Text("Sleep the laptop?") },
            // Says what it costs, not just what it does. Suspending drops the link this app is talking
            // over, so every laptop-dependent thing on this screen goes quiet until it is woken — and
            // the button that wakes it is this same one, which is worth knowing before tapping.
            text = {
                Text(
                    "It suspends to RAM and this link drops. " +
                        "The same button becomes WAKE, which goes through the ESP.",
                )
            },
            confirmButton = {
                Text(
                    "Sleep",
                    color = Orbit.colors.warning,
                    fontWeight = FontWeight.Bold,
                    modifier = Modifier
                        .clickable {
                            asking = false
                            Haptic.confirm(view)
                            // `id`, not `command`: commands.rs keys its built-ins by id and drops
                            // anything it does not recognise without a word. See ShortcutRunActivity,
                            // where that exact mistake is recorded.
                            val sent = OrbitBus.offer(
                                OrbitCommands.PLUGIN,
                                buildJsonObject {
                                    put("op", "run")
                                    put("id", "suspend")
                                },
                            )
                            onMessage(
                                if (sent) "Asked the laptop to sleep."
                                else "Could not reach the laptop to ask it to sleep.",
                            )
                        }
                        .padding(horizontal = 12.dp, vertical = 8.dp),
                )
            },
            dismissButton = {
                Text(
                    "Cancel",
                    color = Orbit.colors.dim,
                    modifier = Modifier
                        .clickable { asking = false }
                        .padding(horizontal = 12.dp, vertical = 8.dp),
                )
            },
            containerColor = Orbit.colors.card,
        )
    }

}

// -------------------------------------------------------------------------------------------------
// Quick actions
// -------------------------------------------------------------------------------------------------

@Composable
private fun QuickActions(
    onMessage: (String) -> Unit,
    onOpenLights: () -> Unit,
    onOpenTrackpad: () -> Unit,
    /** Landscape: one row of six rather than two of three, so the grid is wider and shorter. */
    wide: Boolean,
) {
    val ctx = LocalContext.current

    // The system picker, and a note on why Orbit has one at all: `ShareActivity`'s header argues against
    // a picker, and it is right about the *interesting* sends — "share this photo from the gallery"
    // starts in the gallery. This tile is the other half: a send that starts here, from a phone the user
    // is already holding, which otherwise means opening a file manager to get back to Orbit. It hands
    // the URIs to the same service action the share sheet uses, with the same ClipData grant, so there
    // is one send path and not two.
    val pick = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenMultipleDocuments()
    ) { uris ->
        if (uris.isEmpty()) return@rememberLauncherForActivityResult
        sendFiles(ctx, uris, onMessage)
    }

    // Two rows of three in portrait, one row of six in landscape — wider and shorter, which is what a
    // 913dp-wide window wants. Declared as a list rather than as two hand-written layouts: the six tiles
    // and their handlers are identical either way, and duplicating them to change the wrapping is how two
    // copies come to disagree about what "Send file" does.
    val tiles: List<@Composable (Modifier) -> Unit> = listOf(
        // Mirror kept here deliberately: it lost its bottom-bar slot to Trackpad, and this tile is the
        // only remaining route to the laptop's screen from Home.
        { m ->
            Tile(OrbitIcons.Mirror, "Mirror", m) {
                // The laptop's screen shown here — the same entry point the old diagnostic screen called
                // "Show laptop screen". The other direction lives in More.
                ctx.startActivity(
                    Intent(ctx, MirrorOutActivity::class.java)
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                )
            }
        },
        // The Trackpad *tab*, not the standalone activity. The tab now embeds the real pad and carries a
        // full-screen button, so sending someone out to a separate task would hand them the same pad with
        // a back stack attached. The activity is still there and still works — it is reachable from the
        // diagnostic wall in More, and it is what a launcher shortcut would open.
        { m -> Tile(OrbitIcons.Trackpad, "Trackpad", m, onClick = onOpenTrackpad) },
        { m ->
            Tile(OrbitIcons.Scan, "Scan", m) {
                ctx.startActivity(
                    Intent(ctx, ScanActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                )
            }
        },
        { m ->
            Tile(OrbitIcons.SendFile, "Send file", m) { runCatching { pick.launch(arrayOf("*/*")) } }
        },
        // Goes to the Lights tab rather than firing a request and printing the reply in a snackbar, which
        // is what it used to do. The endpoint answers 404 on the shipped firmware, and "HTTP 404" flashing
        // past for four seconds explained nothing.
        { m -> Tile(OrbitIcons.Lights, "Lights", m, onClick = onOpenLights) },
        // Unlock, and it has this slot rather than Webcam because one of them works.
        //
        // Not on the mirror screen, which is where it lived first and was wrong: the reason to unlock
        // the laptop remotely is usually the trackpad, or a command, or simply that it is locked —
        // and needing to open a mirror in order to be offered an unlock is a detour through a feature
        // you did not want. Asked for exactly that way.
        //
        // Safe to press at any time: the daemon refuses it unless the screen is actually locked,
        // because the helper's Escape and Space would otherwise type a space into whatever has focus.
        //
        // (Webcam's tile was parked and explained itself in a paragraph; the reason is unchanged and
        // lives in docs/WORK_IN_PROGRESS.md — /dev/video9 belongs to OBS, PipeWire never re-probes
        // it, so Orbit needs its own loopback node before the phone's 29.5fps pipeline is usable.)
        { m ->
            Tile(OrbitIcons.Unlock, "Unlock", m) {
                val sent = OrbitBus.offer(
                    OrbitScreenMirror.PLUGIN,
                    buildJsonObject { put("op", "wake-greeter") },
                )
                onMessage(
                    if (sent) "Waking the laptop's login screen — approve the unlock on this phone."
                    else "Cannot reach the laptop.",
                )
            }
        },
    )

    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        for (row in tiles.chunked(if (wide) 6 else 3)) {
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                for (tile in row) tile(Modifier.weight(1f))
            }
        }
    }
}

/**
 * One launcher. 92dp tall, and the same 96 ms press as WAKE so every launchable thing on this screen
 * yields identically — one scale on a 92dp tile is a single transform node, no offscreen layer and nothing
 * to composite.
 */
@Composable
private fun Tile(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    label: String,
    modifier: Modifier = Modifier,
    wip: Boolean = false,
    onClick: () -> Unit,
) {
    val c = Orbit.colors
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.96f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "tile-press",
    )
    Column(
        modifier
            .scale(press)
            .height(92.dp)
            .background(c.card, RoundedCornerShape(Orbit.radii.card))
            .clickable(
                interactionSource = interactions,
                indication = LocalIndication.current,
                onClick = onClick,
            )
            // Dimmed as a whole, including the label, so it reads as one unavailable thing rather than a
            // normal tile with a badge.
            .alpha(if (wip) 0.5f else 1f),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(icon, null, Modifier.size(24.dp), tint = c.fg)
        Box(Modifier.height(7.dp))
        Text(label, fontSize = 12.5f.sp, fontWeight = FontWeight.Bold, color = c.fg)
        if (wip) {
            Text(
                "WIP",
                fontSize = 10.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = 0.6f.sp,
                // The semantic warning colour, undimmed by the alpha above only in meaning: it is the
                // same amber the laptop uses for "not working properly".
                color = c.warning,
            )
        }
    }
}

/** Hand the picked URIs to [OrbitService] exactly as `ShareActivity` does — extra *and* ClipData. */
private fun sendFiles(ctx: Context, uris: List<Uri>, onMessage: (String) -> Unit) {
    val forward = Intent(ctx, OrbitService::class.java).apply {
        action = OrbitService.ACTION_SEND_FILES
        putParcelableArrayListExtra(OrbitService.EXTRA_URIS, ArrayList(uris))
        // The extra is what the service reads; the ClipData is what carries the read grant to it.
        // Neither alone is enough — see ShareActivity's note on the URI permission problem.
        clipData = ClipData.newRawUri("orbit-pick", uris.first()).also { clip ->
            for (u in uris.drop(1)) clip.addItem(ClipData.Item(u))
        }
        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }
    runCatching { ctx.startForegroundService(forward) }
        .onSuccess {
            onMessage(if (uris.size == 1) "Sending to the laptop" else "Sending ${uris.size} files")
        }
        .onFailure { onMessage("Could not start the transfer: ${it.message}") }
}

// -------------------------------------------------------------------------------------------------
// The laptop's player
// -------------------------------------------------------------------------------------------------

/**
 * The player, or the absence of one — and the absence has a way out of it.
 *
 * `AnimatedVisibility` on both halves rather than an `AnimatedContent` crossfade: the two are different
 * heights (72dp against 60dp), and a crossfade between different heights either clips one of them or
 * animates the container's height *and* both opacities, which is three animations for one event. Two
 * visibilities that expand and shrink means the card *grows* out of the empty row, which is the same
 * "one object morphing" language the desktop island uses.
 */
@Composable
private fun MediaBlock(
    media: LaptopMedia,
    controls: LaptopMediaControls,
    onOpenSearch: () -> Unit,
    onOpenMedia: () -> Unit,
) {
    val now = media.nowPlaying

    if (now == null && media.needsNotificationAccess) {
        // One line, not a card with empty controls: the fix is a Settings screen four levels deep and
        // the only useful thing to say is which grant is missing.
        //
        // Only when there is *also* nothing to show. This used to return early on the grant alone, which
        // was right when the session was the only way to learn what the laptop was playing; the card now
        // comes off the wire (`DeskPlayers`), so a missing grant no longer costs the transport — it costs
        // the master volume level, and the volume row is where that is now said.
        Text(
            "Laptop media needs notification access — it is how Android lets Orbit read its own media " +
                "session. Grant it in More.",
            style = Orbit.type.metricSmall,
            modifier = Modifier.padding(horizontal = 4.dp),
        )
        return
    }

    // The last non-null snapshot, kept so the card still has a title and a playhead to draw during the
    // shrink — by then `media.nowPlaying` is already null and reading it directly would blank the text on
    // the first frame of the exit.
    //
    // Written during composition on purpose, and the guard is load-bearing. The first version of this was
    // `remember(now != null) { now }`, whose key does not change while a player exists — so the card
    // captured the *first* snapshot and then never updated. Measured on the device: the playhead sat at
    // 1:29 and the button stayed on Pause while `orbitctl dm` reported paused at 2:32. This form takes
    // every new value and writes nothing once it matches, so it settles in one extra pass.
    var last by remember { mutableStateOf<LaptopMedia.NowPlaying?>(null) }
    if (now != null && now != last) last = now

    AnimatedVisibility(
        visible = now != null,
        enter = expandVertically(orbitSpec(OrbitMotion.EXPAND)) +
            fadeIn(orbitSpec(OrbitMotion.EXPAND, overshoot = false)),
        exit = shrinkVertically(orbitSpec(OrbitMotion.MORPH)) +
            fadeOut(orbitSpec(OrbitMotion.TAP, overshoot = false)),
    ) {
        last?.let { MediaCard(it, controls, onOpenMedia) }
    }
    AnimatedVisibility(
        visible = now == null,
        enter = expandVertically(orbitSpec(OrbitMotion.EXPAND)) +
            fadeIn(orbitSpec(OrbitMotion.EXPAND, overshoot = false)),
        exit = shrinkVertically(orbitSpec(OrbitMotion.MORPH)) +
            fadeOut(orbitSpec(OrbitMotion.TAP, overshoot = false)),
    ) {
        NothingPlaying(onOpenSearch)
    }
}

/**
 * The compact "nothing playing" state.
 *
 * Deliberately smaller than the card it stands in for — 60dp against the player's 72 — so the screen
 * does not reserve controller-sized space for a controller that is not there. It carries exactly one
 * action, and that action is the whole reason this state exists rather than a void: search-and-play is
 * built and working on the laptop (`daemon/src/plugin/watch.rs`, `yt-dlp`, no API key), and there was no
 * route to it from the place where you notice nothing is playing.
 */
@Composable
private fun NothingPlaying(onOpenSearch: () -> Unit) {
    val c = Orbit.colors
    Row(
        Modifier
            .fillMaxWidth()
            .background(c.card, RoundedCornerShape(Orbit.radii.card))
            .padding(start = 16.dp, end = 10.dp, top = 10.dp, bottom = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(OrbitIcons.Note, null, Modifier.size(18.dp), tint = c.dim)
        Column(
            Modifier
                .weight(1f)
                .padding(horizontal = 12.dp),
            verticalArrangement = Arrangement.spacedBy(1.dp),
        ) {
            Text("Nothing playing on the laptop", fontSize = 13.5f.sp, color = c.fg, maxLines = 1)
            Text("no MPRIS player is running", style = Orbit.type.metricSmall, maxLines = 1)
        }
        // A pill, not a tile: it is an action that leaves this screen, and the design uses the fully
        // rounded radius for exactly that.
        Row(
            Modifier
                .background(c.accent, RoundedCornerShape(Orbit.radii.pill))
                .clickable(onClick = onOpenSearch)
                .padding(start = 14.dp, end = 11.dp, top = 9.dp, bottom = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(OrbitIcons.Search, null, Modifier.size(15.dp), tint = Color.White)
            Text("Find something", fontSize = 12.5f.sp, fontWeight = FontWeight.Bold, color = Color.White)
        }
    }
}

/**
 * The compact transport for whatever the laptop is playing, and the way through to the full one.
 *
 * `internal` because Media's big card and this one show the same state; the layouts differ because the
 * jobs differ. This is a glance and a pause — it sits between the quick actions and the clipboard, and
 * it must not take a screenful to say one title. The full transport, the draggable playhead and the
 * choice between sources are on the Media tab, which is where the whole row now leads.
 *
 * ## Why the row is tappable and the buttons still work
 *
 * The three transport buttons are laid over the row's own `clickable`, and Compose gives the press to
 * the innermost node that takes it — so a thumb on the pause button pauses, and a thumb anywhere else on
 * the row opens Media. That ordering is why the buttons do not need to opt out of the row's gesture.
 */
@Composable
internal fun MediaCard(
    now: LaptopMedia.NowPlaying,
    controls: LaptopMediaControls,
    onOpen: () -> Unit,
) {
    val c = Orbit.colors
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.985f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "mediacard-press",
    )
    Row(
        Modifier
            .scale(press)
            .fillMaxWidth()
            .background(c.card, RoundedCornerShape(Orbit.radii.card))
            .clickable(
                interactionSource = interactions,
                indication = LocalIndication.current,
                onClickLabel = "Open the Media tab",
                onClick = onOpen,
            )
            .padding(horizontal = 16.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // The same tile the large card draws, at 44dp instead of 76dp.
        //
        // This used to be a hand-rolled placeholder with a comment saying `deskmedia` sends no art
        // field. That was true once and stopped being true when the browser extension started
        // publishing per-tab artwork — but the claim existed in two places and only the large card's
        // copy was corrected, so the cover showed there and never here. Sharing the tile means it
        // cannot drift again.
        // Also where the cover takes off from when this card is tapped — see `ArtFlight.kt`.
        ArtTile(44.dp, now.art, Modifier.artFlightSource(now.art))

        Column(
            Modifier
                .weight(1f)
                .padding(horizontal = 13.dp),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Text(
                now.title,
                fontSize = 13.5f.sp,
                fontWeight = FontWeight.Bold,
                color = c.fg,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            // Thin, and only when there is a duration to be a fraction of. A full-width bar with
            // nothing behind it would claim the laptop had told us something it had not.
            //
            // Glides between the one-second ticks while the figure beside it steps — the user's call on
            // 2026-09-25; `rememberGlidingFraction` has the reasoning. Drawn, not laid out, so the glide
            // costs one small draw per frame and no recomposition of the card.
            if (now.durationMs > 0) {
                val glide = rememberGlidingFraction(now.positionMs, now.durationMs, now.playing)
                Box(
                    Modifier
                        .fillMaxWidth()
                        .height(3.dp)
                        .background(c.track, RoundedCornerShape(Orbit.radii.pill))
                        .drawBehind { drawFill(c.accent, glide.floatValue) },
                )
            }
            Text(
                buildString {
                    append(clock(now.positionMs))
                    if (now.durationMs > 0) append(" / ").append(clock(now.durationMs))
                    // The source's own name where the wire gave one, and the session's composed line —
                    // which already ends in that name — where it did not. Never both.
                    (now.appName ?: now.source)?.let { append(" · ").append(it) }
                },
                style = Orbit.type.metricSmall,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }

        // Three, not five. Previous and next are on the big card, because this row has ~150dp of width
        // left after a title and there is no arrangement of five 44dp targets that fits in it — and the
        // three here are the ones a glance is for. Each is gated by the same capability flag the big
        // card reads, so a control that is dim there is dim here.
        Row(verticalAlignment = Alignment.CenterVertically) {
            SkipButton(forward = false, enabled = now.canSeek, button = 44.dp, glyph = 19.dp) {
                controls.skip(forward = false)
            }
            PlayPauseButton(
                playing = now.playing,
                enabled = !now.playing || now.canPause,
                button = 48.dp,
                glyph = 19.dp,
            ) { controls.playPause() }
            SkipButton(forward = true, enabled = now.canSeek, button = 44.dp, glyph = 19.dp) {
                controls.skip(forward = true)
            }
            // Dismiss — and it is a *teardown*, not a hide.
            //
            // The card is the visible half of a MediaSession this phone publishes on the laptop's
            // behalf, and that session is what the volume keys bind to. A laptop that suspends stops
            // publishing rather than publishing "nothing playing", so the session can outlive the
            // thing it is a remote for: the card stays, and the keys go on driving a laptop that is
            // asleep. `onLinkLost` now catches that automatically; this is the button for when it is
            // stuck anyway, and it releases the session rather than hiding the row — hiding it would
            // leave the keys exactly where they were.
            val dismissCtx = LocalContext.current
            Box(
                Modifier
                    .size(36.dp)
                    .clip(RoundedCornerShape(Orbit.radii.pill))
                    .clickable {
                        // Stop the sound first, then tear the remote down — *"pressing it will stop
                        // that media"*. Withdrawing alone was not enough on a laptop that is awake:
                        // it republishes its state within a second and the card comes straight back,
                        // which looks like the button does nothing. Pausing removes the reason for
                        // the republish.
                        //
                        // Only when something is actually playing. On the case this exists for — a
                        // laptop that suspended mid-track — the link is down, there is nothing to
                        // pause, and the withdraw is the whole of the work.
                        if (now.playing) controls.playPause()
                        OrbitDeskMedia.dismiss(dismissCtx.applicationContext)
                    },
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    OrbitIcons.Dismiss,
                    contentDescription = "Dismiss the laptop's media and give the volume keys back",
                    Modifier.size(15.dp),
                    tint = c.dim,
                )
            }
        }
    }
}

/** `m:ss`, tabular, so the width does not change as the seconds tick. */
internal fun clock(ms: Long): String {
    val total = (ms / 1000).coerceAtLeast(0)
    val h = total / 3600
    val m = (total % 3600) / 60
    val s = total % 60
    return if (h > 0) "%d:%02d:%02d".format(h, m, s) else "%d:%02d".format(m, s)
}

// -------------------------------------------------------------------------------------------------
/**
 * Shortest gap between volume commands while a finger is moving.
 *
 * 70 ms is about fourteen a second: fast enough that the far end is audibly following the finger, slow
 * enough that it is not one command per frame. The bar itself is not throttled — it draws from the local
 * value, so the *control* stays at display rate while the *link* does not.
 */
private const val VOLUME_SEND_MS = 70L

// The laptop's volume
// -------------------------------------------------------------------------------------------------

/**
 * The laptop's master output.
 *
 * The slider is only drawn when the level is actually known, and [LaptopMedia.masterVolume] documents
 * why it sometimes is not: the figure reaches this phone as a remote-playback `VolumeProvider`, which
 * exists only while the laptop's volume slider is switched on — the choice now persisted in
 * `~/.config/orbit/volumekeys.json`, so it survives a daemon restart and is re-asserted on connect.
 * With it off, a slider here would have to open at a position it made up, and moving it would be the
 * first true thing it said. So the row says which switch is missing instead.
 */
@Composable
internal fun VolumeRow(media: LaptopMedia, controls: LaptopMediaControls) {
    val c = Orbit.colors
    // Shown whenever the laptop has reported a level — NOT gated on something playing.
    //
    // It used to be `media.nowPlaying != null`, because the level arrived as a media session's
    // VolumeProvider and so genuinely did not exist without a session. It no longer does
    // (`DeskPlayers.masterVolume`), and gating on a player was the visible half of the reported bug: the
    // system volume is the system's whether or not anything is playing, and a control for it that comes
    // and goes with playback is a control you cannot rely on.
    //
    // Still conditional, on the one thing that is genuinely unknowable: with `volumekeys` off the laptop
    // sends no level at all, and a slider would have to open at a position it invented.
    //
    // Wrapped in the same expand/shrink as the card above so the two arrive as one movement rather than
    // one growing while the other pops in.
    AnimatedVisibility(
        visible = media.masterVolume != null,
        enter = expandVertically(orbitSpec(OrbitMotion.EXPAND)) +
            fadeIn(orbitSpec(OrbitMotion.EXPAND, overshoot = false)),
        exit = shrinkVertically(orbitSpec(OrbitMotion.MORPH)) +
            fadeOut(orbitSpec(OrbitMotion.TAP, overshoot = false)),
    ) {
        Row(
            Modifier
                .fillMaxWidth()
                .background(c.card, RoundedCornerShape(Orbit.radii.card))
                .padding(start = 16.dp, end = 16.dp, top = 6.dp, bottom = 6.dp)
                .height(48.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            // ── The speaker taps to mute, and it is a real mute now ───────────────
            //
            // BACKLOG #62, and the half of it that lives on this phone. This used to drop the level to
            // zero and remember where it had been, because that was the only mute the wire could carry:
            // the laptop's volume reaches this phone as a remote-playback `VolumeProvider`, which has a
            // level and no mute bit. The cost of that was paid every time something else moved the level
            // in between — the remembered number was then wrong, and "unmute" put the volume somewhere
            // nobody had asked for.
            //
            // `mute` on the session protocol (`daemon/src/protocol/mute.rs`) is the fix, and it is the
            // *same op in both directions*: the laptop sends this exact body to mute the phone. So the
            // level is left alone, there is nothing to remember, and nothing to get wrong.
            //
            // The slider stays where it is while muted, deliberately — that is what distinguishes this
            // from the old behaviour at a glance. Moving it unmutes, because the daemon clears the
            // sink's mute when it sets a level; the wire then reports it and this follows.
            val lvl = media.masterVolume
            // `null` is the laptop not having said, which is an older daemon build or a sink that cannot
            // be read. Falling back to the level test there keeps the row working rather than showing a
            // dead glyph — but a real flag always outranks the guess, and only the flag can mute without
            // moving the level.
            val real = media.masterMuted
            val silenced = real ?: (lvl != null && lvl <= 0.001f)
            // Only for the fallback path. On the real path there is no level to put back.
            var restore by remember { mutableStateOf<Float?>(null) }
            Box(
                Modifier
                    .size(28.dp)
                    .clip(RoundedCornerShape(Orbit.radii.pill))
                    .clickable(enabled = lvl != null) {
                        // Absolute, not a toggle sent over the wire: what is sent is the state derived
                        // from what the user could see. The popup on the laptop and `orbitctl` can be
                        // looking at this at the same time, and a toggle resolves to whichever packet
                        // happened to arrive last.
                        if (real != null) {
                            controls.setMasterMute(!silenced)
                        } else if (silenced) {
                            controls.setMasterVolume(restore ?: 0.3f)
                            restore = null
                        } else {
                            restore = lvl
                            controls.setMasterVolume(0f)
                        }
                    },
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    // The two glyphs share their cone so they swap in place rather than reading as two
                    // different controls — the reason `SpeakerMuted` was drawn that way in #15.
                    if (silenced) OrbitIcons.SpeakerMuted else OrbitIcons.Speaker,
                    contentDescription = if (silenced) "Unmute the laptop" else "Mute the laptop",
                    Modifier.size(20.dp),
                    tint = if (silenced) c.accent else c.dim,
                )
            }
            Text(
                "Laptop volume",
                fontSize = 13.5f.sp,
                color = c.fg,
                modifier = Modifier.padding(start = 12.dp),
            )

            val level = media.masterVolume
            if (level == null) {
                Text(
                    // Two reasons the level can be missing, and they send the user to two different
                    // places. The card itself now comes off the wire, so it is here rather than in place
                    // of the card that a missing notification grant has to be named — otherwise this row
                    // would blame `volumekeys` for a switch that is already on.
                    if (media.needsNotificationAccess || !media.sessionAvailable) {
                        "not reported — Orbit needs notification access to read the level. Grant it in More."
                    } else {
                        "not reported — turn its slider on with `orbitctl dm volumekeys on`"
                    },
                    style = Orbit.type.metricSmall,
                    modifier = Modifier
                        .weight(1f)
                        .padding(start = 10.dp),
                    maxLines = 2,
                )
            } else {
                // Local while dragging *and for a moment after* — the "after" is the fix for the
                // reported "it goes back to the previous location and shows a slide animation coming to
                // the slided location".
                //
                // Dropping the local value at release was the bug. The laptop republishes its state after
                // every volume op, but that is a ~180 ms round trip away, so for the frames in between
                // `level` still held the level from before the drag: the thumb rendered there once, and
                // `Slider` animated from there to the new value. The gesture was fine; only the frame
                // after it was wrong.
                //
                // So the local value is held until the wire agrees with it, or until the hold outlives any
                // plausible reply — the same settle-or-expire rule
                // [DeskPlayers.optimisticPositionMs] uses for seeking, with that file's constants rather
                // than a second pair of numbers meaning the same thing.
                var held by remember { mutableStateOf<Float?>(null) }
                var dragging by remember { mutableStateOf(false) }
                val shown = held ?: level

                LaunchedEffect(dragging, held, level) {
                    // Mid-gesture there is nothing to settle: the finger, not the laptop, is the
                    // authority until it lifts.
                    if (dragging) return@LaunchedEffect
                    val target = held ?: return@LaunchedEffect
                    if (Math.abs(level - target) <= DeskPlayers.VOLUME_SETTLED) {
                        held = null
                        return@LaunchedEffect
                    }
                    delay(DeskPlayers.VOLUME_HOLD_MS)
                    held = null
                }
                // Capped, for the same reason the transport is centred: a slider stretched across a
                // 1300px landscape card is a worse control, not a better one — the thumb travels further
                // than the thumb-on-a-phone gesture that drives it, so fine adjustment gets harder as the
                // screen gets bigger. 220dp is about the widest a single-thumb drag stays comfortable.
                // Hand-drawn, not Material's `Slider`.
                //
                // M3's slider is not one bar. It draws an active track, a **gap**, a bar-shaped thumb,
                // another gap, an inactive track, and a stop-indicator dot at the far end — and those parts
                // are structural, not tintable. On this dark card that rendered as a filled pill, a floating
                // vertical bar, and then a separate grey track with a stray dot sitting in it, which is what
                // the user was seeing as broken. Recolouring cannot fix it; the anatomy is the problem.
                //
                // Everything else in this app draws its own bar for exactly this reason — the strip's
                // brightness and each player's volume already do. This now matches them.
                // One shared bar now — see [OrbitTrack] for why it has no thumb and why the whole
                // width is live. The local-value-until-the-wire-agrees logic above is unchanged; only
                // the drawing moved out.
                // ── The bar is local; the wire is throttled ────────────────────────
                //
                // `onChange` fires on the press and on every movement, which is what makes the bar
                // track the finger — but sending each one is sixty volume commands a second at the far
                // end, each answered by a state packet that this row then has to reconcile. The drag
                // felt like it was arguing with something because it was.
                //
                // So the *drawing* follows the finger with no delay (via `held`), and the wire gets one
                // command per [VOLUME_SEND_MS] plus, always, the final value on release. The release
                // send is the one that must never be skipped: it is what makes where you let go the
                // level that sticks.
                var lastSentAt by remember { mutableLongStateOf(0L) }
                OrbitTrack(
                    value = shown,
                    modifier = Modifier
                        .weight(1f, fill = false)
                        .widthIn(max = 220.dp)
                        .padding(start = 10.dp),
                    onChange = { v ->
                        dragging = true
                        held = v
                        val now = System.currentTimeMillis()
                        if (now - lastSentAt >= VOLUME_SEND_MS) {
                            lastSentAt = now
                            controls.setMasterVolume(v)
                        }
                    },
                    onCommit = { v ->
                        dragging = false
                        held = v
                        lastSentAt = System.currentTimeMillis()
                        controls.setMasterVolume(v)
                    },
                )
                // The percentage is gone on purpose. It existed because the old bar was hard to read
                // — a 5 dp line with a thumb on it — so a number had to say what the graphic could not.
                // A 14 dp bar whose fill *is* the level says it already, and the 38 dp column the
                // number reserved is 38 dp the bar now uses instead. Asked for once the control worked:
                // *"you may not show the percentage of the volume if the ui functionsa nd react well."*
            }

            // Route the laptop's sound to this phone.
            //
            // In this row rather than anywhere else because this row is already where the laptop's
            // sound is managed — mute on the left, level in the middle, destination on the right — so
            // it needs no label to explain itself.
            //
            // It is a *separate* control from stealth on purpose, and that separation was asked for:
            // hiding the screen should not conscript the phone's battery and data without being
            // asked. But the two belong together in use, because stealth mutes the speakers and this
            // is where the sound goes instead.
            val routed by OrbitDeskAudio.routed.collectAsState()
            Box(
                Modifier
                    .size(34.dp)
                    .clip(RoundedCornerShape(Orbit.radii.pill))
                    .clickable {
                        // `routed` is this phone's own view of whether it is playing, kept in step by
                        // OrbitDeskAudio itself — so a stream that ended on its own (audio focus lost
                        // to a call, the link dropping) leaves this button up rather than stuck down.
                        if (routed) OrbitDeskAudio.release() else OrbitDeskAudio.request()
                    },
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    OrbitIcons.Headphones,
                    contentDescription =
                        if (routed) "Stop playing the laptop's sound here"
                        else "Play the laptop's sound on this phone",
                    Modifier.size(19.dp),
                    tint = if (routed) c.accent else c.dim,
                )
            }
        }
    }
}

// -------------------------------------------------------------------------------------------------
// Clipboard
// -------------------------------------------------------------------------------------------------

/**
 * What has crossed over — the section that replaced the Clip tab.
 *
 * A destination in the bottom bar cost one of five slots and held four short strings; the light switches
 * needed a slot and have a whole device behind them. See [ClipHistory] for where the rows come from and
 * why the list is honest about being partial.
 */
@Composable
private fun ClipboardSection(onMessage: (String) -> Unit) {
    val ctx = LocalContext.current
    val c = Orbit.colors
    val entries = ClipHistory.watch()

    Text(
        "CLIPBOARD",
        style = Orbit.type.section,
        modifier = Modifier.padding(start = 4.dp, top = 4.dp),
    )
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (entries.isEmpty()) {
            Text(
                "Nothing seen yet. Copies made on the laptop land here with no tap; copies made in " +
                    "other apps on this phone only appear while Orbit is on screen, because Android 13 " +
                    "lets the focused app read the clipboard and nobody else.",
                style = Orbit.type.metricSmall,
                modifier = Modifier.padding(horizontal = 4.dp),
            )
        }
        for (entry in entries) {
            ClipRow(
                entry,
                onTap = {
                    onMessage(
                        if (ClipHistory.recopy(ctx, entry)) "On the clipboard — paste it anywhere"
                        else "Android would not let Orbit set the clipboard"
                    )
                },
                onDismiss = { ClipHistory.dismiss(entry) },
            )
        }
        if (entries.isNotEmpty()) {
            Text(
                // Kept next to a non-empty list too, because a short list looks like a complete one.
                "Only what Orbit could see: Android 13 refuses a clipboard read to any app that is not " +
                    "in front.",
                style = Orbit.type.metricSmall,
                color = c.dim,
                modifier = Modifier.padding(horizontal = 4.dp),
            )
        }
    }
}

@Composable
private fun ClipRow(
    entry: ClipHistory.Entry,
    onTap: () -> Unit,
    onDismiss: () -> Unit,
) {
    val c = Orbit.colors
    Row(
        Modifier
            .fillMaxWidth()
            .background(c.card, RoundedCornerShape(Orbit.radii.tile))
            .clickable(onClick = onTap)
            .padding(horizontal = 13.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // The one bit of colour on the row, and it carries the only fact a glance needs: which way it
        // came. Accent for the laptop, because accent means "the other machine" everywhere else here.
        Box(
            Modifier
                .size(6.dp)
                .background(
                    if (entry.fromLaptop) c.accent else c.dim,
                    RoundedCornerShape(Orbit.radii.pill),
                )
        )
        Column(
            Modifier
                .weight(1f)
                .padding(start = 11.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                entry.text,
                fontSize = 13.sp,
                color = c.fg,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                "${entry.source} · ${sinceLabel(entry.atElapsedMs)}",
                style = Orbit.type.metricSmall,
                maxLines = 1,
            )
        }
        // Its own clickable, and a real 40dp target rather than a 16dp glyph with a hit box drawn on it.
        // Placed after the text column so it never moves: a dismiss that shifts position between rows of
        // different heights is how the wrong entry gets dropped.
        Box(
            Modifier
                .size(40.dp)
                .clickable(onClick = onDismiss),
            contentAlignment = Alignment.Center,
        ) {
            Icon(OrbitIcons.Close, "Remove from history", Modifier.size(17.dp), tint = c.dim)
        }
    }
}
