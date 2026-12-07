package dev.orbit.companion.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.LocalIndication
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.draw.scale
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.zIndex
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import dev.orbit.companion.TrackpadPad

/**
 * Trackpad — almost all pad, and everything else out of the way until it is asked for.
 *
 * ## Why this wraps a `View` instead of being Compose
 *
 * [TrackpadPad] *is* the pad, extracted from `TrackpadActivity` so that the tab, the full-screen mode and
 * the standalone activity are one implementation. Rewriting its gestures in Compose would have silently
 * dropped the parts that took longest to get right — the double-tap drag, the Hold latch, the 48dp
 * right-edge scroll strip with its 12dp notch, `Rev`, the notch coalescing that exists because Chromium
 * coalesces wheel events per frame, and the three integrated click zones. None of that is visible in a
 * screenshot and all of it would have been gone.
 *
 * The click zones belong to the pad, not to this file: they are drawn as part of it, the way a laptop's
 * are, so nothing here draws Left/Middle/Right buttons.
 *
 * ## Nothing is on screen that does not have to be
 *
 * At rest the page is the pad, one status line, and three 44dp circles. The keys and the type-and-send
 * field live behind two of those circles and expand when pressed; the third changes the window. That is
 * the whole visible surface, which is the point — a wall of labelled buttons under a trackpad is chrome
 * competing with the thing it serves.
 *
 * Two triggers rather than one, deliberately: a key row wants to stay open while you press four keys in a
 * row, and a text field wants a keyboard and is finished the moment the line is sent. Folding both into
 * one menu would have made one of the two behave wrongly.
 *
 * ## The triggers are not on the pad
 *
 * They sit in a row **beside or below** it, never over it. A floating button on top of the pad would eat
 * the gestures underneath it, and reading gestures is the pad's whole job —
 * `requestDisallowInterceptTouchEvent` protects the pad from its ancestors, and nothing should be
 * introduced that then needs protecting from in turn. Expanding a panel takes layout space and shrinks
 * the pad rather than covering it, so no part of the pad is ever obscured.
 *
 * ## The glass, and what it deliberately is not
 *
 * A rim of light, a hairline edge, and on a dark palette a scrim that frosts the pad's own light colour.
 * Two gradients and a rect in the frame's draw pass: no layer, no offscreen buffer, and nothing that
 * animates while a finger is down.
 *
 * There is **no blur**. `Modifier.blur` / `RenderEffect.createBlurEffect` is available from API 31 and
 * this device is API 33, so it could be used — and it is refused anyway. A blur forces the blurred subtree
 * into an offscreen buffer and re-samples it every frame, on the weakest part of an SM-A035F. The one
 * thing this screen may not do is drop a frame: injection is ~5 ms end to end after a recent fix, and that
 * number is the pad's entire value. Every animation here is a press or a panel, both single discrete
 * events, and neither can run while the pointer is being moved.
 */
@Composable
fun TrackpadScreen(
    /** Hand the pad the whole window: the same pad and the same rules, with nothing else on screen. */
    onFullScreen: () -> Unit,
    /**
     * Open the keyboard as its own full-window screen.
     *
     * Asked of the shell rather than done here, and that is the point: this composable is a *page* of
     * the Scaffold, so anything it draws sits beside the navigation rail. The keyboard has to replace the
     * Scaffold, not cover it — which is the same route the full-screen pad already takes.
     */
    onKeyboard: () -> Unit,
    modifier: Modifier = Modifier,
) {
    PadSurface(
        modifier = modifier.padding(horizontal = 16.dp),
        trailingIcon = OrbitIcons.Expand,
        trailingDescription = "Full screen",
        onTrailing = onFullScreen,
        onOpenKeyboard = onKeyboard,
        footer = {
            Text(
                // The one caveat, from `orbitctl plugins`: relative motion, buttons, scroll and keys
                // work; absolute positioning needs a screencast-associated session. Said here because
                // someone who expects a tap to land where they touched should find out on this screen
                // rather than by trying.
                //
                // In the words of someone using a touchpad, not of the D-Bus session behind it. It said
                // "screencast-associated session — `orbitctl input on virtual`" until 2026-09-26: a
                // terminal command, backticks and all, on a phone. What the user needs is the behaviour;
                // the command belongs in the docs, where the person running it will be.
                "Works like a laptop touchpad: the pointer moves from where it is, not to where you touch.",
                style = Orbit.type.metricSmall,
                color = Orbit.colors.dim,
                modifier = Modifier.padding(start = 4.dp, end = 4.dp, bottom = 8.dp),
            )
        },
    )
}

/**
 * The pad with the whole window, and nothing on screen but its own controls.
 *
 * Not a second activity. A new `Activity` would mean a second [TrackpadPad], a second `keepScreenOn`, and
 * a lifecycle handover in the middle of a gesture — and the handover is the dangerous part, because the
 * pause that comes with it releases a held button. This is the same composition with the app bar and the
 * nav bar taken away, so entering and leaving full screen cannot drop a drag.
 */
@Composable
fun TrackpadFullScreen(onClose: () -> Unit) {
    PadSurface(
        modifier = Modifier.background(Orbit.colors.surface).padding(10.dp),
        trailingIcon = OrbitIcons.Collapse,
        trailingDescription = "Leave full screen",
        onTrailing = onClose,
    )
}

/**
 * The keyboard, with the whole window and nothing else on it.
 *
 * A `PadSurface` with the keyboard already open, which looks indirect and is not: the keyboard sends
 * every keystroke through a `TrackpadPad`, and `PadSurface` is what creates one and keeps it attached.
 * Composing the keyboard without it would give a screen with no way to reach the laptop — the failure
 * this file already hit once by disposing the pad.
 */
@Composable
fun TrackpadKeyboardScreen(onClose: () -> Unit) {
    PadSurface(
        modifier = Modifier,
        trailingIcon = OrbitIcons.Collapse,
        trailingDescription = "Close",
        onTrailing = onClose,
        onKeyboardExit = onClose,
    )
}

/**
 * The pad and its controls, in whichever of the two arrangements the window calls for.
 *
 * **Landscape puts the pad on the right.** Held in two hands in landscape, the right thumb is where the
 * pad has to be, so the controls take the left — the hand that is not moving the pointer. Rotation is
 * never forced: a wider pad is a better pad, but turning the phone is the user's decision, and forcing it
 * would re-map the laptop's pointer under someone who only wanted a bigger target.
 */
@Composable
private fun PadSurface(
    modifier: Modifier,
    trailingIcon: ImageVector,
    trailingDescription: String,
    onTrailing: () -> Unit,
    /**
     * Open with the keyboard already up, and exit by calling this instead of returning to the pad.
     *
     * Set when this instance *is* the keyboard screen. `null` means the keyboard trigger asks the caller
     * to open one — see [onOpenKeyboard] — because the tab cannot show a full-window keyboard from
     * inside the Scaffold it is a page of.
     */
    onKeyboardExit: (() -> Unit)? = null,
    /** What the keyboard trigger does when this instance is not the keyboard screen. */
    onOpenKeyboard: (() -> Unit)? = null,
    footer: @Composable ColumnScope.() -> Unit = {},
) {
    val state = rememberPadState()
    if (onKeyboardExit != null && !state.keyboard) state.keyboard = true

    // ── The keyboard is drawn OVER the pad, never instead of it ────────────────
    //
    // The first version returned early here, and the keyboard did not type. The pad was then not
    // composed, so `AndroidView` disposed it, so the view detached — and `TrackpadPad.onDetachedFromWindow`
    // cancels the `drain` coroutine that is the **only consumer** of its `critical` channel. Every
    // keystroke was queued into a channel nothing read, and `criticalSend` counts a successful `trySend`
    // as sent, so the counters agreed that it had worked.
    //
    // That is the same failure `TrackpadPad`'s own comment records from the extraction — *"buttons, the
    // click zones, keys and text all queued into an unbounded channel that nothing ever read"* — and it
    // notes precisely why it is hard to see: motion takes a different path and keeps working, so the
    // symptom is "the pointer works but nothing clicks". Reintroduced by detaching the view, and worth
    // the long comment because the next person to reach for an early return here will hit it again.
    //
    // The keyboard therefore sits in a Box above the pad and swallows every touch that is not a key, so
    // nothing reaches the pad underneath.
    Box(modifier.fillMaxSize()) {
        PadBody(state, trailingIcon, trailingDescription, onTrailing, onOpenKeyboard, footer)
        if (state.keyboard) {
            TypewriterKeyboard(
                pad = state.view,
                mods = state.mods,
                onClose = onKeyboardExit ?: { state.keyboard = false },
            )
        }
    }
}

/** The pad and its chrome. Split out only so the keyboard can be layered over it without an early return. */
@Composable
private fun PadBody(
    state: PadState,
    trailingIcon: ImageVector,
    trailingDescription: String,
    onTrailing: () -> Unit,
    onOpenKeyboard: (() -> Unit)?,
    footer: @Composable ColumnScope.() -> Unit,
) {
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val landscape = maxWidth > maxHeight
        if (landscape) {
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                // Everything but the pad, in the column between the navigation rail and the pad:
                // instruction line, joystick, buttons, top to bottom. Asked for in those words — "i want
                // it to be placed between the side bar and the track pad and the buttons for extra
                // keys/typing/fullscreen and the text that says tap and two finger" — and the column had
                // the room already: before this it held two lines of text at the top, three 44dp circles
                // at the bottom, and about 250dp of nothing in between.
                //
                // 240dp wide rather than 200dp, because the width is what caps the joystick here: the
                // column's spare height is ~250dp, so at 200dp the joystick was 200dp for no reason
                // other than the column being narrower than it needed to be. 240dp is its cap, and the
                // pad still gets ~580dp of the ~830dp available.
                Column(
                    Modifier.width(240.dp).fillMaxHeight(),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    StatusLine(state.status)
                    // The joystick takes the middle, which is also what pushes the triggers to the
                    // bottom where a thumb is — the `Spacer(weight)` that used to do that is gone
                    // because this does the same job with something in it.
                    //
                    // It *fills* the middle rather than being centred in it by a `Box`. That is not a
                    // simplification: a centred `AndroidView` gets a placement offset, and on the device
                    // that put the joystick's hit test 30 px above the rings it drew. Filling the slot
                    // leaves nothing to offset, and the view centres its own circle inside itself.
                    HostedJoystick(state, Modifier.fillMaxWidth().weight(1f))
                    Panels(state)
                    Triggers(state, trailingIcon, trailingDescription, onTrailing, onOpenKeyboard)
                }
                PadHost(state, Modifier.weight(1f).fillMaxHeight(), joystickHosted = true)
            }
        } else {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                StatusLine(state.status)
                PadHost(
                    state,
                    Modifier
                        .fillMaxWidth()
                        // A floor as well as a share: with a panel open the pad would otherwise be
                        // squeezed to a strip, and a pad you cannot land a thumb on is not a pad.
                        .heightIn(min = 180.dp)
                        .weight(1f)
                        // Above the rows below it, and only for the joystick's sake: its expansion is
                        // drawn past the card's bottom edge, and a later sibling in this column would
                        // otherwise paint its own background over that half of the bloom. The two never
                        // overlap at rest, so raising the card changes nothing else.
                        .zIndex(1f),
                )
                Panels(state)
                Triggers(state, trailingIcon, trailingDescription, onTrailing, onOpenKeyboard)
                footer()
            }
        }
    }
}

/**
 * What a host needs to know about the pad it is showing, plus which panel is open.
 *
 * The view is the source of truth for the first three; this mirrors them into snapshot state so the
 * controls can redraw. [holding] in particular is the *pad's* latch — a Hold chip tracking a separate
 * boolean would disagree with the laptop the first time a long-press drag set it.
 */
private class PadState {
    var view by mutableStateOf<TrackpadPad?>(null)
    var status by mutableStateOf<String?>(null)
    var holding by mutableStateOf(false)
    var reverse by mutableStateOf(false)

    /**
     * Whether the pad found room for its joystick. Assumed true until it says otherwise, so the arrow
     * row does not flash into existence on the first frame of every portrait layout.
     */
    var joystick by mutableStateOf(true)

    /**
     * Whether the joystick's card has room for the four corner keys — Esc, Tab, Super, Bksp.
     *
     * They live in the corners of the portrait card, where a circle cannot reach; landscape's column is
     * exactly as wide as the circle, so there they come back as chips. Assumed *false* until the pad says
     * otherwise, the opposite way round from [joystick], because the failure to avoid here is a key that
     * is nowhere: a chip that appears and then goes is better than one that never came.
     */
    var corners by mutableStateOf(false)

    /**
     * The modifiers the pad is holding down for us — Ctrl, Alt, Shift, Super, in any combination.
     *
     * Mirrored from the pad rather than tracked here for the same reason [holding] is: the pad is what
     * sent the press, the corner keys can latch Super without this panel being open at all, and a chip
     * showing its own idea of the state would disagree with the laptop the first time they differed.
     */
    var mods by mutableStateOf<Set<Int>>(emptySet())

    /** At most one, because two open panels would leave no pad. */
    var open by mutableStateOf(Panel.NONE)

    /** Whether the full-screen keyboard is covering the pad. */
    var keyboard by mutableStateOf(false)
}

private enum class Panel { NONE, KEYS, TYPE }

@Composable
private fun rememberPadState(): PadState = remember { PadState() }

/**
 * The two circles that hide everything, and the one that changes the window.
 *
 * The keys trigger turns amber while the left button is latched. A latch left down is the failure that
 * selects everything the pointer then passes over, and hiding its control must not also hide its state:
 * the status line says it in words, and this says it at a glance from across the screen.
 */
@Composable
private fun Triggers(
    state: PadState,
    trailingIcon: ImageVector,
    trailingDescription: String,
    onTrailing: () -> Unit,
    onOpenKeyboard: (() -> Unit)?,
) {
    Row(
        Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Trigger(
            icon = OrbitIcons.Keys,
            description = "Keys",
            on = state.open == Panel.KEYS,
            warn = state.holding,
            onClick = { state.open = if (state.open == Panel.KEYS) Panel.NONE else Panel.KEYS },
        )
        Trigger(
            icon = OrbitIcons.Type,
            description = "Type on the laptop",
            on = state.open == Panel.TYPE,
            onClick = { state.open = if (state.open == Panel.TYPE) Panel.NONE else Panel.TYPE },
        )
        // The full-screen keyboard. A separate trigger from Type, because they are different things
        // that look similar: Type sends *text* through a field the phone's IME fills, and this sends
        // *keystrokes* — so Ctrl+S arrives as Ctrl+S rather than as the letter s. See [TypewriterKeyboard].
        Trigger(
            icon = OrbitIcons.Keyboard,
            description = "Full keyboard",
            on = state.keyboard,
            warn = state.mods.isNotEmpty(),
            onClick = { onOpenKeyboard?.invoke() ?: run { state.keyboard = true } },
        )
        Spacer(Modifier.weight(1f))
        Trigger(icon = trailingIcon, description = trailingDescription, onClick = onTrailing)
    }
}

/**
 * One panel, expanding out of the trigger that owns it.
 *
 * `expandVertically` towards the bottom, so the panel grows *out of* the row of triggers rather than
 * appearing above it — the whole read is that the button opened into this. EXPAND (320 ms) because
 * something is coming into existence; the opacity takes the non-overshoot curve because it is clamped,
 * exactly as `components.js::spring` documents.
 *
 * Under reduced motion both specs are `snap()`, so the panel is simply *there* — reachable and legible
 * with no motion at all. That is the contract inherited from the desktop, not a special case.
 */
@Composable
private fun Panels(state: PadState) {
    val enter = expandVertically(orbitSpec(OrbitMotion.EXPAND), expandFrom = Alignment.Bottom) +
        fadeIn(orbitSpec(OrbitMotion.EXPAND, overshoot = false))
    val exit = shrinkVertically(orbitSpec(OrbitMotion.MORPH), shrinkTowards = Alignment.Bottom) +
        fadeOut(orbitSpec(OrbitMotion.TAP, overshoot = false))

    AnimatedVisibility(visible = state.open == Panel.KEYS, enter = enter, exit = exit) {
        KeysPanel(state)
    }
    AnimatedVisibility(visible = state.open == Panel.TYPE, enter = enter, exit = exit) {
        TypePanel(state, onDone = { state.open = Panel.NONE })
    }
}

/**
 * The keys, and the two latches.
 *
 * Stays open when a key is pressed, because pressing several in a row is the normal case — Esc then Tab
 * then Enter is one thought, not three. Closing after each would make the panel the slowest way to reach
 * a keyboard that exists.
 *
 * The numbers come from `TrackpadPad`'s companion rather than being retyped here: they are evdev codes
 * and X11 keysyms, and its note explains why a wrong one fails silently instead of loudly —
 * `KEYCODE_ENTER` is 66, which is a perfectly valid keysym for `B`.
 */
@Composable
private fun KeysPanel(state: PadState) {
    val c = Orbit.colors
    val pad = state.view
    Column(
        Modifier
            .fillMaxWidth()
            .background(c.card, RoundedCornerShape(Orbit.radii.card))
            .padding(8.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        // Five latches and nothing else. Every plain key this panel used to hold is somewhere better
        // now: the four directions and Home/End/PgUp/PgDn are the joystick's rings, Enter is its
        // double-tap centre, and Esc/Tab/Super/Bksp are the four corners of its card. What is left is the
        // set that has no gesture *because it is held rather than pressed* — a latched left button, a
        // scroll direction, and the three keyboard modifiers.
        //
        // Ctrl, Alt and Shift are toggles and several may be on at once, which is the whole point: a
        // modifier you have to hold with one thumb while aiming with the other is a modifier you cannot
        // use on a phone. They light up while they are down, and the status line says so in words, both
        // for the same reason the Hold chip does — a latch nobody can see is a trap.
        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            KeyChip("Hold", Modifier.weight(1f), on = state.holding) { pad?.toggleHold() }
            KeyChip("Rev", Modifier.weight(1f), on = state.reverse) {
                val p = pad ?: return@KeyChip
                p.reverseScrollEnabled = !p.reverseScrollEnabled
                state.reverse = p.reverseScrollEnabled
            }
            KeyChip("Ctrl", Modifier.weight(1f), on = TrackpadPad.KS_CONTROL_L in state.mods) {
                pad?.toggleModifier(TrackpadPad.KS_CONTROL_L)
            }
            KeyChip("Alt", Modifier.weight(1f), on = TrackpadPad.KS_ALT_L in state.mods) {
                pad?.toggleModifier(TrackpadPad.KS_ALT_L)
            }
            KeyChip("Shift", Modifier.weight(1f), on = TrackpadPad.KS_SHIFT_L in state.mods) {
                pad?.toggleModifier(TrackpadPad.KS_SHIFT_L)
            }
        }
        // The four that moved to the joystick's corners, back again on the layouts that have no corners
        // to put them in — landscape, where the joystick's column is exactly as wide as its circle. A
        // fallback, not a duplicate: the two are never on screen at once. Super latches here too, on a
        // long press, so the behaviour does not change with the orientation; the corner explains itself
        // by being large, and this one has the status line.
        if (!state.corners) {
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                KeyChip("Esc", Modifier.weight(1f)) { pad?.tapKeySym(TrackpadPad.KS_ESCAPE) }
                KeyChip("Tab", Modifier.weight(1f)) { pad?.tapKeySym(TrackpadPad.KS_TAB) }
                KeyChip("Bksp", Modifier.weight(1f)) { pad?.tapKeySym(TrackpadPad.KS_BACKSPACE) }
                KeyChip(
                    "Super",
                    Modifier.weight(1f),
                    on = TrackpadPad.KS_SUPER_L in state.mods,
                    onLongClick = { pad?.toggleModifier(TrackpadPad.KS_SUPER_L) },
                ) {
                    val p = pad ?: return@KeyChip
                    if (TrackpadPad.KS_SUPER_L in state.mods) p.toggleModifier(TrackpadPad.KS_SUPER_L)
                    else p.tapKeySym(TrackpadPad.KS_SUPER_L)
                }
            }
        }
        // ...and back they come, on exactly the layouts where the joystick could not fit — landscape,
        // where the pad's height is what the rotation was for and the joystick steps aside rather than
        // take it. This is a fallback, not the redundancy that was removed: the two are never both on
        // screen. Page Up/Down and the Ctrl+ variants are not restored, because they never had chips.
        if (!state.joystick) {
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                KeyChip("Home", Modifier.weight(1f)) { pad?.tapKeySym(TrackpadPad.KS_HOME) }
                KeyChip("←", Modifier.weight(1f)) { pad?.tapKeySym(TrackpadPad.KS_LEFT) }
                KeyChip("↑", Modifier.weight(1f)) { pad?.tapKeySym(TrackpadPad.KS_UP) }
                KeyChip("↓", Modifier.weight(1f)) { pad?.tapKeySym(TrackpadPad.KS_DOWN) }
                KeyChip("→", Modifier.weight(1f)) { pad?.tapKeySym(TrackpadPad.KS_RIGHT) }
                KeyChip("End", Modifier.weight(1f)) { pad?.tapKeySym(TrackpadPad.KS_END) }
            }
        }
    }
}

/**
 * The type-and-send field.
 *
 * Focused as it opens, because opening it *is* the request to type — the keyboard is coming either way,
 * and a field that needed a second tap would be a panel standing between the user and the thing they
 * asked for. It closes on send, which is the opposite of [KeysPanel] and for the opposite reason: a sent
 * line is finished, where a pressed key usually is not.
 */
@Composable
private fun TypePanel(state: PadState, onDone: () -> Unit) {
    val c = Orbit.colors
    val pad = state.view
    var typed by remember { mutableStateOf("") }
    val focus = remember { FocusRequester() }

    LaunchedEffect(Unit) { runCatching { focus.requestFocus() } }

    val send = { withReturn: Boolean ->
        if (pad?.sendText(typed) == true) {
            typed = ""
            // Send, then Return — two ops, because `type_text` carries no newline and a multi-line field
            // would put one in the string for the laptop to interpret anyway.
            if (withReturn) pad.tapKeySym(TrackpadPad.KS_RETURN)
            onDone()
        }
    }

    Row(
        Modifier
            .fillMaxWidth()
            .background(c.card, RoundedCornerShape(Orbit.radii.card))
            .padding(8.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            Modifier
                .weight(1f)
                .height(38.dp)
                .background(c.chip, RoundedCornerShape(Orbit.radii.tile))
                .padding(horizontal = 12.dp),
            contentAlignment = Alignment.CenterStart,
        ) {
            if (typed.isEmpty()) {
                Text("text to type on the laptop", style = Orbit.type.metricSmall, maxLines = 1)
            }
            BasicTextField(
                value = typed,
                onValueChange = { typed = it },
                singleLine = true,
                textStyle = TextStyle(fontSize = 13.sp, color = c.fg),
                cursorBrush = SolidColor(c.accent),
                // Sent as a whole string, never per keystroke: the keyboard's autocorrect rewrites what
                // has already been typed, and per-keystroke forwarding would send words the laptop then
                // has to un-type. `TrackpadActivity`'s own note carries that argument in full.
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                keyboardActions = KeyboardActions(onSend = { send(false) }),
                // Height on the row, not on the field: a `BasicTextField` given a fixed height draws its
                // text at the top of it, which was measured on the device — the query sat a line above
                // the placeholder it replaced.
                modifier = Modifier.fillMaxWidth().focusRequester(focus),
            )
        }
        KeyChip("Send", Modifier.width(58.dp)) { send(false) }
        KeyChip("↵", Modifier.width(44.dp)) { send(true) }
    }
}

/**
 * The pad itself, wrapped and framed.
 *
 * `onRelease` **and** a lifecycle observer, because they cover two different departures and only one of
 * them is a disposal. Swiping to another tab disposes the page and `onRelease` runs; pressing Home or
 * taking a call disposes nothing, so without the `ON_PAUSE` observer the left button would stay down on
 * the laptop with no further events coming — which selects everything the pointer then passes over.
 * `TrackpadActivity` guards the identical failure in its own `onPause`; this is the embedded equivalent.
 */
@Composable
private fun PadHost(
    state: PadState,
    modifier: Modifier,
    /** Landscape places the joystick itself, in the column beside the pad — see [HostedJoystick]. */
    joystickHosted: Boolean = false,
) {
    val c = Orbit.colors
    // `androidx.compose.ui.platform.LocalLifecycleOwner`, deprecated in favour of the one in
    // `lifecycle-runtime-compose` — an artifact this project does not depend on. `MainActivity` already
    // uses this one for the same reason, and adding a dependency to silence a warning would be the wrong
    // trade for one observer.
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    // Read off the palette in use rather than from `isSystemInDarkTheme`, so it cannot disagree with the
    // colours actually being drawn if the theme is ever given an explicit `dark`.
    val frosted = c.surface.luminance() < 0.5f
    // The card's rounding, and it is handed *to* the pad rather than applied around it.
    //
    // `Modifier.clip` here is what it used to be, and it clipped the joystick: in portrait the joystick's
    // expansion is drawn past its own bottom edge and out of this box, and a clip shears it off flat
    // across the card's bottom — which on the device reads as a rendering fault. Nothing about a clip can
    // be made selective, so the pad rounds its own opaque column to this radius instead and this box only
    // paints itself round. See `TrackpadPad.cornerRadiusDp`.
    val radius = Orbit.radii.heroLarge

    DisposableEffect(lifecycle, state.view) {
        val v = state.view
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_PAUSE) {
                v?.flushPending()
                v?.releaseAll()
            }
        }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }

    Box(
        modifier
            // Drawn *over* the pad rather than behind it: the pad view is opaque, so a background here
            // would never be seen. `drawWithContent` is the only ordering that puts a highlight on top of
            // an embedded View without giving that View a layer of its own.
            .drawWithContent {
                drawContent()
                // The frosting moved into the pad itself.
                //
                // A 0.80 scrim was drawn here so the light pad would not read as a hole punched in a
                // dark tab. It fixed the base and ruined everything drawn on it: the seam between the
                // click zones dimmed to invisibility and the violet touch glow became a muddy blot —
                // which came back as "the animation is not visible and the partition doesn't appear".
                // Two owners of one surface was the fault, not the scrim.
                //
                // TrackpadPad.onDarkSurface now picks a dark frosted palette inside the pad, where the
                // glow can be near-white and the seam *lighter* than the pad — how light through glass
                // behaves, and something a scrim on top can only undo.
                //
                // Round rects rather than rects because nothing clips this box any more: these two used
                // to be square and were cut to shape by the clip that is gone.
                val corner = CornerRadius(radius.toPx())
                drawRoundRect(
                    brush = Brush.linearGradient(
                        0f to Color.White.copy(alpha = 0.10f),
                        0.5f to Color.White.copy(alpha = 0.03f),
                        1f to Color.White.copy(alpha = 0f),
                        start = Offset.Zero,
                        end = Offset(size.width, size.height),
                    ),
                    cornerRadius = corner,
                )
                // The edge. One device pixel, so it reads as a boundary rather than as a border.
                //
                // Half a pixel wide and drawn a quarter of one inside, which is a strange-looking way to
                // write "1 dp" and is the point: a stroke straddles the path it follows, so the 1 dp
                // stroke this used to be was half outside the box and the clip shaved that half off.
                // Asking for the whole 1 dp now that nothing clips makes the card's outline visibly
                // brighter — compared corner-to-corner in a screenshot — and inset by its full width it
                // is brighter still. What is wanted is the *inner half* of the old stroke, exactly.
                val edge = 1.dp.toPx() / 2f
                drawRoundRect(
                    brush = Brush.verticalGradient(
                        0f to Color.White.copy(alpha = 0.20f),
                        0.4f to Color.White.copy(alpha = 0.05f),
                        1f to Color.White.copy(alpha = 0.10f),
                    ),
                    topLeft = Offset(edge / 2f, edge / 2f),
                    size = Size(size.width - edge, size.height - edge),
                    cornerRadius = CornerRadius(radius.toPx() - edge / 2f),
                    style = Stroke(width = edge),
                )
            }
            .background(c.artBg, RoundedCornerShape(radius)),
    ) {
        AndroidView(
            factory = { ctx ->
                TrackpadPad(ctx).also { v ->
                    v.onStatus = { state.status = it }
                    v.onHoldChanged = { state.holding = it }
                    v.onJoystickShown = { state.joystick = it }
                    v.onCornerKeysShown = { state.corners = it }
                    v.onModifiersChanged = { state.mods = it.toSet() }
                    // Read from the palette actually in use rather than from `isSystemInDarkTheme`, so it
                    // cannot disagree with the colours being drawn around it.
                    v.onDarkSurface = frosted
                    v.cornerRadiusDp = radius.value
                    v.joystickHosted = joystickHosted
                    state.reverse = v.reverseScrollEnabled
                    state.view = v
                }
            },
            modifier = Modifier.fillMaxSize(),
            update = { v ->
                v.onDarkSurface = frosted
                v.cornerRadiusDp = radius.value
                v.joystickHosted = joystickHosted
            },
            onRelease = {
                it.flushPending()
                it.releaseAll()
            },
        )
    }
}

/**
 * The joystick, placed by this file rather than by the pad.
 *
 * It is the same [TrackpadPad.Joystick] the pad puts under itself in portrait, bound to the same pad —
 * so it shares the send paths, the palette and every gesture rule, and there is exactly one
 * implementation of them. What differs is only where it sits.
 *
 * It can only be built once the pad exists, because it sends through it. The pad is composed *after*
 * this in the Row, so on the very first frame `state.view` is still null and nothing is drawn here; the
 * factory sets `state.view`, that recomposes, and the joystick appears on the next frame. One frame,
 * once, on entering landscape.
 */
@Composable
private fun HostedJoystick(state: PadState, modifier: Modifier) {
    val pad = state.view ?: return
    AndroidView(
        modifier = modifier,
        factory = { ctx ->
            TrackpadPad.Joystick(ctx, pad).also { j ->
                // In landscape this instance owns the signal, because the pad's own joystick is
                // deliberately absent and must not be the thing reporting "no joystick".
                j.onShown = { state.joystick = it }
            }
        },
        // Not the pad's `releaseAll`: this view is not the pad's child here, so nothing else would let
        // go of its repeat timer when the page goes away.
        onRelease = { it.abandon() },
    )
}

/** One line of what the pad is doing, or the gestures when it has nothing to report. */
@Composable
private fun StatusLine(status: String?) {
    Text(
        // The joystick is named here because its outer rings are the one part of this screen that
        // cannot be discovered by trying: they commit on release, so someone who pushes out and lifts
        // has already sent the key by the time they find out it existed.
        status ?: "tap = left · two-finger tap = right · two-finger drag = scroll · hold then drag · " +
            "joystick = arrows, push further for Home/End/PgUp/PgDn, further again for Ctrl+",
        style = Orbit.type.metricSmall,
        // Five, not three. Landscape gives this line a 200 dp column and the joystick's half of the
        // sentence pushed it past three lines there — measured on the device, where it read
        // "push further for Home/End/PgUp/" and stopped mid-word. The column has the room; nothing sits
        // between this and the panels but a spacer.
        maxLines = 5,
        modifier = Modifier.padding(horizontal = 4.dp),
    )
}

/**
 * A trigger: 44dp, circular, icon only.
 *
 * Icon only because a label under a trackpad is the chrome this layout exists to remove, and because
 * these three are the only controls on the screen — there is nothing for them to be confused with. The
 * `contentDescription` carries the name for anyone who cannot see the glyph.
 */
@Composable
private fun Trigger(
    icon: ImageVector,
    description: String,
    on: Boolean = false,
    /** The pad has a latch down. Amber, because it is the state that quietly ruins a selection. */
    warn: Boolean = false,
    onClick: () -> Unit,
) {
    val c = Orbit.colors
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.9f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "trigger-press",
    )
    // An eighth of a turn while the panel is open, so the circle reads as the same object in another
    // state rather than as a different button. MORPH, so it lands as the panel finishes expanding.
    val turn by animateFloatAsState(
        targetValue = if (on) 45f else 0f,
        animationSpec = orbitSpec(OrbitMotion.MORPH),
        label = "trigger-turn",
    )
    Box(
        Modifier
            .scale(press)
            .size(44.dp)
            .background(
                when {
                    warn -> c.warning.copy(alpha = 0.22f)
                    on -> c.accentSoft
                    else -> c.card
                },
                RoundedCornerShape(Orbit.radii.pill),
            )
            .clickable(
                interactionSource = interactions,
                indication = LocalIndication.current,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            icon,
            description,
            Modifier.size(19.dp).rotate(turn),
            tint = when {
                warn -> c.warning
                on -> c.accentText
                else -> c.fg
            },
        )
    }
}

/**
 * One key inside a panel. 38dp — under the 48dp minimum for a lone target, and deliberately.
 *
 * These are a dense grid of identical neighbours inside a panel the user opened on purpose, which is the
 * case that minimum is least about. The alternative was three rows of keys becoming five, and the pad
 * losing 100dp of height every time the keys were open: a smaller pad costs more accuracy than the extra
 * 10dp buys back.
 */
// `combinedClickable` is still marked experimental in this Compose version, and it is the only opt-in
// in the app. The alternative was `detectTapGestures` in a raw `pointerInput`, which would have meant
// driving the press state and the ripple by hand for one chip out of a dozen — more code, and a chip that
// responds visibly differently from its neighbours. The API itself has been stable for years.
@OptIn(androidx.compose.foundation.ExperimentalFoundationApi::class)
@Composable
private fun KeyChip(
    label: String,
    modifier: Modifier = Modifier,
    /** A latched control that is currently on. An accent ground, not a badge. */
    on: Boolean = false,
    /** Only Super has one: a long press latches the modifier instead of tapping the key. */
    onLongClick: (() -> Unit)? = null,
    onClick: () -> Unit,
) {
    val c = Orbit.colors
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 0.93f else 1f,
        animationSpec = orbitSpec(OrbitMotion.TAP, overshoot = !pressed),
        label = "key-press",
    )
    Box(
        modifier
            .scale(press)
            .height(38.dp)
            .background(if (on) c.accent else c.chip, RoundedCornerShape(Orbit.radii.tile))
            .combinedClickable(
                interactionSource = interactions,
                indication = LocalIndication.current,
                onLongClick = onLongClick,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            label,
            fontSize = 12.sp,
            fontWeight = FontWeight.Bold,
            color = if (on) Color.White else c.fg,
            maxLines = 1,
        )
    }
}
