package dev.orbit.companion.ui

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.scale
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.platform.LocalDensity
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.companion.OrbitClient
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

/**
 * The five destinations, the pager that holds them and the bar that tracks it.
 *
 * ## What changed, and why these five
 *
 * Mirror and Clip were destinations and are not any more. Mirror is one tap from Home's quick actions and
 * always was; Clip was a whole slot for a list of four short strings, and is now a section on Home
 * ([ClipHistory]). What replaced them is what the phone is actually held up to do: the room's [LightsScreen]
 * and a usable [TrackpadScreen]. Nothing became unreachable — the diagnostic wall, both mirror directions
 * and the webcam note all still live where they lived.
 *
 * ## Why a pager and still a plain index
 *
 * `navigation-compose` would add a dependency, a graph and a back stack to express five peers with no
 * hierarchy between them — Material is explicit that switching tabs is not a back-stack push. The pager
 * needs a page index anyway, and `PagerState` is itself `rememberSaveable`, so a configuration change or
 * a process death with saved state still comes back on the page the user was on.
 *
 * ## The two things a pager gets wrong if you let it
 *
 *  * **A page that wants horizontal drags.** [TrackpadScreen] embeds the real pad, so a rightward drag on
 *    it has to move the laptop's pointer rather than flick to the next tab. `TrackpadPad` settles that at
 *    the source — `requestDisallowInterceptTouchEvent(true)` on every ACTION_DOWN, which Compose forwards
 *    — so a touch that starts on the pad belongs to the pad, and everything around it still swipes.
 *  * **A bar that lags the visible page.** The pill's position is read from
 *    `currentPage + currentPageOffsetFraction` *in the layout phase*, so it is under the thumb frame for
 *    frame rather than catching up after the settle. See [NavBar].
 */
private enum class Tab(
    val label: String,
    val title: String,
    val icon: ImageVector,
) {
    HOME("Home", "Orbit", OrbitIcons.Home),
    MEDIA("Media", "Media", OrbitIcons.Media),
    TRACKPAD("Trackpad", "Trackpad", OrbitIcons.Trackpad),
    LIGHTS("Lights", "Lights", OrbitIcons.Lights),
    MORE("More", "Settings", OrbitIcons.More),
}

@Composable
fun OrbitApp(client: OrbitClient) {
    val c = Orbit.colors
    val tabs = Tab.entries
    val pager = rememberPagerState(initialPage = Tab.HOME.ordinal) { tabs.size }
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val still = reducedMotion()

    // Bumped when Home's "Find something" button sends the user to Media, and read there to focus the
    // search field. A counter rather than a boolean, so two presses in a row both land — a boolean would
    // already be true the second time and the field would not take focus again.
    var searchFocusRequest by rememberSaveable { mutableIntStateOf(0) }

    // ── Probe the two ESPs directly, independently of the laptop ─────────────
    //
    // App-wide rather than per-screen, because the status rings live in the top bar of *every* tab and
    // their whole purpose is answering "is that thing there" before you go looking for it.
    //
    // `repeatOnLifecycle(RESUMED)` and not a bare `LaunchedEffect`: composition survives the app being
    // backgrounded and the lifecycle does not, so a bare effect would keep polling two microcontrollers
    // from a phone in a pocket. Same reasoning as the room poll in `Lights.kt`.
    val ctx = LocalContext.current
    val owner = LocalLifecycleOwner.current
    LaunchedEffect(owner) {
        owner.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            while (true) {
                dev.orbit.companion.OrbitDirect.probe(ctx)
                kotlinx.coroutines.delay(dev.orbit.companion.OrbitDirect.POLL_MS)
            }
        }
    }

    // The trackpad's full-screen mode. A flag on this composition rather than a second Activity: an
    // Activity handover pauses this one, and a pause releases the pad's held button — so entering full
    // screen mid-drag would drop the drag. See [TrackpadFullScreen].
    var padFullScreen by rememberSaveable { mutableStateOf(false) }

    // One poller for the whole app: the app bar's subtitle and Home's status card are the same two
    // facts, and measuring them twice would double the round-trip probe for no gain.
    val facts = rememberLinkFacts()

    // The keyboard, on the same route as the full-screen pad and for the same reason: it has to replace
    // the Scaffold rather than draw inside a page of it, or the navigation rail stays visible beside it.
    // `rememberSaveable`, so turning the phone — which this screen *requests* — does not close it.
    var keyboardOpen by rememberSaveable { mutableStateOf(false) }
    if (keyboardOpen) {
        TrackpadKeyboardScreen(onClose = { keyboardOpen = false })
        return
    }

    if (padFullScreen) {
        // Returned early, so the Scaffold and both bars are not composed at all. Hiding them with
        // `visible = false` would leave the pad the same size it had on the tab, which is the one thing
        // full screen exists to change.
        TrackpadFullScreen(onClose = { padFullScreen = false })
        return
    }

    val goTo: (Tab) -> Unit = { t ->
        scope.launch {
            // Animated when the user tapped a tab, instant under reduced motion — the destination is the
            // same either way, which is the contract `Motion.kt` inherits from the desktop's `spring()`.
            if (still) pager.scrollToPage(t.ordinal) else pager.animateScrollToPage(t.ordinal)
        }
    }

    val onMessage: (String) -> Unit = { text ->
        scope.launch {
            // Long, because most of these messages are a reason rather than a confirmation. The two-line
            // ESP refusal that used to need this is now an InlineNotice on the card that caused it, so
            // what is left here is genuinely transient: a send starting, a clip copied, a video opening.
            snackbar.currentSnackbarData?.dismiss()
            snackbar.showSnackbar(text, duration = SnackbarDuration.Long)
        }
    }

    // Discrete, and deliberately not the continuous position: this drives the title and the icon tints,
    // and recomposing five items plus a title on every frame of a drag would be the frame cost the pill
    // is written to avoid. `currentPage` is the page nearest the snap, so it flips at the midpoint —
    // which is exactly when the pill has crossed to the new item too.
    val current by remember { derivedStateOf { tabs[pager.currentPage] } }

    // Home's cover becoming Media's. One per shell, provided to both pages and drawn above them.
    val artFlight = remember { ArtFlight() }

    // The whole frame changes on orientation rather than only shifting: see [NavStrip] and [AppBar].
    // Measured on the window rather than read from `Configuration.orientation`, because what the layout
    // actually needs to know is which dimension is larger — a multi-window or folded state can be short
    // and wide without the configuration calling itself landscape.
    CompositionLocalProvider(LocalArtFlight provides artFlight) {
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val wide = maxWidth > maxHeight
        val position = { pager.currentPage + pager.currentPageOffsetFraction }

        Scaffold(
            containerColor = c.surface,
            snackbarHost = { SnackbarHost(snackbar) },
            topBar = { AppBar(current, facts, still, wide, onSettings = { goTo(Tab.MORE) }) },
            // In landscape the destinations move to a rail on the start edge, so there is no bottom bar
            // at all — see the rail's own note for why start rather than end.
            bottomBar = {
                if (!wide) {
                    NavStrip(NavAxis.BOTTOM, tabs, current, position, goTo)
                }
            },
        ) { pad ->
            val pages: @Composable (Modifier) -> Unit = { m ->
                HorizontalPager(
                    state = pager,
                    modifier = m,
                    // Keyed on the destination's name, not its index, so a page's state follows its
                    // destination if the order ever changes. A String rather than the enum itself because
                    // the pager puts this key in the saved-state registry, and a Bundle can hold a String
                    // with no argument about it.
                    key = { tabs[it].name },
                ) { page ->
                    when (tabs[page]) {
                        Tab.HOME -> HomeScreen(
                            facts = facts,
                            wide = wide,
                            onMessage = onMessage,
                            onOpenSearch = {
                                searchFocusRequest += 1
                                goTo(Tab.MEDIA)
                            },
                            // The same page scroll, without the focus counter. Tapping what is playing is
                            // a request to see the full transport, not to type — see `HomeScreen`.
                            //
                            // The cover flies from this card to Media's while the page slides, unless
                            // motion is reduced — then it is the plain scroll it always was.
                            onOpenMedia = {
                                if (!still) {
                                    artFlight.start(scope) { !pager.isScrollInProgress }
                                }
                                goTo(Tab.MEDIA)
                            },
                            onOpenLights = { goTo(Tab.LIGHTS) },
                            onOpenTrackpad = { goTo(Tab.TRACKPAD) },
                        )
                        Tab.MEDIA -> MediaScreen(searchFocusRequest, onMessage)
                        Tab.TRACKPAD -> TrackpadScreen(
                            onFullScreen = { padFullScreen = true },
                            onKeyboard = { keyboardOpen = true },
                        )
                        Tab.LIGHTS -> LightsScreen()
                        Tab.MORE -> SettingsScreen(client, facts, onMessage)
                    }
                }
            }

            if (wide) {
                Row(Modifier.padding(pad).fillMaxSize()) {
                    NavStrip(NavAxis.RAIL, tabs, current, position, goTo)
                    pages(Modifier.weight(1f).fillMaxHeight())
                }
            } else {
                pages(Modifier.padding(pad).fillMaxSize())
            }
        }
        // Last, so it draws over the pager, the bars and the snackbar for the ~400 ms it exists.
        ArtFlightOverlay(artFlight)
    }
    }
}

/**
 * Title and one live subtitle. No gear-shaped decoration: the button opens the tab it looks like.
 *
 * The title and subtitle cross-fade upward on a destination change. It is the one page-transition
 * flourish on the screen, and it is here rather than on the pages themselves for a measured reason: a
 * per-page `graphicsLayer` (for a fade or a parallax) forces each visible page into an offscreen buffer
 * for the whole drag, which on this device's GPU is two full-screen re-composites every frame. Two lines
 * of text moving 14dp costs nothing, and it is the part of the screen a reader is looking at when they
 * arrive.
 */
@Composable
private fun AppBar(
    tab: Tab,
    facts: LinkFacts,
    still: Boolean,
    /** Landscape. The bar folds to one line, because there are only ~411dp of height to spend. */
    wide: Boolean,
    onSettings: () -> Unit,
) {
    val c = Orbit.colors
    // Hoisted out of `transitionSpec`, which is not a composable lambda — `orbitSpec` is, because it reads
    // the live reduced-motion setting. Building them here also means one spec object per recomposition of
    // the bar rather than one per transition.
    val slide = orbitSpec<IntOffset>(OrbitMotion.MORPH)
    val fadeInSpec = orbitSpec<Float>(OrbitMotion.MORPH, overshoot = false)
    val fadeOutSpec = orbitSpec<Float>(OrbitMotion.TAP, overshoot = false)

    Row(
        Modifier
            .fillMaxWidth()
            .padding(
                start = 22.dp,
                end = 22.dp,
                // 10/8 against 22/14: the tall block costs 112dp of a 411dp landscape window, which is a
                // quarter of the height for two lines of text. Folding them onto one line gets it to 48.
                top = if (wide) 10.dp else 22.dp,
                bottom = if (wide) 8.dp else 14.dp,
            ),
        verticalAlignment = if (wide) Alignment.CenterVertically else Alignment.Bottom,
    ) {
        AnimatedContent(
            targetState = tab,
            modifier = Modifier.weight(1f),
            transitionSpec = {
                if (still) {
                    // The still form. Not "no transition" — the swap still happens, and both specs are
                    // `snap()` under reduced motion, so it lands in one frame with the new text in place.
                    fadeIn(fadeInSpec) togetherWith fadeOut(fadeOutSpec)
                } else {
                    // Down-and-in against up-and-out, so the two titles read as a wheel turning rather
                    // than one dissolving into the other. A third of the block's height, which is enough
                    // to be a nudge and not enough to be a flight.
                    (slideInVertically(slide) { it / 3 } + fadeIn(fadeInSpec)) togetherWith
                        (slideOutVertically(slide) { -it / 3 } + fadeOut(fadeOutSpec))
                }
            },
            label = "appbar-title",
        ) { t ->
            if (wide) {
                // One line, and the subtitle keeps its own style rather than being merged into the
                // title's: it is a live fact and the title is a label, and they should not read as one
                // sentence just because they share a row.
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(t.title, fontSize = 19.sp, fontWeight = FontWeight.Bold, color = c.fg)
                    Text(
                        subtitle(t, facts),
                        style = Orbit.type.metricSmall,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.padding(start = 10.dp),
                    )
                }
            } else {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(t.title, fontSize = 25.sp, fontWeight = FontWeight.Bold, color = c.fg)
                    Text(subtitle(t, facts), style = Orbit.type.metricSmall)
                }
            }
        }
        // ── the traffic-light rings ──────────────────────────────────────────
        //
        // `null` means *unknown*, and the distinction matters: with the laptop link down the phone has no
        // way to know what the two ESPs are doing, so claiming either is offline would be inventing a
        // fact. See `StatusRings`.
        val room by dev.orbit.companion.OrbitRoom.room.collectAsState()
        // The phone's own probe first, the daemon's opinion only as a fallback.
        //
        // This is the whole point of the change, and the bug it fixes was mine: both ESP rings were gated
        // on `facts.up`, so a sleeping laptop turned two perfectly healthy devices grey and stopped their
        // motion. *"it completely stop motion of all ring if only my laptop is down nbut the esp is up.
        // again i am telling you, i want my laptoa nd esp8266 and esp32 to be independent."*
        //
        // A direct probe answers from where the user is standing and needs no laptop at all, so a laptop
        // outage now shows as exactly one red ring. The daemon's view is still consulted when the phone has
        // not probed — off Wi-Fi, or in the first few seconds after launch — because it is better than
        // nothing and it is honestly labelled as `null` when it is not known.
        val directEsp by dev.orbit.companion.OrbitDirect.esp.collectAsState()
        val directStrip by dev.orbit.companion.OrbitDirect.strip.collectAsState()
        val roomUp: Boolean? = directEsp ?: if (facts.up) room.espReachable else null
        // Freshness only, and **never** `stripLive`.
        //
        // `stripLive` was included here on the reasoning that streaming proves the strip is alive. It does
        // not, for two compounding reasons. The flag is read from the strip's *own* `/json/info`, so it can
        // only ever be a memory of an earlier answer — and the retention added to `OrbitRoom` deliberately
        // keeps the last known value when the strip goes silent, which is right for a colour and wrong for
        // a heartbeat. Together they produced a ring that stayed green with the strip **switched off at the
        // wall**: reported as *"i turned off the power and waitied 5-7 seconds, and nothign happened, the
        // traffic ring didnt react."* That false green was worse than the false red it was meant to avoid.
        //
        // So: answered recently is online, and anything else is *unknown* rather than offline. During
        // ambient streaming the strip's HTTP server does stop answering intermittently, so this will show
        // grey at times when the strip is in fact fine — that is an honest "I cannot tell", and it is the
        // correct thing to show until the daemon grows a liveness probe that survives streaming (a slow
        // ICMP or TCP check, independent of the busy web server; being added separately).
        // Same precedence. Note the daemon fallback can only ever say `true` or "don't know": it cannot
        // distinguish a busy strip from an absent one, which is exactly what the direct probe is for.
        val stripUp: Boolean? =
            directStrip ?: if (facts.up && room.stripAnswering) true else null

        // Paired in their own centre-aligned Row: the app bar is `Alignment.Bottom` in portrait, so a
        // label left as a direct child sat level with the baseline of the title rather than with the
        // middle of the rings. *"the text should be centered and in alignment with the centre of the
        // ring"* — this is the only arrangement where that is true regardless of how tall the title
        // block happens to be.
        Row(verticalAlignment = Alignment.CenterVertically) {
        StatusRingLabel(facts.up, stripUp, roomUp)
        StatusRings(
            link = facts.up,
            strip = stripUp,
            room = roomUp,
            modifier = Modifier.size(if (wide) 56.dp else 64.dp),
        ) {
            Box(
                Modifier
                    .size(if (wide) 40.dp else 48.dp)
                    .background(c.chip, RoundedCornerShape(Orbit.radii.pill))
                    .clickable(onClick = onSettings),
                contentAlignment = Alignment.Center,
            ) {
                Icon(OrbitIcons.Settings, "Settings", Modifier.size(21.dp), tint = c.fg)
            }
        }
        }
    }
}

/** Every subtitle is a fact or an absence. None of them is a slogan. */
private fun subtitle(tab: Tab, facts: LinkFacts): String = when (tab) {
    Tab.HOME -> when {
        facts.up -> "linked to ${facts.laptopName} · ${facts.transport.label}"
        facts.paired -> "${facts.laptopName} is not answering"
        else -> "no laptop paired yet"
    }
    Tab.MEDIA -> "what is on, and what to put on"
    Tab.TRACKPAD -> "the laptop's pointer, ~5ms away"
    // No longer read-only: `plugin::lights` carries relays, fan, dimmer, AC and the strip both ways.
    Tab.LIGHTS -> "lights, fan, AC and the strip"
    Tab.MORE -> "settings and permissions"
}

/**
 * The five destinations, as a bottom bar in portrait and a start-edge rail in landscape.
 *
 * ## Why one hand-built strip and not `NavigationBar` + `NavigationRail`
 *
 * Material's two components would be less code, and they were tried. Both draw their indicator **per
 * item** and cross-fade between them, so the pill dies on one tab and is born on the next. The desktop
 * island's whole visual argument is that a thing changes shape rather than being replaced (`island.js`:
 * "the pill *morphs* between states; it never pops"), and a pill that travels is that argument applied to
 * five destinations. Using the stock components would also have meant the pill *travelling* in portrait
 * and *popping* in landscape, which is the one thing that would actually look homemade.
 *
 * What is taken from Material is its **metrics**, because those are what make an adaptive layout look
 * native: the bottom bar is 64dp with a 64×32 indicator, and the rail is 80dp wide with a 56×32 one and
 * its items stacked. Those are the spec's numbers, not invented ones.
 *
 * ## Why the rail is on the start edge
 *
 * Three reasons, and the first is the one that decided it: in landscape the trackpad is on the right, so
 * a rail on the end edge would put navigation and the pad under the same thumb, competing for exactly the
 * space the pad most needs. Second, in a two-handed landscape grip the right thumb does the work — the
 * pad, scrolling, precision — while the left is well suited to infrequent discrete taps, and parking the
 * dominant thumb on tab switching wastes it. Third, `start` rather than a literal left costs nothing today
 * and is simply correct in an RTL locale, which is why the layout uses `Row` order rather than absolute
 * alignment.
 *
 * ## How the pill keeps up with the finger
 *
 * [position] is a lambda, not a value, and it is called inside `Modifier.offset { … }` — the deferred
 * form, which runs in the **layout** phase. Reading `currentPageOffsetFraction` there means a drag
 * invalidates layout only: no recomposition of the five items, and the pill is where the page is on the
 * frame it is drawn. Reading the same value in composition would recompose the whole strip 60 times a
 * second for a translation. This is what stops the selection lagging behind the visible page.
 */
private enum class NavAxis { BOTTOM, RAIL }

/**
 * Height of the selection pill, shared by the strip that draws it and the item that sits on it.
 *
 * One definition because two would drift, and the failure is silent: the pill is painted by the strip and
 * the icon is centred by the item, so a mismatch does not fail to compile — it just puts the icon off the
 * pill's centre by half the difference.
 */
private fun navPillHeight(rail: Boolean) = if (rail) 40.dp else 32.dp

@Composable
private fun NavStrip(
    axis: NavAxis,
    tabs: List<Tab>,
    current: Tab,
    position: () -> Float,
    onSelect: (Tab) -> Unit,
) {
    val c = Orbit.colors
    val density = LocalDensity.current
    val rail = axis == NavAxis.RAIL
    // Material's indicator sizes: 64×32 in a bottom bar, 56×32 in a rail. The desktop panel's own pill is
    // 60×32, which is why these look like the same object on both surfaces.
    val pillW = if (rail) 56.dp else 64.dp
    // Taller in the rail, and this is a departure from Material's 56x32 on purpose.
    //
    // A rail slot in landscape is about 72dp tall — 411dp of height, less the 48dp app bar, over five
    // destinations. A 32dp indicator in a 72dp slot reads as a small tablet floating in space, which is
    // what came back as "the selected screen highlight looks small in height". The bottom bar has the same
    // 32dp pill and looks right because its whole bar is 64dp, so the pill occupies half of it.
    //
    // 48dp restores that proportion — two thirds of the slot, the same relationship the bottom bar has —
    // and still leaves 12dp of clear space above and below so consecutive items never look joined.
    val pillH = navPillHeight(rail)

    BoxWithConstraints(
        Modifier
            .background(c.surface)
            .then(if (rail) Modifier.width(80.dp).fillMaxHeight() else Modifier.fillMaxWidth().height(64.dp))
    ) {
        // The slot is the whole extent divided by five, along whichever axis the strip runs.
        val slotPx = with(density) { (if (rail) maxHeight else maxWidth).toPx() } / tabs.size
        val pillPx = with(density) { (if (rail) pillH else pillW).toPx() }

        Box(
            Modifier
                .offset {
                    // Centred in the slot the page is currently over — including a fractional slot, which
                    // is what makes it travel rather than jump.
                    val d = (slotPx * position() + (slotPx - pillPx) / 2f).roundToInt()
                    if (rail) IntOffset(0, d) else IntOffset(d, 0)
                }
                // The cross-axis inset. In the bottom bar the pill sits 8dp below the top edge, level with
                // the icon; in the rail it is centred in the 80dp width.
                .then(
                    if (rail) Modifier.padding(horizontal = (80.dp - pillW) / 2)
                    else Modifier.offset(y = 8.dp)
                )
                .size(pillW, pillH)
                .background(c.accentSoft, RoundedCornerShape(Orbit.radii.pill))
        )

        if (rail) {
            Column(Modifier.fillMaxHeight()) {
                for (t in tabs) {
                    NavItem(t, t == current, rail, Modifier.weight(1f).fillMaxWidth()) { onSelect(t) }
                }
            }
        } else {
            Row(Modifier.fillMaxWidth()) {
                for (t in tabs) {
                    NavItem(t, t == current, rail, Modifier.weight(1f).fillMaxHeight()) { onSelect(t) }
                }
            }
        }
    }
}

@Composable
private fun NavItem(
    tab: Tab,
    selected: Boolean,
    rail: Boolean,
    modifier: Modifier,
    onClick: () -> Unit,
) {
    val c = Orbit.colors
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.9f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "nav-press",
    )
    // Tinted over MORPH so the colour hand-off and the pill's arrival finish together. The lerp is
    // between two tokens rather than an alpha, because the dim and the accent are different hues and
    // fading one out through the background would pass through grey.
    val tint by androidx.compose.animation.animateColorAsState(
        targetValue = if (selected) c.accentText else c.dim,
        animationSpec = orbitSpec(OrbitMotion.MORPH, overshoot = false),
        label = "nav-tint",
    )

    Column(
        modifier
            .clickable(
                interactionSource = interactions,
                // No ripple: the pill *is* the selection feedback, and a circular ripple sitting on top
                // of it made the two read as two different indicators.
                indication = null,
                role = Role.Tab,
                onClick = onClick,
            ),
        // The rail centres its item in a 5-way split of the height, so the icon lands on the pill wherever
        // the slot happens to be; the bottom bar pins its icon to the top, where the pill's 8dp inset is.
        verticalArrangement = if (rail) Arrangement.Center else Arrangement.Top,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Box(
            // Matched to the pill, not fixed at 32dp: the pill is drawn behind this box, so a box shorter
            // than the pill puts the icon above the pill's centre rather than in it.
            Modifier.height(navPillHeight(rail))
                .then(if (rail) Modifier else Modifier.padding(top = 8.dp)),
            contentAlignment = Alignment.Center,
        ) {
            Icon(tab.icon, null, Modifier.size(21.dp).scale(press), tint = tint)
        }
        Text(
            tab.label,
            fontSize = 11.sp,
            fontWeight = FontWeight.Bold,
            color = tint,
            modifier = Modifier.padding(top = 4.dp),
            maxLines = 1,
        )
    }
}
