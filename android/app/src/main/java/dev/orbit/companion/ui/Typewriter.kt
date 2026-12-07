package dev.orbit.companion.ui

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ActivityInfo
import android.view.HapticFeedbackConstants
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.waitForUpOrCancellation
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import dev.orbit.companion.TrackpadPad
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch







/**
 * A full-screen keyboard for the laptop, drawn as keys.
 *
 * ## Why this exists when the phone has a keyboard
 *
 * *"i also want to have a full screen keyboard - oen with actual key (maybe we have design it as a
 * typewriter) and also it reacts to holding ctrl and other keys."* The phone's own IME can already type
 * into the trackpad's text field, and that is a different thing: it sends *text*, one committed string at
 * a time, through a field that has to have focus. This sends **keystrokes** — so Ctrl+S reaches the
 * laptop as Ctrl+S rather than as the letter s, arrows move a cursor rather than a caret in a text box,
 * and Escape is a key rather than an impossibility.
 *
 * ## It shares the pad's modifier state, and that is not an optimisation
 *
 * Every keystroke goes through the [TrackpadPad] instance the trackpad screen already owns, via
 * `tapKeySym` and `toggleModifier`. The backlog's note for this item is explicit about why: a keyboard
 * with its own notion of which modifiers are down *would fight the extra-keys row*, and the symptom is a
 * Shift that sticks down on the laptop with nothing on the phone able to lift it — every later keystroke
 * arriving as a capital. There is one set of latches, in one object, rendered by both surfaces.
 *
 * That is also why a modifier here is a **latch** rather than a hold. A held key needs a finger to stay
 * on it, and a finger on Ctrl cannot also press S. Latching is the only shape that works on a
 * touchscreen, and it is what the pad already does.
 *
 * ## Unshifted keysyms, deliberately
 *
 * A letter key sends `a`, never `A`, even with Shift latched. The laptop's compositor applies held
 * modifiers exactly as it does for a physical keyboard — the modifier is genuinely down, bracketed around
 * the tap — so sending the shifted keysym *as well* would be asking for a capital twice and would get one
 * character right and every punctuation key wrong. The same reasoning covers the number row: Shift+2 is
 * whatever the laptop's own layout says it is, which is not this phone's business to guess.
 */
/**
 * How long the exit holds the restored orientation before releasing it.
 *
 * 700 ms: a rotation animation on this device is ~400 ms, and releasing mid-animation lets the system
 * decide again before the new orientation has been applied — which puts it straight back.
 */
private const val ORIENTATION_SETTLE_MS = 700L

/** How far a cap stands above its shoulder, and therefore how far it travels when pressed. */
private val SHOULDER = 3.dp

/**
 * Pause before a held key starts repeating, and the gap between repeats.
 *
 * 380 ms and 45 ms are close to a Linux console's own defaults, which is the right reference: this is
 * driving a laptop, and a repeat rate that disagrees with the one the user already has on that machine
 * would feel wrong in a way nobody could name.
 */
private const val REPEAT_DELAY_MS = 380L
private const val REPEAT_INTERVAL_MS = 45L

private data class Key(
    val label: String,
    val keysym: Int,
    /** Width as a multiple of one letter key. */
    val span: Float = 1f,
    /** A latching modifier rather than a keystroke. */
    val mod: Boolean = false,
    /** Drawn quieter than a letter — the keys that are not what you came to type. */
    val quiet: Boolean = false,
)

/** X11 keysyms for printable ASCII are the ASCII codes themselves, which is why these are just chars. */
private fun ch(c: Char, span: Float = 1f) = Key(c.uppercase(), c.code, span)

private val ROW_NUM = listOf(
    ch('`'), ch('1'), ch('2'), ch('3'), ch('4'), ch('5'), ch('6'), ch('7'), ch('8'), ch('9'),
    ch('0'), ch('-'), ch('='),
    Key("⌫", TrackpadPad.KS_BACKSPACE, span = 1.6f, quiet = true),
)

private val ROW_TOP = listOf(
    Key("⇥", TrackpadPad.KS_TAB, span = 1.4f, quiet = true),
    ch('q'), ch('w'), ch('e'), ch('r'), ch('t'), ch('y'), ch('u'), ch('i'), ch('o'), ch('p'),
    ch('['), ch(']'), ch('\\', span = 1.2f),
)

private val ROW_HOME = listOf(
    Key("esc", TrackpadPad.KS_ESCAPE, span = 1.6f, quiet = true),
    ch('a'), ch('s'), ch('d'), ch('f'), ch('g'), ch('h'), ch('j'), ch('k'), ch('l'),
    ch(';'), ch('\''),
    Key("⏎", TrackpadPad.KS_RETURN, span = 1.8f),
)

private val ROW_BOTTOM = listOf(
    Key("shift", TrackpadPad.KS_SHIFT_L, span = 2.1f, mod = true),
    ch('z'), ch('x'), ch('c'), ch('v'), ch('b'), ch('n'), ch('m'),
    ch(','), ch('.'), ch('/'),
    Key("↑", TrackpadPad.KS_UP, quiet = true),
)

private val ROW_MODS = listOf(
    Key("ctrl", TrackpadPad.KS_CONTROL_L, span = 1.6f, mod = true),
    Key("super", TrackpadPad.KS_SUPER_L, span = 1.6f, mod = true),
    Key("alt", TrackpadPad.KS_ALT_L, span = 1.4f, mod = true),
    Key("space", ' '.code, span = 5f),
    Key("←", TrackpadPad.KS_LEFT, quiet = true),
    Key("↓", TrackpadPad.KS_DOWN, quiet = true),
    Key("→", TrackpadPad.KS_RIGHT, quiet = true),
)

private val ROWS = listOf(ROW_NUM, ROW_TOP, ROW_HOME, ROW_BOTTOM, ROW_MODS)

@Composable
internal fun TypewriterKeyboard(
    pad: TrackpadPad?,
    /** Modifiers the *pad* is holding, from the extra-keys row. Rendered as held; never changed here. */
    mods: Set<Int>,
    onClose: () -> Unit,
) {
    // ── The latches live here, not on the laptop ────────────────────────────────
    //
    // They used to be sent straight through to `toggleModifier`, which really presses the modifier and
    // leaves it down. That **turned on Slow Keys on the laptop**: GNOME arms a set of keyboard
    // accessibility shortcuts by default, one of which is *hold Shift for eight seconds*, and a latch is
    // a UI state that sits there for as long as someone takes to decide what to type. The user's own
    // physical keyboard then needed a 300 ms press per key, which they reported — correctly — as the two
    // keyboards not being independent.
    //
    // So a latch is now intent, held on this phone, and applied atomically per keystroke by
    // [TrackpadPad.tapKeyWithMods]. The modifier is down for the length of a keystroke instead of the
    // length of a thought.
    //
    // `rememberSaveable` so the landscape flip this screen requests does not silently drop a latch.
    var latched by rememberSaveable { mutableStateOf(setOf<Int>()) }
    // What is actually in force: ours, plus anything the pad is genuinely holding.
    val effective = latched + mods
    val c = Orbit.colors
    val ctx = LocalContext.current

    // ── Landscape, and nothing else on screen ──────────────────────────────────
    //
    // *"tha layout should always be landscape, not potrait and with fulls creen with nothing else visible
    // on screen, not even teh navigation bar. only a button as done to revert back. even if auto rotate is
    // off, it should be landscape and when pressed done, the phone layout stays as it was originally."*
    //
    // A keyboard is the one screen here with a fixed aspect: five rows of fourteen keys is a landscape
    // shape, and in portrait each cap would be about 24 dp wide, which is narrower than the finger meant
    // to hit it. So the orientation is *requested* rather than hoped for — `requestedOrientation`
    // overrides the system auto-rotate setting, which is what makes this work on a phone with rotation
    // locked.
    //
    // Restored on the way out, and by `onDispose` rather than by the Done button: leaving by the back
    // gesture, by the activity being recreated, or by anything else must put the phone back the way it
    // was found. The previous value is captured rather than assumed to be `UNSPECIFIED`, because this
    // activity may itself have been launched with an orientation.
    DisposableEffect(Unit) {
        val activity = ctx.findActivity()
        val previous = activity?.requestedOrientation
        // The *concrete* orientation, not just the requested one. Restoring `requestedOrientation` alone
        // is not enough and this was measured: the previous value is `UNSPECIFIED`, which means "the
        // system decides" — and with auto-rotate off the system's decision is to leave the phone wherever
        // it currently is, so Done closed the keyboard and left the phone sideways.
        //
        // So the exit *forces* the orientation it found, briefly, and then hands control back. Two steps,
        // because either alone is wrong: forcing without releasing would lock the app to portrait for
        // every other screen, and releasing without forcing does nothing at all.
        val wasPortrait = activity?.resources?.configuration?.orientation !=
            android.content.res.Configuration.ORIENTATION_LANDSCAPE
        activity?.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE

        // The app already hides the system bars, but they come back on a swipe and stay back — the
        // behaviour is `BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE` app-wide. Re-hidden here, because on this
        // screen an edge swipe is a plausible way to reach for a key near the edge.
        val window = activity?.window
        val controller = window?.let { WindowInsetsControllerCompat(it, it.decorView) }
        controller?.hide(WindowInsetsCompat.Type.systemBars())

        onDispose {
            controller?.show(WindowInsetsCompat.Type.systemBars())
            if (activity != null) {
                activity.requestedOrientation = if (wasPortrait) {
                    ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
                } else {
                    ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
                }
                // Then give it back. Delayed rather than immediate: setting it and unsetting it in the
                // same frame is indistinguishable from never having set it, and the rotation would not
                // happen. Long enough for the window to settle, short enough that nobody is holding the
                // phone waiting for rotation to work again.
                val restore = previous ?: ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
                activity.window?.decorView?.postDelayed({
                    // Guarded: by the time this runs the activity may be finishing, and setting an
                    // orientation on a dead activity is an exception rather than a no-op.
                    if (!activity.isFinishing && !activity.isDestroyed) {
                        activity.requestedOrientation = restore
                    }
                }, ORIENTATION_SETTLE_MS)
            }
        }
    }

    // Fills whatever it is given, which is the whole window — the *caller* is responsible for that, and
    // does it by composing this instead of the Scaffold rather than on top of it. A `Popup` was tried
    // first and is the wrong tool: it draws in its own wrap-content window, so the keyboard was alive,
    // held the landscape orientation it had requested, and rendered nothing at all.
    Column(
        Modifier
            .fillMaxSize()
            .background(c.surface)
            // Swallows anything that is not a key. Without it the pad underneath — which is deliberately
            // still composed, see Trackpad.kt — receives every touch that lands between two caps, and a
            // miss becomes a click on the laptop.
            .pointerInput(Unit) {
                awaitEachGesture {
                    awaitFirstDown(requireUnconsumed = false).consume()
                }
            }
            .padding(6.dp),
        verticalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 4.dp, vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                // The latched modifiers, in words, because a stuck Ctrl is the failure this screen can
                // most easily cause and a lit key is easy to miss on a keyboard full of keys.
                if (effective.isEmpty()) "Keyboard" else "Holding  ${modNames(effective)}",
                fontSize = 12.sp,
                fontWeight = FontWeight.Bold,
                color = if (effective.isEmpty()) c.dim else c.accent,
                modifier = Modifier.weight(1f),
            )
            KeyCap(
                key = Key("done", 0, span = 2f, quiet = true),
                lit = false,
                onPress = onClose,
                modifier = Modifier.width(70.dp).height(30.dp),
            )
        }

        for (row in ROWS) {
            Row(
                Modifier.fillMaxWidth().weight(1f),
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                for (k in row) {
                    KeyCap(
                        key = k,
                        lit = k.mod && k.keysym in effective,
                        onPress = {
                            if (k.mod) {
                                // A modifier the *pad* holds is not ours to unlatch — that latch belongs
                                // to the extra-keys row, where holding is deliberate because Ctrl+drag
                                // needs it. Tapping it here would release something this screen never
                                // pressed.
                                if (k.keysym !in mods) {
                                    latched = if (k.keysym in latched) {
                                        latched - k.keysym
                                    } else {
                                        latched + k.keysym
                                    }
                                }
                            } else {
                                pad?.tapKeyWithMods(k.keysym, effective)
                                // Modifiers stay latched across keystrokes, which is what the user asked
                                // for: *"its tapped once so its being pressed, tehn type anythign, adn
                                // then tap again the ctrl to release."* Nothing is cleared here.
                            }
                        },
                        modifier = Modifier.weight(k.span).fillMaxSize(),
                    )
                }
            }
        }
        Spacer(Modifier.height(2.dp))
    }
}

private fun modNames(mods: Set<Int>): String = mods.joinToString(" + ") {
    when (it) {
        TrackpadPad.KS_CONTROL_L -> "Ctrl"
        TrackpadPad.KS_SHIFT_L -> "Shift"
        TrackpadPad.KS_ALT_L -> "Alt"
        TrackpadPad.KS_SUPER_L -> "Super"
        else -> "?"
    }
}

/**
 * One key.
 *
 * The typewriter part is the *shoulder*: a darker slab behind the cap, offset downward by two pixels, so
 * a key reads as a thing standing above the deck rather than a rectangle painted on it. Cheaper than a
 * shadow — one extra Box, no blur — and it survives both palettes, which a soft shadow on a dark surface
 * does not.
 */
@Composable
private fun KeyCap(
    key: Key,
    lit: Boolean,
    onPress: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val c = Orbit.colors
    val view = LocalView.current
    val scope = rememberCoroutineScope()
    var down by remember { mutableStateOf(false) }

    // ── The cap travels ─────────────────────────────────────────────────────────
    //
    // A ripple was what this had, and on a key it reads as flat: a ripple is what a *surface* does when
    // touched, and a key is supposed to move. So the cap drops the full height of its own shoulder while
    // held — the shoulder is already there, so the travel costs no new drawing, and the key looks
    // bottomed-out rather than merely tinted.
    //
    // Snappier down than up (70 ms against 120 ms), because that is what a key feels like: the finger
    // drives it down and a spring returns it. Equal timings read as sluggish on the way in.
    val drop by animateDpAsState(
        targetValue = if (down) SHOULDER else 0.dp,
        animationSpec = tween(durationMillis = if (down) 70 else 120),
        label = "keycap-drop",
    )

    // Repeat only where repeating is a keyboard behaviour. A held *modifier* must not re-fire: these
    // latch, so a repeat would toggle it on and off many times a second and leave its state a coin
    // flip. Done must not repeat either, for reasons that need no explaining.
    val repeatable = !key.mod && key.keysym != 0

    Box(modifier) {
        // The shoulder. Full height minus nothing: the cap above it is what leaves it visible.
        Box(
            Modifier
                .fillMaxSize()
                .padding(top = SHOULDER)
                .clip(RoundedCornerShape(7.dp))
                .background(c.artLine),
        )
        Box(
            Modifier
                .fillMaxSize()
                // Padding rather than an offset, so the cap keeps its size as it moves — an offset would
                // slide it past the shoulder's bottom edge and show a sliver of background under it.
                .padding(top = drop, bottom = SHOULDER - drop)
                .clip(RoundedCornerShape(7.dp))
                .background(
                    when {
                        lit -> c.accent
                        key.quiet -> c.chip
                        else -> c.card
                    }
                )
                // ── Fires on press, not release, and repeats while held ──────────────
                //
                // A key that acts on release is a button. This is also what makes backspace usable at
                // all: holding it deletes, rather than needing one tap per character.
                //
                // `awaitEachGesture` rather than `clickable`, because `clickable` has no press-time
                // callback that survives a hold, and because the ripple it brings is the thing being
                // replaced. Consuming the down is what stops the pad underneath — deliberately still
                // composed, see Trackpad.kt — from also seeing it.
                .pointerInput(key.keysym, repeatable) {
                    awaitEachGesture {
                        val first = awaitFirstDown(requireUnconsumed = false)
                        first.consume()
                        down = true
                        onPress()
                        // Haptic on the press itself. `KEYBOARD_TAP` rather than a generic tick: it is
                        // the platform's own name for this gesture, so it honours the user's keyboard
                        // haptics setting instead of buzzing regardless.
                        view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                        val repeat = if (repeatable) {
                            scope.launch {
                                delay(REPEAT_DELAY_MS)
                                while (true) {
                                    onPress()
                                    delay(REPEAT_INTERVAL_MS)
                                }
                            }
                        } else {
                            null
                        }
                        // Covers a lift and a cancel alike. A cancelled gesture — a finger sliding off
                        // the key, or the window losing the pointer — must stop the repeat, or a key
                        // types for ever with nothing on screen held down.
                        waitForUpOrCancellation()
                        repeat?.cancel()
                        down = false
                    }
                },
            contentAlignment = Alignment.Center,
        ) {
            Text(
                key.label,
                // Monospace, because a keyboard's labels are glyphs on caps rather than prose, and a
                // proportional font makes a row of single letters look unevenly spaced even when the
                // caps are not.
                fontFamily = FontFamily.Monospace,
                fontSize = if (key.label.length > 2) 10.sp else 13.sp,
                fontWeight = FontWeight.Medium,
                color = if (lit) c.surface else if (key.quiet) c.dim else c.fg,
                textAlign = TextAlign.Center,
                maxLines = 1,
            )
        }
    }
}

/**
 * The Activity behind a Compose context.
 *
 * Walks the `ContextWrapper` chain rather than casting: `LocalContext.current` is often a wrapper, and a
 * direct cast to Activity works right up until something wraps the context and then fails with a
 * ClassCastException at the worst moment.
 */
private tailrec fun Context.findActivity(): Activity? = when (this) {
    is Activity -> this
    is ContextWrapper -> baseContext.findActivity()
    else -> null
}
