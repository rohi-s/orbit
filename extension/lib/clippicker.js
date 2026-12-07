/**
 * Super+V — the floating clipboard-history picker.
 *
 * A second *surface* onto `daemon/src/plugin/clipboard.rs`'s history, not a second copy
 * of it: the rows come from `ClipboardHistory()`, exactly like `clipboardmenu.js`. The
 * difference is where it appears (at the pointer, not in the panel menu) and that it is
 * driven by the keyboard.
 *
 * Three decisions in here are load-bearing and are the reason this file is short.
 *
 * **1. Writing the selection happens in-process, and nowhere else.** WORK_IN_PROGRESS's
 * clipboard-flicker section measured `wl-paste` at one GNOME focus transition per call and
 * `wl-copy` at two, and a focus transition repaints the focused window's chrome — that was
 * the user-visible flicker bug. It also measured that a *background* Wayland client cannot
 * own the selection at all: Mutter drops a `set_selection` whose serial is not newer than
 * the current owner's, so `set_content` returns true while the clipboard keeps the old
 * content. Inside gnome-shell neither problem exists, because the Shell *is* the
 * compositor. So the daemon is asked for the list and never asked to write — which is also
 * why this feature needed no new D-Bus method (see the header of `clipboardmenu.js` for the
 * same split stated from the other side).
 *
 * **2. It is a `PopupMenu`, not hand-rolled chrome.** A PopupMenu plus a PopupMenuManager
 * already gives, correctly and for free: a modal grab pushed on open and *popped on close*
 * (requirement: a popup that eats input after dismissal is worse than no popup), Escape to
 * dismiss, Up/Down through `global.focus_manager`, Enter to
 * activate, and `set_child_above_sibling` on open — which is the answer to blur-my-shell,
 * because our actor lands in `uiGroup` above the blur it inserts rather than beside it
 * (§5.4). Hand-rolling a modal would have re-implemented all of that and coexisted worse.
 *
 * Two corrections were needed here, and the second one invalidates the first's diagnosis —
 * worth keeping both, because the wrong one is an instructive mistake.
 *
 * **2026-08-23, click-outside.** The manager's owner is the 1x1 `reactive: false` anchor from
 * decision 3, and a non-reactive actor cannot receive button events, so the manager never saw
 * the dismissing click. `_onStageEvent` now watches `global.stage` for it. That reasoning is
 * sound and the handler is worth having.
 *
 * **2026-08-24, everything.** The user reported that Escape and picking a row did not dismiss it
 * either — so the story above could not have been the whole cause. It was not: `_onClosed` was
 * assigning `opacity = 255` and `set_scale(1, 1)`, and in Clutter, assigning a property that has
 * a live transition cancels it. `open-state-changed` fires at the *start* of the close, so that
 * assignment killed BoxPointer's fade-out before its `onComplete` could call `hide()`. Every
 * dismissal path worked correctly and then had the popup re-shown from underneath it.
 *
 * The give-away, and the reason to log side effects: the journal showed `set 8 chars, verified`
 * followed by `pasted with Ctrl+V into org.mozilla.firefox` on a pick the user believed had done
 * nothing — and the paste only runs *on close*. The close was never in doubt once that was read.
 *
 * **3. The pointer position is carried by a 1×1 invisible anchor actor.** BoxPointer does
 * the on-screen clamping for us — it looks up the monitor with
 * `LayoutManager.findIndexForActor(sourceActor)`, clamps horizontally to that monitor's
 * *work area*, and flips above the pointer when there is no room below. Anchoring to a real
 * actor is therefore how the dual-monitor requirement (eDP-1 + HDMI-1, and at home the lid
 * is shut so HDMI-1 is the one in use) is met without this file knowing anything about
 * monitors. Note what BoxPointer does *not* do: it does not shrink an over-tall box, so the
 * row count is capped against the work-area height here as well — see `_rowBudget`.
 */
import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Pango from 'gi://Pango';
import Shell from 'gi://Shell';
import St from 'gi://St';

import * as BoxPointer from 'resource:///org/gnome/shell/ui/boxpointer.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

import {DURATION, formatRelative, oneLine, scaleFactor, spring} from './components.js';

/** Longest text we hand to Pango for one row. Same reasoning as `oneLine()`'s comment. */
const ROW_CHARS = 64;

/** Thumbnail edge, in logical pixels. Large enough to recognise a screenshot,
 * small enough that the row height does not change. */
const THUMB_PX = 36;

/**
 * Gap between the popup closing and the injected paste.
 *
 * Covers two things that are not synchronous with the close: focus returning to the
 * application, and the clipboard write reaching the Wayland selection. Short enough not to
 * read as lag, long enough that neither race has been seen to bite.
 */
const PASTE_DELAY_MS = 90;

/**
 * Window classes that paste with Ctrl+Shift+V rather than Ctrl+V.
 *
 * Terminals, all of them, because Ctrl+V is a literal control character to a shell. Matched
 * as a substring of the lowercased `wm_class`, so `org.gnome.Console` matches `console`.
 * A terminal missing from this list pastes nothing rather than doing something wrong, and the
 * entry is still on the clipboard — so the cost of an omission is small and the fix is one
 * string.
 */
const TERMINALS = [
    'terminal', 'console', 'kgx', 'ptyxis', 'alacritty', 'kitty', 'foot', 'wezterm',
    'xterm', 'urxvt', 'rxvt', 'konsole', 'terminator', 'tilix', 'guake', 'blackbox',
];

/**
 * How many rows can be picked with a digit.
 *
 * Nine, because there are nine digit keys worth using — `0` is deliberately not a tenth
 * pick, since a row numbered 10 whose key is `0` reads as an off-by-one every time.
 */
const DIGIT_ROWS = 9;

/**
 * Conservative logical height of one row, and of the popup's other furniture.
 *
 * Used only to decide how many rows *fit* on the monitor under the pointer. Deliberately an
 * over-estimate: guessing high shows one row fewer than would fit, and guessing low pushes
 * the last row off the bottom of the screen, which BoxPointer will not fix — it clamps the
 * cross axis and flips sides, but never shrinks the box. Measured at 38-40 px for a
 * two-line row under Adwaita and WhiteSur-Dark; 46 leaves room for a taller user theme.
 */
const ROW_PX = 46;
const CHROME_PX = 96;

/**
 * GSettings schemas scanned for an existing owner of our accelerator.
 *
 * Every schema here is looked up through `SettingsSchemaSource` first, never constructed
 * directly: `new Gio.Settings({schema_id})` on a schema that is not installed does not
 * throw, it **aborts the process** — and aborting gnome-shell to find out whether
 * gnome-settings-daemon is installed would be a poor trade.
 *
 * This is a scan of GSettings-backed bindings, which is what stock GNOME and
 * gnome-settings-daemon use. It cannot see a binding another *extension* registered with a
 * literal accelerator, because nothing exposes those — so `bound` being true still is not a
 * promise that the key reaches us, only that nothing declared in GSettings claims it. The
 * honest failure mode for that residue is "the shortcut does nothing", so `status()`'s
 * sentence names the scan's limit rather than implying certainty.
 */
const CONFLICT_SCHEMAS = [
    'org.gnome.desktop.wm.keybindings',
    'org.gnome.shell.keybindings',
    'org.gnome.mutter.keybindings',
    'org.gnome.mutter.wayland.keybindings',
    'org.gnome.settings-daemon.plugins.media-keys',
];

const CUSTOM_KEYBINDING_SCHEMA =
    'org.gnome.settings-daemon.plugins.media-keys.custom-keybinding';

/**
 * Reduce an accelerator string to a comparable form.
 *
 * Hand-rolled because the real parser lives in GTK, and Gtk must not be imported into the
 * gnome-shell process. It maps the modifier synonyms that appear in real dconf databases
 * (`<Primary>` and `<Ctrl>` for Control, `<Mod4>` for Super) and lowercases the key.
 *
 * Lowercasing conflates `<Super>v` with `<Super>V`, which GTK would treat as different
 * keyvals. That is the safe direction to be wrong in: it can only ever report a conflict
 * that is not quite one, and the consequence of that is Orbit declining to grab a key —
 * never Orbit stealing one.
 */
function normaliseAccel(accel) {
    if (!accel)
        return '';
    const canon = {
        primary: 'control', ctrl: 'control', control: 'control',
        alt: 'alt', mod1: 'alt',
        super: 'super', mod4: 'super', meta: 'super',
        shift: 'shift', hyper: 'hyper',
    };
    const mods = [...accel.matchAll(/<([^>]+)>/g)]
        .map(m => canon[m[1].toLowerCase()] ?? m[1].toLowerCase());
    const key = accel.replace(/<[^>]+>/g, '').trim().toLowerCase();
    return `${[...new Set(mods)].sort().join('+')}|${key}`;
}

/** Pretty-print an accelerator for a sentence a user reads. */
function prettyAccel(accel) {
    return (accel ?? '')
        .replace(/<Primary>|<Ctrl>/gi, 'Ctrl+')
        .replace(/<Control>/gi, 'Ctrl+')
        .replace(/<Mod4>|<Super>|<Meta>/gi, 'Super+')
        .replace(/<Mod1>|<Alt>/gi, 'Alt+')
        .replace(/<Shift>/gi, 'Shift+')
        .replace(/<([^>]+)>/g, '$1+')
        // "Super+v" reads like a typo. A single-character key is shown upper case, which
        // is how every shortcut list on the machine renders it — and only for display: the
        // stored accelerator keeps its case, because GTK treats "v" and "V" as different
        // keyvals and rewriting it would change which key is bound.
        .replace(/([a-z])$/, (m) => m.toUpperCase());
}

/**
 * Did this pointer or touch event land inside `actor`? Key events have no coordinates and
 * never do, which is what keeps Enter and the digits picking rather than pinning.
 */
function hitsActor(event, actor) {
    const type = event.type?.();
    if (type !== Clutter.EventType.BUTTON_RELEASE && type !== Clutter.EventType.BUTTON_PRESS &&
        type !== Clutter.EventType.TOUCH_END && type !== Clutter.EventType.TOUCH_BEGIN)
        return false;
    const [x, y] = event.get_coords();
    const [ok, lx, ly] = actor.transform_stage_point(x, y);
    return ok && lx >= 0 && ly >= 0 && lx <= actor.width && ly <= actor.height;
}

export class ClipPicker {
    /**
     * @param {object} opts
     * @param {object} opts.daemon    the Daemon proxy wrapper
     * @param {Gio.Settings} opts.settings  our own schema, which also *holds the keybinding*
     * @param {Function} opts.setText  called with the full text of the chosen entry
     * @param {Function} opts.setImage called with (mime, GLib.Bytes) for an image entry
     */
    constructor({daemon, settings, setText, setImage}) {
        this._daemon = daemon;
        this._settings = settings;
        this._setText = setText;
        this._setImage = setImage;

        this._bound = false;
        this._reason = '';
        this._opening = false;
        this._rows = [];
        /** Stage-level captured-event id, live only while the popup is open. */
        this._stageEventId = 0;
        /** Set by a pick that wants a paste once the grab is gone. See [_paste]. */
        this._pasteInto = null;
        this._pasteTimer = 0;
        this._virtualKbd = null;

        /**
         * The pointer anchor. 1×1, fully transparent, never reactive — it exists only so
         * BoxPointer has a real actor to measure against, which is what buys us the
         * work-area clamping and the correct monitor. `opacity: 0` rather than
         * `visible: false`, because BoxPointer skips repositioning entirely for a source
         * actor that is not mapped and the popup would then open at (0, 0).
         */
        this._anchor = new St.Widget({
            width: 1,
            height: 1,
            opacity: 0,
            reactive: false,
            can_focus: false,
        });
        Main.uiGroup.add_child(this._anchor);

        // arrowSide TOP means "the box hangs below the anchor", and alignment 0 puts its
        // left edge at the pointer, so the list grows down-and-right out of the cursor —
        // the direction a menu opened by a pointer is expected to grow.
        this._menu = new PopupMenu.PopupMenu(this._anchor, 0.0, St.Side.TOP);
        this._menu.actor.add_style_class_name('orbit-clip-picker');
        Main.uiGroup.add_child(this._menu.actor);
        this._menu.actor.hide();

        // The manager is what pushes and pops the modal grab. Everything about input
        // capture and release is its job, deliberately: see decision 2 in the file header.
        this._manager = new PopupMenu.PopupMenuManager(this._anchor);
        this._manager.addMenu(this._menu);

        // Digit picks. `captured-event` rather than `key-press-event` so we see the key
        // before it reaches whichever row has focus; the manager's own captured handler is
        // connected first and lets anything but Escape and Down through, so this runs.
        this._menu.actor.connect('captured-event', (_a, event) => this._onCaptured(event));

        this._closedId = this._menu.connect('open-state-changed', (_m, open) => {
            if (!open)
                this._onClosed();
        });
    }

    // ── keybinding ──────────────────────────────────────────────────────────

    /**
     * Register the accelerator, unless somebody already owns it.
     *
     * `Main.wm.addKeybinding` is the required mechanism and the settings key has to live in
     * our own schema: a literal accelerator would be unrebindable, and Mutter only knows how
     * to watch a GSettings key.
     *
     * The failure mode this guards against is Mutter's, and it is silent. Mutter keeps one
     * binding per key combination; registering a second one logs
     * "Overwriting existing binding" to the journal and then one of the two never fires
     * again. Neither side is told. So the conflict is looked for *before* registering, and a
     * conflict means we do not register at all — a shortcut that quietly breaks the user's
     * existing one is worse than a shortcut that says why it is not there. The picker stays
     * reachable from the panel menu either way, which is what makes declining acceptable.
     */
    bind() {
        this.unbind();

        if (!this._settings.get_boolean('clip-picker')) {
            this._reason = 'switched off in Orbit preferences';
            return false;
        }

        const accel = this._settings.get_strv('clip-picker-hotkey')[0] ?? '';
        if (!accel) {
            this._reason = 'no shortcut set in Orbit preferences';
            log(`Orbit: clipboard picker not bound — ${this._reason}`);
            return false;
        }

        const clash = this._findConflict(accel);
        if (clash) {
            this._reason =
                `${prettyAccel(accel)} is already ${clash.what} (${clash.where}). ` +
                'Orbit will not take it — change either binding, then re-enable the ' +
                'shortcut in Orbit preferences.';
            // Both logged and shown: the journal is where this gets diagnosed, the
            // notification is what stops it being a feature that silently is not there.
            log(`Orbit: clipboard picker not bound — ${this._reason}`);
            Main.notify('Orbit could not take ' + prettyAccel(accel), this._reason);
            return false;
        }

        // IGNORE_AUTOREPEAT, and POPUP in the modes, both copied from the Shell's own
        // toggle-quick-settings binding: without autorepeat suppression a held key reopens
        // the popup on every repeat, and without POPUP the shortcut cannot close the popup
        // it opened, because our own modal grab has already changed the action mode.
        const action = Main.wm.addKeybinding(
            'clip-picker-hotkey',
            this._settings,
            Meta.KeyBindingFlags.IGNORE_AUTOREPEAT,
            Shell.ActionMode.NORMAL | Shell.ActionMode.OVERVIEW | Shell.ActionMode.POPUP,
            () => this.toggle());

        if (action === Meta.KeyBindingAction.NONE) {
            // Mutter refused. In practice this means the schema key is missing from the
            // *compiled* schema — i.e. gschemas.compiled was not rebuilt after the key was
            // added, which is trap 2 in tools/install-extension.sh.
            this._reason =
                `Mutter refused the ${prettyAccel(accel)} grab. The usual cause is a stale ` +
                'schemas/gschemas.compiled — run tools/install-extension.sh, then log out.';
            log(`Orbit: clipboard picker not bound — ${this._reason}`);
            Main.notify('Orbit could not take ' + prettyAccel(accel), this._reason);
            return false;
        }

        this._bound = true;
        this._reason = '';
        log(`Orbit: clipboard picker bound to ${prettyAccel(accel)}`);
        return true;
    }

    unbind() {
        if (this._bound) {
            Main.wm.removeKeybinding('clip-picker-hotkey');
            this._bound = false;
        }
    }

    /** What the panel menu should say about the shortcut. Never a blank (§3.2). */
    status() {
        const accel = prettyAccel(this._settings.get_strv('clip-picker-hotkey')[0] ?? '');
        if (this._bound)
            return {bound: true, text: `Clipboard picker · ${accel}`};
        return {
            bound: false,
            text: `Clipboard picker (no shortcut — ${this._reason || 'not registered'})`,
        };
    }

    /** Every GSettings-declared binding equal to `accel`, or null. */
    _findConflict(accel) {
        const want = normaliseAccel(accel);
        const source = Gio.SettingsSchemaSource.get_default();

        for (const id of CONFLICT_SCHEMAS) {
            const schema = source?.lookup(id, true);
            if (!schema)
                continue;   // not installed on this machine; not a conflict
            const settings = new Gio.Settings({settings_schema: schema});
            for (const key of schema.list_keys()) {
                const type = schema.get_key(key).get_value_type().dup_string();
                let values = [];
                if (type === 'as')
                    values = settings.get_strv(key);
                else if (type === 's')
                    values = [settings.get_string(key)];
                if (values.some(v => normaliseAccel(v) === want))
                    return {what: `bound to "${key}"`, where: id};
            }
        }

        // Custom shortcuts are a relocatable schema per shortcut, so they are not reachable
        // by listing keys — the paths have to be walked. This machine already has three of
        // them (ulauncher on Alt+Space among others), so this branch is not hypothetical.
        const mediaKeys = source?.lookup(CONFLICT_SCHEMAS[4], true);
        const customSchema = source?.lookup(CUSTOM_KEYBINDING_SCHEMA, true);
        if (mediaKeys && customSchema) {
            const settings = new Gio.Settings({settings_schema: mediaKeys});
            for (const path of settings.get_strv('custom-keybindings')) {
                const custom = new Gio.Settings({
                    settings_schema: customSchema,
                    path,
                });
                if (normaliseAccel(custom.get_string('binding')) === want) {
                    const name = custom.get_string('name') || path;
                    return {what: `your custom shortcut "${name}"`, where: 'media-keys'};
                }
            }
        }

        return null;
    }

    // ── opening ─────────────────────────────────────────────────────────────

    toggle() {
        if (this._menu.isOpen) {
            this._menu.close(BoxPointer.PopupAnimation.FULL);
            return;
        }
        this.open();
    }

    /**
     * Fetch, build, position, open — in that order, and never throwing.
     *
     * The pointer is sampled *first*, before the D-Bus round trip, so the popup lands where
     * the pointer was when the key was pressed rather than where it drifted to while the
     * daemon answered. That is the position the user aimed at.
     */
    async open() {
        if (this._opening || this._menu.isOpen)
            return;
        this._opening = true;
        try {
            const [px, py] = global.get_pointer();
            const entries = await this._fetch();
            if (!this._menu)
                return;   // disable() landed while the daemon was answering

            this._build(entries);
            this._anchor.set_position(px, py);
            // NONE, because the entrance is ours: see `_animateIn`. Closing keeps the
            // Shell's own FADE, which is already the right length for a dismissal.
            this._menu.open(BoxPointer.PopupAnimation.NONE);

            // Outside-click dismissal, watched at the stage.
            //
            // PopupMenuManager was expected to give this for free and does not, for a reason
            // specific to this popup: the manager's owner is `_anchor`, a 1x1
            // `reactive: false` widget. A non-reactive actor cannot receive button events, so
            // the manager never sees the click that should dismiss us and the popup sticks —
            // exactly what the user reported. Escape still worked, because key events reach
            // the focused row instead.
            //
            // Watching `global.stage` rather than trying to make the anchor reactive keeps
            // the anchor doing its one job (giving BoxPointer something to measure) and does
            // not depend on which actor the Shell happens to push the modal grab on.
            this._stageEventId = global.stage.connect('captured-event',
                (_s, event) => this._onStageEvent(event));
            this._animateIn();

            // Focus the first row rather than leaving focus on the menu itself. With focus
            // on the box, PopupMenuManager only handles Down — so Up would do nothing and
            // Enter would do nothing, and "Super+V, Enter" for the newest entry is the
            // whole point of a keyboard picker.
            this._rows[0]?.grab_key_focus();
        } catch (e) {
            logError(e, 'Orbit: clipboard picker failed to open');
        } finally {
            this._opening = false;
        }
    }

    async _fetch() {
        const list = await this._daemon?.callJson('ClipboardHistory');
        return Array.isArray(list) ? list : null;   // null = the daemon did not answer
    }

    /**
     * Grow out of the pointer.
     *
     * The island's visual language (`island.js`): spring easing, durations that are exact
     * 16 ms multiples so nothing ever asks for more than 60 fps, and a reduced-motion path
     * that lands on the same end state instantly rather than skipping it. `spring()` owns
     * all three, which is why the entrance is two calls to it instead of a hand-written
     * `ease`.
     *
     * Two calls and not one because opacity must not overshoot: EASE_OUT_BACK deliberately
     * goes past its target, and an opacity of 280 clamps to 255 — which turns the bounce
     * into a visible stall at full brightness. components.js says the same thing at length.
     */
    _animateIn() {
        const actor = this._menu.actor;
        // Clear anything still running from a previous close, so a fast Super+V after a dismissal
        // does not have two transitions fighting over the same properties.
        actor.remove_all_transitions();
        // Pivot at the top-left corner, which is where the pointer is, so the box scales
        // out of the cursor instead of out of its own middle.
        actor.set_pivot_point(0, 0);
        actor.set_scale(0.96, 0.96);
        actor.opacity = 0;
        spring(actor, {opacity: 255}, {duration: DURATION.TAP, overshoot: false});
        spring(actor, {scale_x: 1, scale_y: 1}, {duration: DURATION.MORPH});
    }

    _onClosed() {
        if (this._stageEventId) {
            global.stage.disconnect(this._stageEventId);
            this._stageEventId = 0;
        }
        // **Do not touch scale or opacity here.** This handler runs at the *start* of the
        // close, while BoxPointer's own fade-out transition is live — and in Clutter, assigning
        // a property that has a running transition cancels it. Resetting opacity to 255 here
        // therefore killed the fade before its `onComplete` could call `hide()`, leaving the
        // popup on screen at full opacity for ever.
        //
        // That one line was the whole of the "it never disappears" bug, and it made Escape,
        // click-outside and picking a row all look broken at once — every one of them closed the
        // menu correctly and then had it re-shown from here. The give-away in the log was that
        // picking a row still pasted, since the paste below only runs on close.
        //
        // Nothing needs resetting anyway: `_animateIn` sets both properties explicitly before it
        // animates, so a stale value cannot leak into the next open.
        this._rows = [];

        // The paste has to happen *here*, after the close, and not in `_pick`. While the
        // popup is up we hold a modal grab and the application has no key focus, so an
        // injected Ctrl+V would land on the grab and do nothing. Closing is what hands focus
        // back, and this handler runs on the close.
        if (this._pasteInto) {
            const target = this._pasteInto;
            this._pasteInto = null;
            // One short hop, for two separate reasons: focus restoration is not synchronous
            // with the close, and the clipboard write we just made has to reach the Wayland
            // selection before anything asks for it.
            this._pasteTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, PASTE_DELAY_MS, () => {
                this._pasteTimer = 0;
                this._paste(target);
                return GLib.SOURCE_REMOVE;
            });
        }
    }

    /**
     * Close when a click lands outside the popup.
     *
     * `EVENT_STOP` on that click is deliberate and is what every menu in the Shell does: the
     * click that dismisses a popup is consumed by the dismissal, rather than also arriving at
     * whatever was underneath. Anything inside the popup propagates untouched, so row clicks
     * still work.
     */
    _onStageEvent(event) {
        const type = event.type();
        if (type !== Clutter.EventType.BUTTON_PRESS &&
            type !== Clutter.EventType.TOUCH_BEGIN)
            return Clutter.EVENT_PROPAGATE;

        const target = event.get_source();
        if (target && this._menu.actor.contains(target))
            return Clutter.EVENT_PROPAGATE;

        this._menu.close(BoxPointer.PopupAnimation.FULL);
        return Clutter.EVENT_STOP;
    }

    /**
     * Inject the paste shortcut into whatever now has focus.
     *
     * A virtual keyboard device is the only way to do this, and it only exists inside the
     * Shell — which is the same privilege argument that put the clipboard *write* here rather
     * than in the daemon. The device is created once and kept, because creating one per paste
     * leaks a device per pick.
     *
     * **Ctrl+V is not universal, and this is the honest limit of the feature.** Terminals
     * bind Ctrl+Shift+V, because Ctrl+V is a control character to the shell. `target` is the
     * window that had focus when the entry was picked, so its class is what decides which of
     * the two to send. A terminal not in the list gets Ctrl+V and the paste silently does
     * nothing — the entry is still on the clipboard, so the fallback is the old behaviour
     * rather than a broken one.
     */
    _paste(target) {
        try {
            if (!this._virtualKbd) {
                const seat = Clutter.get_default_backend().get_default_seat();
                this._virtualKbd = seat.create_virtual_device(
                    Clutter.InputDeviceType.KEYBOARD_DEVICE);
            }
            const kbd = this._virtualKbd;
            const now = global.get_current_time() * 1000;
            const cls = (target?.get_wm_class() ?? '').toLowerCase();
            const shifted = TERMINALS.some(t => cls.includes(t));

            kbd.notify_keyval(now, Clutter.KEY_Control_L, Clutter.KeyState.PRESSED);
            if (shifted)
                kbd.notify_keyval(now, Clutter.KEY_Shift_L, Clutter.KeyState.PRESSED);
            kbd.notify_keyval(now, Clutter.KEY_v, Clutter.KeyState.PRESSED);
            kbd.notify_keyval(now, Clutter.KEY_v, Clutter.KeyState.RELEASED);
            if (shifted)
                kbd.notify_keyval(now, Clutter.KEY_Shift_L, Clutter.KeyState.RELEASED);
            kbd.notify_keyval(now, Clutter.KEY_Control_L, Clutter.KeyState.RELEASED);
            log(`Orbit: clipboard picker pasted with Ctrl+${shifted ? 'Shift+' : ''}V ` +
                `into ${cls || 'an unknown window'}`);
        } catch (e) {
            // Never let a failed paste swallow the pick — the text is already on the
            // clipboard, which is the part that must not fail.
            logError(e, 'Orbit: clipboard picker could not inject a paste');
        }
    }

    // ── the list ────────────────────────────────────────────────────────────

    /**
     * How many rows fit on the monitor under the pointer.
     *
     * `get_current_monitor()` is the monitor the *pointer* is on, which is the one the popup
     * will appear on — not the primary monitor, and this machine is routinely docked with
     * the lid shut, so the two are usually different.
     */
    _rowBudget() {
        const monitor = global.display.get_current_monitor();
        const workArea = Main.layoutManager.getWorkAreaForMonitor(monitor);
        const scale = scaleFactor();
        const rows = Math.floor((workArea.height - CHROME_PX * scale) / (ROW_PX * scale));
        return Math.max(1, rows);
    }

    _build(entries) {
        this._menu.removeAll();
        this._rows = [];

        if (entries === null) {
            // §3.2: never a blank popup. Name the call that failed — that sentence is what
            // tells you where to look.
            this._note('orbitd did not answer ClipboardHistory() — is the daemon running? ' +
                       'systemctl --user status orbit-daemon');
            return;
        }
        if (entries.length === 0) {
            this._note('Clipboard history is empty. It fills from either device; capturing ' +
                       'this laptop\'s own copies also needs "Forward clipboard to the ' +
                       'daemon" switched on in Orbit preferences.');
            return;
        }

        // Pinned first, then the daemon's own newest-first order, matching the panel
        // submenu so the same entry is not in two different places in the two lists.
        //
        // The daemon's own index travels with each entry, because that is what
        // `ClipboardSetPinned` takes — and after this partition a row's position in the popup is
        // not its position in the daemon's list.
        const indexed = entries.map((entry, index) => ({entry, index}));
        const ordered = [
            ...indexed.filter(x => x.entry.pinned),
            ...indexed.filter(x => !x.entry.pinned),
        ];
        const wanted = Math.max(1, this._settings.get_int('clipboard-history-items'));
        const budget = this._rowBudget();
        const limit = Math.min(wanted, budget);
        const shown = ordered.slice(0, limit);

        this._rowEntries = [];
        shown.forEach((x, i) => this._addRow(x.entry, i, x.index));

        if (ordered.length > shown.length) {
            const hidden = ordered.length - shown.length;
            // Two different reasons for the same missing rows, and they need different
            // fixes: a preference the user chose, or a screen that is simply not tall
            // enough. Saying "raise the limit" to somebody whose limit is already above
            // what fits would be advice that does nothing.
            this._note(budget < wanted
                ? `${hidden} more — this monitor has no room for them. The full list is in ` +
                  'the Orbit panel menu.'
                : `${hidden} more — raise "Entries to list" in Orbit preferences.`);
        }

        this._note('↑↓ or 1-9 to pick · Enter to copy · P or ★ to pin · Esc to dismiss', 'orbit-clip-hint');
    }

    _note(text, extraClass = null) {
        const note = new PopupMenu.PopupMenuItem(text, {reactive: false});
        note.label.clutter_text.line_wrap = true;
        note.label.add_style_class_name('orbit-menu-dim');
        if (extraClass)
            note.add_style_class_name(extraClass);
        this._menu.addMenuItem(note);
    }

    _addRow(entry, i, daemonIndex) {
        // A plain activatable item: PopupBaseMenuItem's own key handler turns Enter and
        // space into `activate`, and PopupMenuBase closes the menu on activate. So click,
        // Enter and space all end up in one handler with no extra wiring.
        const row = new PopupMenu.PopupBaseMenuItem({style_class: 'orbit-clip-pick-row'});
        row.connect('activate', () => this._pick(entry));
        this._rowEntries.push({entry, daemonIndex});

        // The digit badge is drawn for every row, blank past nine, so the text column
        // starts at the same x on every row. A ragged left edge on a list you scan with
        // your eyes is worse than a few empty badges.
        const badge = new St.Label({
            text: i < DIGIT_ROWS ? `${i + 1}` : '',
            style_class: 'orbit-clip-pick-index',
            y_align: Clutter.ActorAlign.CENTER,
        });
        row.add_child(badge);


        const column = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL,
            x_expand: true,
        });

        const isImage = !!entry.image;

        // A real thumbnail for an image entry, asked for on 2026-09-11.
        //
        // This used to be declined on the grounds that it would mean "decoding a multi-megabyte
        // screenshot on the Shell's main thread". That objection is real for a manual decode and
        // avoidable here: `St.Icon` with a `Gio.FileIcon` goes through `StTextureCache`, which loads
        // off-thread and caches by (file, size) — the same path the Shell uses for every file icon
        // it has ever drawn. The row appears immediately and the picture arrives when it arrives.
        //
        // Guarded on the file still existing: `ImageInfo` holds a path, not pixels, so an entry can
        // outlive its file. A missing file would otherwise draw a broken-image glyph, which looks
        // like a bug rather than like an old entry.
        if (isImage && entry.image.path) {
            try {
                const f = Gio.File.new_for_path(entry.image.path);
                if (f.query_exists(null)) {
                    row.add_child(new St.Icon({
                        gicon: new Gio.FileIcon({file: f}),
                        style_class: 'orbit-clip-pick-thumb',
                        icon_size: THUMB_PX,
                        y_align: Clutter.ActorAlign.CENTER,
                    }));
                }
            } catch (e) {
                // Never let a thumbnail take the row down with it — the entry is still pickable.
                log(`Orbit: clipboard thumbnail skipped — ${e}`);
            }
        }

        const text = new St.Label({
            // `entry.text` for an image is the daemon's own chip label — the
            // "[image 800x450 jpeg, 27 KB]" that clipboard.rs formats. Kept *alongside* the
            // thumbnail rather than replaced by it: the dimensions and size are the part you
            // cannot read off a 36-pixel picture.
            text: oneLine(entry.text, ROW_CHARS),
            style_class: isImage ? 'orbit-clip-pick-text orbit-clip-pick-chip'
                : 'orbit-clip-pick-text',
            x_align: Clutter.ActorAlign.START,
        });
        // Belt and braces, as in clipboardmenu.js: oneLine() has already cut the string,
        // and ellipsizing catches the wide-but-short entry that would stretch the popup.
        text.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        text.clutter_text.single_line_mode = true;
        column.add_child(text);

        const source = entry.source && entry.source !== 'local'
            ? entry.source
            : 'this laptop';
        const meta = new St.Label({
            text: `${source} · ${formatRelative(entry.at)}`,
            style_class: 'orbit-menu-dim',
            x_align: Clutter.ActorAlign.START,
        });
        meta.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        column.add_child(meta);

        row.add_child(column);

        // ── The pin, at the end of every row (asked for 2026-09-30) ─────────────────
        //
        // *"does my super key plus v pop up doesnt have a pin button?"* It did not: it showed a
        // star on pinned rows and offered no way to set one — pinning lived only in the panel
        // menu. Now every row ends in a star, filled when pinned and faint when not.
        //
        // A plain icon, deliberately **not** an St.Button. GNOME 50's menu rows activate
        // through a `Clutter.ClickGesture` on the whole row (read out of libshell-18.so), and a
        // reactive button inside it would be a second gesture competing for the same click —
        // whichever won, a pin could also pick the row and close the popup. Instead the row's
        // own `activate` asks whether the click landed on the star, and pins instead of picking
        // when it did. One gesture, one decision, and Enter/space/digits are unaffected because
        // a key event has no coordinates to land on anything.
        const star = new St.Icon({
            icon_name: entry.pinned ? 'starred-symbolic' : 'non-starred-symbolic',
            style_class: entry.pinned
                ? 'popup-menu-icon orbit-clip-pick-pin'
                : 'popup-menu-icon orbit-clip-pick-pin orbit-clip-pick-unpinned',
            y_align: Clutter.ActorAlign.CENTER,
        });
        const starBox = new St.Bin({
            style_class: 'orbit-clip-pick-star',
            child: star,
            y_align: Clutter.ActorAlign.CENTER,
        });
        row.add_child(starBox);

        const pick = row.activate.bind(row);
        row.activate = event => {
            if (event && hitsActor(event, starBox)) {
                this._togglePin(daemonIndex, !entry.pinned, entry.text);
                return;   // no `activate` emitted, so the menu does not close
            }
            pick(event);
        };

        this._menu.addMenuItem(row);
        this._rows.push(row);
    }

    /**
     * Pin or unpin, then redraw the list in place and keep the same entry focused.
     *
     * The popup stays open: pinning is housekeeping on the way to picking something, and a
     * picker that vanished on every pin would make you reopen it to use what you just pinned.
     */
    async _togglePin(daemonIndex, pinned, text) {
        const ok = await this._daemon?.call('ClipboardSetPinned', daemonIndex, pinned);
        if (ok === null || ok === undefined) {
            log('Orbit: clipboard picker — ClipboardSetPinned did not answer');
            return;
        }
        if (ok === false)
            log('Orbit: clipboard picker — orbitd refused the pin (entry evicted?)');
        const entries = await this._fetch();
        if (!this._menu || !this._menu.isOpen)
            return;   // closed or disabled while the daemon answered
        this._build(entries);
        const at = this._rowEntries.findIndex(x => x.entry.text === text);
        (this._rows[at] ?? this._rows[0])?.grab_key_focus();
        log(`Orbit: clipboard picker ${pinned ? 'pinned' : 'unpinned'} an entry`);
    }

    /** P on the focused row: the keyboard route to the same toggle. */
    _pinFocused() {
        const focus = global.stage.get_key_focus();
        const i = this._rows.findIndex(r => r === focus || r.contains(focus));
        const x = this._rowEntries?.[i];
        if (!x)
            return false;
        this._togglePin(x.daemonIndex, !x.entry.pinned, x.entry.text);
        return true;
    }

    // ── picking ─────────────────────────────────────────────────────────────

    _onCaptured(event) {
        if (event.type() !== Clutter.EventType.KEY_PRESS)
            return Clutter.EVENT_PROPAGATE;

        // A digit with a modifier held is not a pick — it is somebody's shortcut passing
        // through, and swallowing it here would be the "eats input" failure in miniature.
        let state = event.get_state();
        state &= ~Clutter.ModifierType.LOCK_MASK;
        state &= ~Clutter.ModifierType.MOD2_MASK;
        if (state & Clutter.ModifierType.MODIFIER_MASK)
            return Clutter.EVENT_PROPAGATE;

        const symbol = event.get_key_symbol();
        if (symbol === Clutter.KEY_p || symbol === Clutter.KEY_P)
            return this._pinFocused() ? Clutter.EVENT_STOP : Clutter.EVENT_PROPAGATE;
        // Both rows of digits: the number row and the numeric keypad.
        let n = -1;
        if (symbol >= Clutter.KEY_1 && symbol <= Clutter.KEY_9)
            n = symbol - Clutter.KEY_1;
        else if (symbol >= Clutter.KEY_KP_1 && symbol <= Clutter.KEY_KP_9)
            n = symbol - Clutter.KEY_KP_1;
        if (n < 0)
            return Clutter.EVENT_PROPAGATE;

        const row = this._rows[n];
        if (!row)
            return Clutter.EVENT_STOP;   // a digit past the end is a miss, not a fall-through
        row.activate(event);             // goes through the same path as a click
        return Clutter.EVENT_STOP;
    }

    /**
     * Put the chosen entry on the clipboard. The FULL entry — the truncation above is
     * display only.
     *
     * This *also* pastes, on the user's request — but the two are deliberately separate
     * steps and only the first one is allowed to fail loudly. Putting the entry on the
     * clipboard is the contract; the paste is a convenience layered on top in [_paste], and
     * if it misfires the entry is still sitting on the clipboard for a manual Ctrl+V. That
     * ordering is why the fragility of guessing a paste binding is acceptable here when it
     * was not before.
     */
    _pick(entry) {
        // Captured before the close, because that is while the application is still the
        // focus window; by the time `_onClosed` runs this is the only record of who asked.
        this._pasteInto = global.display.focus_window ?? null;
        if (entry.image)
            this._pickImage(entry);
        else
            this._pickText(entry);
    }

    _pickText(entry) {
        this._setText?.(entry.text);
        // Read it back rather than trusting the write. GOTCHAS: "a silent success is
        // indistinguishable from a failure", and the flicker investigation showed exactly
        // that for the clipboard — a `set_content` that returned true while the selection
        // still held the previous owner's text. In-process the write should always take, so
        // a mismatch here is a real finding and worth a loud one.
        St.Clipboard.get_default().get_text(St.ClipboardType.CLIPBOARD, (_cb, text) => {
            if (text === entry.text) {
                log(`Orbit: clipboard picker set ${entry.text.length} chars, verified`);
                return;
            }
            log('Orbit: clipboard picker wrote text but read back something else');
            Main.notifyError('Orbit could not set the clipboard',
                'The entry was written but reading it back returned different content. ' +
                'Another clipboard manager may own the selection — check whether ' +
                'Clipboard Indicator is enabled.');
        });
    }

    /**
     * An image entry: put the *bytes* on the clipboard, not the chip label.
     *
     * The daemon keeps clipboard images as files and only the path in history, because a
     * clipboard image is routinely a multi-megabyte screenshot (clipboard.rs, `ImageInfo`).
     * So this loads the file and offers it under its own MIME type — the same thing the
     * Shell's screenshot UI does with `set_content`. Copying the label "[image 800x450 …]"
     * as text would be a strictly wrong answer to the click.
     */
    _pickImage(entry) {
        const {path, mime} = entry.image;
        const file = Gio.File.new_for_path(path);
        file.load_bytes_async(null, (obj, res) => {
            let bytes = null;
            try {
                [bytes] = obj.load_bytes_finish(res);
            } catch (e) {
                // The cache file can be gone — the daemon's cache is not the history, and
                // it outlives neither a cleanup nor a reboot. Say so; do NOT fall back to
                // putting the label on the clipboard, which would look like success and
                // paste as gibberish.
                log(`Orbit: clipboard picker could not read ${path}: ${e.message}`);
                Main.notifyError('Orbit could not copy that image',
                    `${GLib.path_get_basename(path)} is no longer in the daemon's cache. ` +
                    'The history row remains, but the bytes are gone.');
                return;
            }
            this._setImage?.(mime, bytes);
            const types = St.Clipboard.get_default()
                .get_mimetypes(St.ClipboardType.CLIPBOARD);
            if (types.includes(mime))
                log(`Orbit: clipboard picker set ${bytes.get_size()} bytes of ${mime}`);
            else
                log(`Orbit: clipboard picker set ${mime} but it is not being offered`);
        });
    }

    // ── teardown ────────────────────────────────────────────────────────────

    /**
     * Undo everything. The Shell process keeps running after disable(), so a leaked grab is
     * a desktop that ignores the keyboard until logout — which is the one failure this
     * feature must never have.
     */
    destroy() {
        this.unbind();

        if (this._closedId) {
            this._menu?.disconnect(this._closedId);
            this._closedId = 0;
        }

        if (this._pasteTimer) {
            GLib.source_remove(this._pasteTimer);
            this._pasteTimer = 0;
        }
        this._pasteInto = null;
        // The virtual device outlives disable() otherwise — the Shell process keeps running,
        // so this is a real leak and a second enable() would create another.
        this._virtualKbd = null;
        if (this._stageEventId) {
            global.stage.disconnect(this._stageEventId);
            this._stageEventId = 0;
        }
        // Close *before* destroying: closing is what makes PopupMenuManager pop its modal.
        // Destroying an open menu also pops it (removeMenu does), but closing first keeps
        // the ordering explicit rather than relying on that.
        this._menu?.close(BoxPointer.PopupAnimation.NONE);
        this._manager?.removeMenu(this._menu);
        this._menu?.destroy();
        this._menu = null;
        this._manager = null;

        this._anchor?.destroy();
        this._anchor = null;

        this._rows = [];
        this._rowEntries = [];
        this._daemon = null;
        this._setText = null;
        this._setImage = null;
    }
}
