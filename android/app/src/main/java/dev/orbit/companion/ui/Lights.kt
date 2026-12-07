package dev.orbit.companion.ui

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.ui.platform.LocalView
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.absoluteOffset
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.collectAsState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Outline
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathOperation
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import android.os.Build
import androidx.compose.ui.draw.blur
import androidx.compose.ui.graphics.Color
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle
import dev.orbit.companion.OrbitRoom
import kotlinx.coroutines.launch

/**
 * The room: lights, fan, dimmer, air conditioner and the LED strip.
 *
 * ## This screen used to be read-only, and both reasons it was have gone
 *
 * The previous version of this file argued, correctly for its time, that switches did not belong here.
 * Both of its premises have since changed, and it is worth recording which, because neither changed by
 * accident:
 *
 * 1. **"A second client would defeat the brownout guard."** True, and still true — relays must not latch
 *    on the same millisecond, and `integration::esp` spaces every relay command by the firmware's own
 *    stagger. The old screen therefore talked to the ESP *directly over HTTP*, which is exactly the second
 *    client that argument warns about, and so it could only make calls the firmware classifies as
 *    `Actuation::None`. This version sends nothing to the ESP at all: every control goes to the daemon's
 *    `lights` plugin, which puts it in the one queue that knows about the stagger. The hazard is not
 *    tolerated here, it is routed around.
 * 2. **"`/api/state` answers 404 on the shipped firmware."** It no longer does. The unit at
 *    192.168.1.20 answers `{"src":"measured","relays":[1,0,1],"fan":2,...}`, so absolute control is
 *    meaningful — "turn the light on" instead of "flip whatever it currently is".
 *
 * Going through the daemon buys two more things the direct-HTTP version could not have. It works from
 * anywhere the phone can reach the *laptop*, not only on the ESP's own Wi-Fi. And the ESP has **no
 * authentication of any kind**, so keeping the daemon as its only client makes the auth boundary the
 * paired TLS session rather than whoever is on the network.
 *
 * ## Measured versus intended
 *
 * The firmware says which kind of answer it is giving, and this screen passes that on rather than
 * flattening it. An *intended* state is what the Arduino last wrote to the shift register: it cannot
 * notice a wall switch being flipped, a relay failing, or the Arduino rebooting. Showing a claim as though
 * it were a measurement is how a UI ends up confidently wrong about someone's lights.
 */
/**
 * The room's sub-screens, in dial order.
 *
 * Settled with the user. Only the first is built; the rest exist here so the dial is real rather than a
 * mock — a dial with one entry cannot be turned, and a dial that is not turnable cannot be judged.
 *
 * Deliberately not on this list: the status/activity view from the earlier design. The user's words: "that
 * comes in the overall app somewhere if designed."
 */
/** Blur radius at full engagement. Enough to push the content back without smearing it into mush. */
private const val BLUR_MAX = 7f

/**
 * How far the room dial reaches in from the right edge at rest: its radius plus half its band.
 *
 * Content in the dial's vertical band is inset by this so the two do not overlap. Duplicated from
 * `RoomDial`'s own constants rather than exposed, because a screen laying itself out around the dial needs
 * one number, not the dial's whole geometry — but if those change, this has to change with them.
 */
private val DIAL_REACH = 120.dp

/**
 * How far past the fan dial's visible arc a touch still steers it.
 *
 * Above 1.0 deliberately: a finger aiming at a ring misses outward about as often as inward, and the arc is
 * a 13 dp stroke. Touches beyond this are still consumed — the card never scrolls the page — they simply do
 * not move the fan.
 */
private const val FAN_REACH = 1.18f

private enum class RoomScreen(
    val label: String,
    val icon: androidx.compose.ui.graphics.vector.ImageVector,
) {
    LIGHTS("Lights", OrbitIcons.Lights),
    STRIP_MODE("Strip mode", OrbitIcons.Strip),
    AC("AC", OrbitIcons.Ac),
    STRIP_PANEL("Strip panel", OrbitIcons.Palette),
    SCHEDULES("Schedules", OrbitIcons.Schedule),
}

@Composable
fun LightsScreen(modifier: Modifier = Modifier) {
    val room by OrbitRoom.room.collectAsState()
    var screen by remember { mutableStateOf(RoomScreen.LIGHTS) }

    // Polled for as long as this screen is the one being looked at, and not one moment longer.
    //
    // It used to be a single `refresh()` on entry, because the daemon deliberately has no timer of its own
    // — that has not changed and must not: the ESP8266 runs its web server, its IR blaster and its relay
    // stagger queue on one core, and `docs/archive/RECON.md` §6.6 says to poll it gently. What changed is who
    // decides when "gently" applies. Asked for directly: "please poll the esp when i am on this screen.
    // not only for fan, but other buttons as well [...] and also update in real time." One `get` reads the
    // whole room, so "other buttons as well" needs no extra work — the relays, the fan, the controller's
    // reachability and the LED strip all arrive in the same packet.
    //
    // `repeatOnLifecycle(RESUMED)` rather than a bare `LaunchedEffect`, and that is the load-bearing part.
    // A `LaunchedEffect` is cancelled when its composable leaves composition — which does **not** happen
    // when the app is merely backgrounded, so a bare loop would keep reading the ESP with the phone in a
    // pocket, which is the exact cost the daemon refuses to commit to. Tied to RESUMED it stops on
    // background, on screen-off and on tab change, and cancellation is the only teardown.
    //
    // `LocalLifecycleOwner` here is `androidx.compose.ui.platform`'s, deprecated in favour of the one in
    // `lifecycle-runtime-compose` — an artifact this project does not depend on. `MainActivity` and
    // `Trackpad` already use this one for the same reason, and adding a dependency to silence a warning
    // would be the wrong trade.
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) { OrbitRoom.pollWhileOpen() }
    }

    // How far the dial is open, 0..1, reported by the dial itself so the blur tracks its exact curve.
    var engagement by remember { mutableFloatStateOf(0f) }

    // Where the dial's circle sits, in window coordinates, so cards can lay themselves out against it.
    //
    // Derived from this Box rather than from the screen: the dial is aligned to *this* container's right
    // edge and vertical centre, so anything measured against the display would be wrong by whatever the
    // navigation bar and insets take.
    var dialCentre by remember { mutableStateOf<Offset?>(null) }
    val offsetPx = with(LocalDensity.current) { DIAL_BOUNDARY_OFFSET.toPx() }

    Box(
        modifier
            .fillMaxSize()
            .onGloballyPositioned {
                val p = it.positionInWindow()
                dialCentre = Offset(
                    p.x + it.size.width + offsetPx,
                    p.y + it.size.height / 2f,
                )
            }
    ) {
        Box(
            Modifier
                .fillMaxSize()
                // Blurred while the dial is held.
                //
                // The dial overlays the content when engaged — deliberately, on the same argument the
                // trackpad's joystick uses: while a finger is on it nothing else is being used, and it
                // returns on release. Blurring the layer underneath is what makes that overlay legible
                // instead of merely on top of things.
                //
                // Note this is *not* the per-frame blur that was rejected for the joystick's glow and the
                // glow cards. That was a blur recomputed every frame on a moving element. This is a static
                // layer — the content is not animating while the dial owns the gesture — so `RenderEffect`
                // rasterises it once per radius change rather than once per frame.
                //
                // API 31 is where `Modifier.blur` becomes hardware-backed; below it the call is a no-op, so
                // the dim below carries the whole effect on older devices rather than silently doing
                // nothing.
                .then(
                    if (Build.VERSION.SDK_INT >= 31 && engagement > 0.01f) {
                        Modifier.blur(radius = (BLUR_MAX * engagement).dp)
                    } else {
                        Modifier
                    }
                )
        ) {
            when (screen) {
                RoomScreen.LIGHTS -> LightsPane(room, dialCentre)
                RoomScreen.STRIP_MODE -> StripModePane(room, dialCentre)
                RoomScreen.STRIP_PANEL -> StripPanelPane(room, dialCentre)
                // AC and Schedules are deliberately still placeholders — the user has both as WIP.
                else -> NotBuiltYet(screen.label)
            }
        }
        // A scrim as well as the blur: blur alone leaves bright cards bright, and on a device where the
        // blur is a no-op this is the entire effect. Kept subtle — the content should recede, not vanish.
        if (engagement > 0.01f) {
            Box(
                Modifier
                    .fillMaxSize()
                    .background(Orbit.colors.surface.copy(alpha = 0.26f * engagement))
            )
        }
        RoomDial(
            entries = RoomScreen.entries.map { it.label to it.icon },
            selected = screen.ordinal,
            modifier = Modifier.align(Alignment.CenterEnd),
            onEngagement = { engagement = it },
        ) { screen = RoomScreen.entries[it] }
    }
}

/** A sub-screen the dial can reach but that has nothing in it yet. Honest rather than empty. */
@Composable
private fun NotBuiltYet(label: String) {
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        Text(
            "$label is not built yet",
            style = Orbit.type.metricSmall,
            color = Orbit.colors.dim,
        )
    }
}

@Composable
private fun LightsPane(room: OrbitRoom.Room, dialCentre: Offset?) {
    val c = Orbit.colors
    val scope = rememberCoroutineScope()

    // No scrolling any more.
    //
    // With the dimmer, the AC remote and the strip moved to their own sub-screens, what is left fits — and
    // that permanently settles the gesture fight that three separate fixes could not. A page that cannot
    // scroll cannot steal a drag from a dial. `fanBusy` is kept because the speed buttons still want to
    // know, but nothing depends on it here.
    Column(
        Modifier
            .fillMaxSize()
            .padding(horizontal = 14.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        if (room.nothingAnswered) {
            Notice(
                "Nothing in the room is answering",
                "The controller and the strip are both on the local network only, so this is expected " +
                    "away from home rather than a fault.",
            )
        }
        room.failure?.let { Notice("That did not go through", it) }

        // Notice, and then carry on drawing the controls.
        //
        // This used to `return@Column`, which removed every control from the screen the moment the
        // controller went quiet. The user asked for the opposite, twice: *"we will keep the buttons
        // interactive (not useful but yes) even if the device is not active... we will be able to change
        // the state of any light or the speed of fan in the app, though it wont be really activated, and
        // once it gets connected, it will just sync to the actual state of the esp, discarding the
        // settings we touched."*
        //
        // So the status is carried by the notice — and, once it exists, by the traffic-light ring — while
        // the controls stay where they are and stay tappable. The optimistic layer already behaves exactly
        // as asked without any special casing: a tap records a guess, the guess expires after
        // `OPTIMISM_MS`, and a real reading from the device overwrites it. "Discarding the settings we
        // touched" is what already happens; the bug was only that there was nothing to touch.
        if (!room.espReachable && !room.nothingAnswered) {
            Notice(
                "The room controller is not answering",
                "These controls still work, but nothing will move until the controller at " +
                    "${room.espHost} is back. Whatever it reports then wins.",
            )
        }

        // Three tall cards, side by side, and they are the whole point of this screen.
        //
        // The dimmer, the AC remote and the LED strip used to live below them and have moved to their own
        // sub-screens behind the dial — "only these main things are gonna stay on this page". What is left
        // gets the room: at a third of the width each these need height to read as the screen's subject
        // rather than as chips.
        // Two on the first row, one beneath — not three across.
        //
        // "its like 2 4 sided on 1st row and 1 below it with an arc cut below the 2 buttons". The two on top
        // are plain rectangles; the one below is the only card that reaches down toward the dial's vertical
        // centre, so it is the only one that needs the bite taken out of it.
        Row(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(9.dp),
        ) {
            // Both top cards are plain now: only the one below reaches the dial.
            RELAYS.take(2).forEach { r ->
                val on = OrbitRoom.relayShown(r.n)
                GlowCard(
                    r.name,
                    on,
                    kind = r.kind,
                    modifier = Modifier.weight(1f),
                ) { scope.launch { OrbitRoom.setRelay(r.n, !(on ?: false)) } }
            }
        }
        RELAYS.drop(2).forEach { r ->
            val on = OrbitRoom.relayShown(r.n)
            GlowCard(
                r.name,
                on,
                kind = r.kind,
                // The fan card's icon turns at the fan's own speed, and bounces when that speed changes.
                fanSpeed = OrbitRoom.fanShown(),
                modifier = Modifier.fillMaxWidth(),
                // The only card that reaches the dial, so the only one given its circle to clip against.
                dialCentreInWindow = dialCentre,
            ) { scope.launch { OrbitRoom.setRelay(r.n, !(on ?: false)) } }
        }

        // A little slack above the fan, not all of it: the dial is now large enough that most of the gap
        // between the Fan power card and the speed buttons is the dial itself, which is what was asked for.
        Spacer(Modifier.weight(0.8f))
        FanReadout(OrbitRoom.fanShown()) { scope.launch { OrbitRoom.setFan(it) } }

        // The dimmer, below the fan knob and its buttons.
        //
        // It was moved to a sub-screen and then asked back onto this page — "the three buttons of the dim
        // will be here too. keep them below the fan knob". Still three momentary actions rather than a
        // three-way selector, for the reason that has not changed: the device reports no dimmer state, so a
        // selected-looking button would be inventing one.
        Spacer(Modifier.weight(0.25f))
        Actions(DIM_ACTIONS) { scope.launch { OrbitRoom.setDim(it) } }

        // A little air under the dimmer, asked for directly. Enough to lift the row off the nav bar
        // without opening a gap that reads as a missing section.
        Spacer(Modifier.height(10.dp))
        RouteLine()
        Spacer(Modifier.height(8.dp))
    }
}

/**
 * How long after a tap the route line names that tap.
 *
 * Then it falls back to the standing statement, or to nothing. Ten seconds is roughly two of the phone's
 * room polls plus a relay's settle, so a command is still named while its consequence is arriving.
 *
 * This does need something to schedule the expiry, and the first version assumed it did not — on the
 * reasoning that the room flow emits every poll and would recompose this along with everything else. It
 * does not: `MutableStateFlow` deduplicates on equality, so a room that is not changing emits **nothing**,
 * and this line reads `lastSent` rather than the room anyway. Caught on the device, with the laptop
 * stopped and the caption still cheerfully claiming the last tap had gone via it. So there is a timer, and
 * it is keyed on the record — one coroutine per tap, none at all when there is nothing to expire.
 */
private const val ROUTE_NAMED_MS = 10_000L

/**
 * One quiet line saying **which path** the controls are using.
 *
 * A tap that reached the ESP directly and a tap that went through the laptop are different facts, and the
 * user is the one who has to diagnose the room when it misbehaves — "it worked from the phone but not from
 * the laptop" is half an answer already, and it is invisible if both routes look identical on screen.
 *
 * Deliberately not symmetric, because the two cases are not equally worth saying:
 *
 * * **Direct** is stated for as long as it is true. It is the unusual state, it means the laptop is not
 *   reachable, and it comes with real consequences — LAN only, no auth boundary but the Wi-Fi, and the
 *   laptop-driven strip modes unavailable.
 * * **Via the laptop** is named only for [ROUTE_NAMED_MS] after a tap, then goes quiet. It is the normal
 *   route; a permanent line announcing that everything is normal is the definition of noise.
 */
@Composable
internal fun RouteLine(modifier: Modifier = Modifier) {
    val sent by OrbitRoom.lastSent.collectAsState()
    val direct = OrbitRoom.directNow()

    // `remember(sent)` so a new tap starts named again, and the effect below only ever counts down.
    var named by remember(sent) { mutableStateOf(sent != null) }
    LaunchedEffect(sent) {
        val at = sent?.at ?: return@LaunchedEffect
        val left = ROUTE_NAMED_MS - (android.os.SystemClock.elapsedRealtime() - at)
        if (left > 0) kotlinx.coroutines.delay(left)
        named = false
    }

    val s = sent
    val text = when {
        // A failure gets its own wording, because the success wording would be a lie about it. A source
        // the phone cannot drive is refused *before a packet leaves* — saying it went "straight to
        // 192.168.1.30" would name a conversation that never happened. The reason itself is not repeated
        // here: it is already on the control that caused it (the greyed row's own reason) and in the
        // failure notice above, and a third copy in a dim caption is not a third piece of information.
        named && s != null && !s.ok -> "${s.what} · did not go through"
        named && s != null && s.via == OrbitRoom.Via.DIRECT ->
            "${s.what} · straight to ${s.host}, not via the laptop"
        named && s != null -> "${s.what} · via the laptop"
        direct -> "Controls are going straight to the devices — the laptop is not reachable"
        else -> null
    } ?: return

    Text(
        text,
        style = Orbit.type.metricSmall,
        color = if (named && s?.ok == false) Orbit.colors.warning else Orbit.colors.dim,
        modifier = modifier.padding(start = 4.dp),
    )
}

/**
 * Ink for anything drawn directly on top of [Orbit.colors.accent].
 *
 * Fixed, and deliberately not `accentText` — that token *is* the accent colour (both are `0xFFA78BFA`
 * in dark), because it means "text in the accent colour" for use on an ordinary background. Painted onto
 * accent it disappears, which is exactly what the first version of this screen did: the fan's selected
 * step rendered as a blank purple block and the toggle knobs vanished into their tracks.
 *
 * The same reasoning and the same remedy as the joystick's live centre label, which also sits on the
 * brightest thing in the palette and also takes a fixed ink rather than the palette's own.
 */
internal val OnAccent = Color(0xFF17151B)

/** Relay numbers and the names the firmware itself uses for them (`NODEMCU_v1.5.ino`, `names[]`). */
/**
 * Relay numbers, the names the firmware itself uses (`NODEMCU_v1.5.ino`, `names[]`), and which icon each
 * carries.
 */
private data class Relay(val n: Int, val name: String, val kind: RoomIconKind)

private val RELAYS = listOf(
    Relay(1, "Main light", RoomIconKind.BULB),
    Relay(2, "Night light", RoomIconKind.NIGHT),
    Relay(3, "Fan power", RoomIconKind.FAN),
)

/** AC remote buttons 0–11, named from the firmware's `irCodes` table rather than numbered. */
private val AC_BUTTONS = listOf(
    0 to "Power", 6 to "Cool", 7 to "Dry", 8 to "Fan",
    3 to "Temp +", 4 to "Temp −", 9 to "Fan speed", 1 to "Sweep",
    2 to "Turbo", 10 to "Sleep", 11 to "Eco", 5 to "Timer",
)

@Composable
private fun SectionLabel(title: String, note: String?) {
    Row(
        Modifier.fillMaxWidth().padding(top = 6.dp, start = 4.dp),
        verticalAlignment = Alignment.Bottom,
    ) {
        Text(title, fontSize = 15.sp, fontWeight = FontWeight.Bold, color = Orbit.colors.fg)
        if (note != null) {
            Text(
                note,
                style = Orbit.type.metricSmall,
                color = Orbit.colors.dim,
                modifier = Modifier.padding(start = 8.dp),
            )
        }
    }
}

/** Internal rather than file-private now: the strip screens need the same refusal notice. */
@Composable
internal fun Notice(title: String, body: String) {
    val c = Orbit.colors
    Column(
        Modifier
            .fillMaxWidth()
            .background(c.card, RoundedCornerShape(Orbit.radii.tile))
            .padding(13.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text(title, fontSize = 14.sp, fontWeight = FontWeight.Bold, color = c.fg)
        Text(body, style = Orbit.type.metricSmall, color = c.dim)
    }
}

/**
 * One switchable thing, drawn as a card whose own appearance is its state.
 *
 * Replaces a row-with-a-toggle, on the user's verdict that "the lights fan and strip light power with
 * toggels? that is not good". The card **is** the control and the glow **is** the state — there is no
 * separate widget saying so, which is the point: a lit room reads as lit at a glance.
 *
 * Three states, not two. `null` means the device did not answer, and that is drawn as a dashed border
 * rather than as off, because "the light is off" and "nobody knows" are different facts and the plumbing
 * behind this screen went to some trouble to keep them apart. Dashed-means-deliberately-empty is already
 * this app's idiom — `NowPlaying`'s missing-art tile uses it for the same reason.
 *
 * The glow is `Modifier.shadow` with a coloured spot, not a blur. A runtime blur was rejected on frame
 * cost in the joystick work and the same reasoning applies here; the platform shadow is composited on the
 * GPU and costs nothing per frame once laid out.
 */
@Composable
private fun GlowCard(
    name: String,
    on: Boolean?,
    /** Which icon this control carries, and therefore how it animates. */
    kind: RoomIconKind,
    /** The fan's speed, for the fan card only — its icon turns at a rate taken from this. */
    fanSpeed: Int? = null,
    detail: String? = null,
    modifier: Modifier = Modifier,
    /**
     * Clip this card against the screen-changer dial's own circle.
     *
     * Asked for directly — "notice the arc cut in the right bottom corner? that is to keep the screen
     * aligned with the screen changer slide", and then "align it with real arc angle and all, as it is a
     * boundary kind of thing". It is the card's `Shape` rather than a clip laid over it, so the background,
     * the border and the elevation glow all follow one outline; clipping afterwards would leave a straight
     * border and a square shadow behind a curved card.
     *
     * The dial's centre is in *window* coordinates, so the card converts it to its own space once it knows
     * where it is. Null means no clipping — the two top cards do not reach the dial.
     */
    dialCentreInWindow: Offset? = null,
    onTap: () -> Unit,
) {
    val c = Orbit.colors
    val view = LocalView.current
    val known = on != null
    val lit = on == true
    // One driver for every visual, so the border, the glow and the ink cannot disagree mid-animation.
    val t by animateFloatAsState(
        if (lit) 1f else 0f,
        orbitSpec(OrbitMotion.MORPH, overshoot = false),
        label = "glow",
    )
    // Where this card sits, so the dial's circle can be expressed in its local coordinates. Zero until the
    // first layout pass, which is why the shape falls back to a plain rounded rectangle until then — one
    // frame of square corner is invisible, and guessing a position would not be.
    var origin by remember { mutableStateOf(Offset.Zero) }
    val radiusPx = with(LocalDensity.current) { DIAL_BOUNDARY_RADIUS.toPx() }
    val shape = if (dialCentreInWindow != null && origin != Offset.Zero) {
        DialBoundaryShape(
            Orbit.radii.tile,
            Offset(dialCentreInWindow.x - origin.x, dialCentreInWindow.y - origin.y),
            radiusPx,
        )
    } else {
        RoundedCornerShape(Orbit.radii.tile)
    }
    Column(
        modifier
            .onGloballyPositioned { origin = it.positionInWindow() }
            // Elevation carries the glow, so it has to scale with the same `t` as everything else — a
            // fixed elevation would leave a lit-looking halo under an unlit card.
            .shadow(
                elevation = (16 * t).dp,
                shape = shape,
                ambientColor = c.accent,
                spotColor = c.accent,
            )
            // Composited to opaque *before* the lerp. `accentSoft` is a ~14%-alpha accent, and
            // `Modifier.shadow` draws its shadow behind the element — so a translucent background let the
            // shadow show through as a dark rectangle inside the lit card. Blending accentSoft over the
            // card colour first gives the same tint with nothing behind it to see.
            .background(lerp(c.card, c.accentSoft.compositeOver(c.card), t), shape)
            .then(
                if (known) {
                    Modifier.border(
                        width = if (lit) 1.5.dp else 1.dp,
                        color = lerp(c.accentLine.copy(alpha = 0.25f), c.accent, t),
                        shape = shape,
                    )
                } else {
                    // Dashed: deliberately empty, not off.
                    Modifier.dashedBorder(c.dim, Orbit.radii.tile)
                }
            )
            .clickable(enabled = known) {
                Haptic.toggle(view, turningOn = !lit)
                onTap()
            }
            // Taller than the text needs. These three are what the Lights screen is *for* — "they are the
            // main fovuc of this light screen, so that need to have more height" — and at a third of the
            // width each they would otherwise read as chips rather than as the screen's subject. The height
            // is also what gives the glow room to be a glow rather than a rim.
            .heightIn(min = 132.dp)
            .padding(horizontal = 12.dp, vertical = 14.dp),
        // Centred, not top-aligned: with the state line gone the content is an icon and one word, and a
        // 132 dp card holding that at the top reads as a card with something missing from the bottom.
        verticalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterVertically),
    ) {
        // The icon is the subject; the label names it.
        //
        // The state text is gone — "Remove the on or off state text as the glow tells us that" — and with it
        // the reason the card was a text block. What is left is an animated icon large enough to read across
        // a room and a label that no longer has to share the space with a second line.
        AnimatedRoomIcon(
            kind = kind,
            on = lit,
            size = 44.dp,
            tint = if (lit) c.accentText else c.dim,
            fanSpeed = fanSpeed,
        )
        Text(
            name,
            // Larger and heavier than before. The label used to be 13sp above a 11sp state line; now it is
            // the only text on the card and can carry the weight the user asked for — "increase the font to
            // make it look filled up".
            fontSize = 15.sp,
            fontWeight = FontWeight.SemiBold,
            color = if (lit) c.accentText else c.fg,
            maxLines = 2,
            lineHeight = 18.sp,
        )
    }
}

/**
 * Clip arbitrary content against the room dial's circle.
 *
 * The generic form of what `GlowCard` does for one card, so "make the arc partition properly in the other
 * screens" is one wrapper rather than a change per screen. It is a **no-op for content that does not reach
 * the dial** — the path difference against a circle that misses leaves the rectangle untouched — so it can
 * be applied uniformly instead of each caller deciding whether it is close enough.
 *
 * Clipping rather than shaping here, unlike `GlowCard`: this content has no background or border of its own
 * to disagree with, so there is nothing for a `Shape` to keep consistent.
 */
@Composable
internal fun DialCutBox(
    dialCentreInWindow: Offset?,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    var origin by remember { mutableStateOf(Offset.Zero) }
    val radiusPx = with(LocalDensity.current) { DIAL_BOUNDARY_RADIUS.toPx() }
    Box(
        modifier
            .onGloballyPositioned { origin = it.positionInWindow() }
            .then(
                if (dialCentreInWindow != null && origin != Offset.Zero) {
                    Modifier.clip(
                        DialBoundaryShape(
                            0.dp,
                            Offset(dialCentreInWindow.x - origin.x, dialCentreInWindow.y - origin.y),
                            radiusPx,
                        )
                    )
                } else {
                    Modifier
                }
            )
    ) {
        content()
    }
}

/**
 * A rounded rectangle with **the dial's own circle** subtracted from it.
 *
 * Not a corner arc. The first version took a fixed 46 dp bite out of the bottom-right corner, which looked
 * approximately right and was geometrically unrelated to the thing it was supposed to be avoiding — the
 * user's correction: "align it with real arc angle and all, as it is a boundary kind of thing to our screen
 * changer dial". A boundary has to be the *same* curve, or it reads as two arcs that nearly agree.
 *
 * So the cut is the actual circle `RoomDial` draws about, expressed in this card's local coordinates. The
 * card is told where that circle's centre is relative to its own top-left, and subtracts it. Where the card
 * does not reach the circle, nothing is removed and the shape is an ordinary rounded rectangle — so the same
 * shape can be given to every card and only the ones that actually meet the dial change appearance.
 *
 * @param centre the dial circle's centre, in pixels, relative to this card's top-left. `x` is normally
 *   positive and beyond the card's right edge.
 * @param radiusPx the circle's radius in pixels, already including whatever clearance is wanted.
 */
private class DialBoundaryShape(
    private val corner: Dp,
    private val centre: Offset,
    private val radiusPx: Float,
) : Shape {
    override fun createOutline(
        size: Size,
        layoutDirection: androidx.compose.ui.unit.LayoutDirection,
        density: Density,
    ): Outline {
        val r = with(density) { corner.toPx() }
        val card = Path().apply {
            addRoundRect(
                androidx.compose.ui.geometry.RoundRect(
                    rect = Rect(0f, 0f, size.width, size.height),
                    cornerRadius = CornerRadius(r),
                )
            )
        }
        if (radiusPx <= 0f) return Outline.Generic(card)
        val hole = Path().apply {
            addOval(
                Rect(
                    left = centre.x - radiusPx,
                    top = centre.y - radiusPx,
                    right = centre.x + radiusPx,
                    bottom = centre.y + radiusPx,
                )
            )
        }
        // Difference, so the card keeps everything the dial does not occupy. `op` returns a new path rather
        // than mutating, which is why the result is assigned.
        val cut = Path().apply { op(card, hole, PathOperation.Difference) }
        return Outline.Generic(cut)
    }
}

/**
 * The dial's geometry, mirrored here so a card can lay itself out against it.
 *
 * **Duplicated from `RoomDial`'s private constants, and it has to stay in sync with them.** The alternative
 * — exposing the dial's internals — would let any screen depend on them; the alternative to *that* is a
 * shared layout object, which is worth doing once more than one screen needs the boundary. For now two
 * numbers and this note are the smaller cost.
 *
 * `OFFSET` is how far past the content's right edge the circle's centre sits. `RADIUS` is the dial's outer
 * edge (centre offset + resting depth + half its band) plus a little clearance, so the card stops just short
 * of the dial rather than touching it.
 */
private val DIAL_BOUNDARY_OFFSET = 81.dp
// 137 dp is the dial's own outer edge; the second term is clearance, so the card stops short of the dial
// rather than hugging it. 7 dp read as the two touching — "add gap between that cut and the dial".
private val DIAL_BOUNDARY_RADIUS = 137.dp + 20.dp

/**
 * A dashed outline, for "the device did not say" — see [GlowCard].
 *
 * Drawn as a rounded rect rather than from the `Shape`'s own outline: `DrawScope` has a direct
 * `drawRoundRect` and the corner radius here is a known token, so going through `Shape.createOutline`
 * only adds a conversion that can disagree with the background's own rounding.
 */
private fun Modifier.dashedBorder(color: androidx.compose.ui.graphics.Color, radius: Dp) =
    this.then(
        Modifier.drawBehind {
            val w = 1.dp.toPx()
            drawRoundRect(
                color = color.copy(alpha = 0.6f),
                // Inset by half the stroke, so the dashes sit inside the card rather than straddling its
                // edge and being clipped to half width.
                topLeft = Offset(w / 2, w / 2),
                size = Size(size.width - w, size.height - w),
                cornerRadius = CornerRadius(radius.toPx()),
                style = Stroke(
                    width = w,
                    pathEffect = PathEffect.dashPathEffect(
                        floatArrayOf(6.dp.toPx(), 5.dp.toPx()),
                        0f,
                    ),
                ),
            )
        }
    )

/**
 * Horizontal offset as a fraction of `span`, so the knob travels rather than jumping.
 *
 * `offset`, not `padding`. Padding applied to an already-sized Box shrinks its content rather than moving
 * the box, so the first version drew the knob as a filled pill with nothing visibly travelling — the
 * animation was running correctly and had nowhere to show it.
 */
private fun Modifier.offsetFraction(t: Float, span: androidx.compose.ui.unit.Dp) =
    this.then(Modifier.absoluteOffset(x = span * t, y = 0.dp))

/**
 * A row of mutually exclusive steps — fan speed, dimmer mode.
 *
 * Discrete buttons and not a slider, because the underlying values are discrete. A slider would invite a
 * drag through every intermediate speed, and each intermediate value is a real command to a real fan.
 */
@Composable
private fun Steps(labels: List<String>, selected: Int?, onPick: (Int) -> Unit) {
    val view = LocalView.current
    val c = Orbit.colors
    Row(
        Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(7.dp),
    ) {
        labels.forEachIndexed { i, label ->
            val on = selected == i
            val bg by animateColorAsState(
                if (on) c.accent else c.card,
                orbitSpec(OrbitMotion.TAP, overshoot = false),
                label = "stepBg",
            )
            Box(
                Modifier
                    .weight(1f)
                    .height(44.dp)
                    .background(bg, RoundedCornerShape(Orbit.radii.tile))
                    .clickable {
                        Haptic.step(view)
                        onPick(i)
                    },
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    label,
                    fontSize = 13.sp,
                    fontWeight = if (on) FontWeight.Bold else FontWeight.Normal,
                    color = if (on) OnAccent else c.fg,
                )
            }
        }
    }
}

/**
 * Fan speed: a read-only dial, with buttons to change it.
 *
 * ## Why the dial no longer takes a drag
 *
 * It used to, and it never worked well. The dial sits inside a `verticalScroll`, and a circular drag on a
 * 13 dp arc inside a vertical scroller is a genuinely hard gesture to arbitrate — three attempts (slop
 * thresholds, consuming the touch-down, disabling the parent scroll) each improved it without making it
 * good. The user's call, and it is the right one: *"the dial becomes view only as you are not able to make
 * it a smooth experience."*
 *
 * So the dial is now a **read-out** and the change is made by two buttons. That trade is worth naming: a
 * drag could in principle reach any speed in one motion, and two buttons need up to four presses. What it
 * buys is that every press does exactly what it says, which a fighting gesture never did.
 *
 * The dial still animates between speeds, because the movement is the thing that made it worth drawing.
 */
@Composable
private fun FanReadout(selected: Int?, onPick: (Int) -> Unit) {
    val c = Orbit.colors
    val shown = selected
    // Eased, so a button press sweeps the arc rather than snapping it. This is the whole reason the dial
    // survives as a read-out: a number would have said the same thing without saying it moved.
    val angle by animateFloatAsState(
        (shown ?: 0) / 4f,
        orbitSpec(OrbitMotion.EXPAND),
        label = "fanArc",
    )

    Column(
        Modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.CenterHorizontally,
        // Room between the dial and its buttons, asked for after the previous change tightened it too far.
        verticalArrangement = Arrangement.spacedBy(26.dp),
    ) {
        // Not a square box.
        //
        // The arc sweeps 240°, from 150° round through the top to 30°, so its lowest points sit only half a
        // radius below the centre while its highest is a full radius above. A square box therefore leaves
        // about 0.5·r of dead space underneath — measured at ~70 dp here, which is most of the gap between
        // the dial and the speed buttons that was too large. The box is sized to the arc's real extent
        // (1.5·r plus the stroke) instead, and the radius is taken from the **width** so it no longer
        // depends on a height that is deliberately short.
        Box(
            Modifier.width(272.dp).height(196.dp),
            contentAlignment = Alignment.TopCenter,
        ) {
            Canvas(Modifier.fillMaxSize()) {
                // Thicker arc, grown **inward**.
                //
                // Asked for as "i wanted it to be thicker like the visible arc, the distance between inner
                // arc and outer arc [...] decrease the radii of the inner arc by a bit [...] keeping the
                // outer arc's radii as it is". So the stroke widens and the radius shrinks by half the
                // increase, which holds the outer edge still: 0.86·w/2 + 13/2 and 0.82·w/2 + 24/2 are both
                // 123.5 dp at this width.
                val r = size.width / 2f * 0.82f
                val centre = Offset(size.width / 2f, r + 10.dp.toPx())
                val ring = 24.dp.toPx()
                fun arc(colour: Color, sweep: Float) = drawArc(
                    color = colour,
                    startAngle = 150f,
                    sweepAngle = sweep,
                    useCenter = false,
                    topLeft = Offset(centre.x - r, centre.y - r),
                    size = Size(r * 2, r * 2),
                    style = Stroke(width = ring, cap = StrokeCap.Round),
                )
                arc(c.card, 240f)
                if ((shown ?: 0) > 0) arc(c.accent, 240f * angle)
                // Five detent marks, so the scale is legible without a drag to explore it.
                repeat(5) { i ->
                    val a = Math.toRadians(150.0 + 240.0 * i / 4.0)
                    drawCircle(
                        color = if (i <= (shown ?: -1)) OnAccent else c.dim,
                        radius = 3.5.dp.toPx(),
                        center = Offset(
                            centre.x + (r * kotlin.math.cos(a)).toFloat(),
                            centre.y + (r * kotlin.math.sin(a)).toFloat(),
                        ),
                    )
                }
            }
            // Offset to sit on the arc's centre, which is no longer the box's centre.
            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                modifier = Modifier.padding(top = 272.dp / 2 * 0.82f - 22.dp),
            ) {
                Text(
                    if (shown == null) "—" else if (shown == 0) "Off" else "$shown",
                    fontSize = 34.sp,
                    fontWeight = FontWeight.Bold,
                    color = if ((shown ?: 0) > 0) c.accentText else c.fg,
                )
                Text(
                    if (shown == null) "not reported" else "fan speed",
                    style = Orbit.type.metricSmall,
                    color = c.dim,
                )
            }
        }

        // Down and up. Disabled at the ends rather than wrapping: a fan that jumps from 4 to Off because
        // someone pressed up once too often is a worse surprise than a button that stops.
        Row(
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            SpeedButton(right = false, enabled = (shown ?: 0) > 0) {
                onPick(((shown ?: 0) - 1).coerceAtLeast(0))
            }
            // A short, faint rule between the two.
            //
            // Deliberately shorter than the triangles' 68 dp base — a divider as tall as what it separates
            // reads as a border on each button rather than as a gap between them.
            Box(
                Modifier
                    .width(1.dp)
                    .height(38.dp)
                    .background(c.dim.copy(alpha = 0.35f), RoundedCornerShape(Orbit.radii.pill)),
            )
            SpeedButton(right = true, enabled = shown != null && shown < 4) {
                onPick(((shown ?: 0) + 1).coerceAtMost(4))
            }
        }
    }
}

@Composable
private fun SpeedButton(
    /** True for the increase button, which points right; false for decrease, which points left. */
    right: Boolean,
    enabled: Boolean,
    onPress: () -> Unit,
) {
    val view = LocalView.current
    val c = Orbit.colors
    // A plain `clickable`, not a hand-rolled gesture loop.
    //
    // It *was* a loop, whose only purpose was to consume the touch-down so a scrolling page could not steal
    // it. The page no longer scrolls — with the dimmer, AC and strip moved to sub-screens there is nothing
    // to scroll — so that machinery guarded nothing and could leave the button in a state where it had
    // consumed a press and not completed it. Reported as "pressing the button one make then unresponsive
    // for another task", and the fix is to delete the mechanism rather than repair it.
    Box(
        Modifier
            // Wider than tall now that the apex points sideways — the same isosceles constraint, rotated:
            // for the equal sides to exceed the base the *width* must now be the larger dimension.
            .size(width = 82.dp, height = 68.dp)
            .background(
                if (enabled) c.card else c.card.copy(alpha = 0.45f),
                RoundedTriangle(pointsRight = right, corner = 9.dp),
            )
            .clickable(enabled = enabled) {
                Haptic.step(view)
                onPress()
            },
        contentAlignment = Alignment.Center,
    ) {
        Text(
            if (right) "+" else "−",
            fontSize = 21.sp,
            fontWeight = FontWeight.Bold,
            color = if (enabled) c.fg else c.dim,
            // Nudged toward the base: a glyph centred in a triangle's bounding box reads as crowding the
            // apex, because the space around it is not symmetrical. The base is now the vertical edge, so
            // the nudge is horizontal.
            modifier = Modifier.padding(
                start = if (right) 0.dp else 16.dp,
                end = if (right) 16.dp else 0.dp,
            ),
        )
    }
}

/**
 * An isosceles triangle with rounded corners.
 *
 * Asked for as "triangular with curved corner [...] an isosceles triangle, where the same sides size is
 * bigger then the base side", and then pointing at the **side** edges rather than up and down.
 *
 * That constraint is real and worth writing down. With the apex pointing sideways the base is the vertical
 * edge of length `h`, the equal sides measure `sqrt((h/2)² + w²)`, and requiring those to exceed the base
 * means **`w > 0.87·h`** — the mirror of the upright case. At 82×68 dp the sides are 88.2 dp against a
 * 68 dp base, so it holds; a taller, narrower version would silently stop being the shape asked for.
 *
 * Each corner is a quadratic bezier pulled back along both of its edges, which keeps the curve tangent to
 * them. Chamfering instead would leave visible straight cuts at this size.
 */
private class RoundedTriangle(
    private val pointsRight: Boolean,
    private val corner: Dp,
) : Shape {
    override fun createOutline(
        size: Size,
        layoutDirection: androidx.compose.ui.unit.LayoutDirection,
        density: Density,
    ): Outline {
        val r = with(density) { corner.toPx() }
        // Wound consistently (clockwise) in both cases, so the corner curves bulge outward rather than one
        // of the two shapes turning inside out.
        val pts = if (pointsRight) {
            listOf(
                Offset(0f, 0f),                        // base top
                Offset(size.width, size.height / 2f),  // apex, right
                Offset(0f, size.height),               // base bottom
            )
        } else {
            listOf(
                Offset(size.width, 0f),                // base top
                Offset(size.width, size.height),       // base bottom
                Offset(0f, size.height / 2f),          // apex, left
            )
        }
        val path = Path()
        for (i in pts.indices) {
            val prev = pts[(i + pts.size - 1) % pts.size]
            val here = pts[i]
            val next = pts[(i + 1) % pts.size]
            // Pull back along each edge by `r`, clamped so a short edge cannot invert the curve.
            val inFrom = here.pullTowards(prev, r)
            val outTo = here.pullTowards(next, r)
            if (i == 0) path.moveTo(inFrom.x, inFrom.y) else path.lineTo(inFrom.x, inFrom.y)
            path.quadraticBezierTo(here.x, here.y, outTo.x, outTo.y)
        }
        path.close()
        return Outline.Generic(path)
    }
}

/** A point `by` pixels from `this` toward `other`, never past its midpoint. */
private fun Offset.pullTowards(other: Offset, by: Float): Offset {
    val dx = other.x - x
    val dy = other.y - y
    val len = kotlin.math.hypot(dx, dy)
    if (len == 0f) return this
    val t = (by / len).coerceAtMost(0.5f)
    return Offset(x + dx * t, y + dy * t)
}

/**
 * Dimmer commands, with the firmware's own names for them (`handleDim`'s `names[]`).
 *
 * Order is the firmware's mode number, which is also the order they make sense in: widen, narrow, undo.
 */
private val DIM_ACTIONS = listOf(
    0 to "Dim everything",
    1 to "Dim lights",
    2 to "Undim",
)

/**
 * A row of momentary commands — things that happen, not states you are in.
 *
 * Distinct from [Steps] on purpose: `Steps` shows which one is current, and for anything the device does
 * not report that would be a claim rather than a reading. These press and release.
 */
@Composable
private fun Actions(items: List<Pair<Int, String>>, onPress: (Int) -> Unit) {
    val view = LocalView.current
    val c = Orbit.colors
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(7.dp)) {
        items.forEach { (code, label) ->
            Box(
                Modifier
                    .weight(1f)
                    .height(46.dp)
                    .background(c.card, RoundedCornerShape(Orbit.radii.tile))
                    .clickable {
                        Haptic.step(view)
                        onPress(code)
                    },
                contentAlignment = Alignment.Center,
            ) {
                Text(label, fontSize = 12.sp, color = c.fg, maxLines = 2)
            }
        }
    }
}

/**
 * The AC remote, four across. Momentary buttons — see the call site for why none of them light up.
 *
 * **Unreferenced on purpose, and kept on purpose.** The AC screen is parked because the IR LED is
 * physically broken, not because the feature was abandoned, and [AC_BUTTONS] is a hardware fact that
 * was verified three ways against the real handset. Deleting a verified button table to silence a
 * lint would mean re-deriving it from the remote when the LED is replaced. The grid itself is only
 * kept because it is what gives that table a shape; it is the table that is worth the warning.
 */
@Suppress("unused")
@Composable
private fun AcGrid(onPress: (Int) -> Unit) {
    val view = LocalView.current
    val c = Orbit.colors
    Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
        AC_BUTTONS.chunked(4).forEach { row ->
            Row(horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                row.forEach { (code, label) ->
                    Box(
                        Modifier
                            .weight(1f)
                            .height(42.dp)
                            .background(c.card, RoundedCornerShape(Orbit.radii.tile))
                            .clickable {
                        Haptic.step(view)
                        onPress(code)
                    },
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(label, fontSize = 12.sp, color = c.fg)
                    }
                }
                // Pad a short final row so the buttons keep their width instead of stretching.
                repeat(4 - row.size) { Spacer(Modifier.weight(1f)) }
            }
        }
    }
}
