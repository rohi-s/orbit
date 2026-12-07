/**
 * Orbit — GNOME Shell extension.
 *
 * UI only (PROJECT_PLAN §1.1). Everything substantive lives in `orbitd` and is reached
 * over D-Bus at `dev.orbit.Daemon1`. The single exception is clipboard capture, which
 * must run inside gnome-shell because `Meta.Selection` exists nowhere else — see
 * `lib/clipboard.js`.
 *
 * Guiding constraint from §5.4: keep the Shell surface *small*. This machine runs
 * blur-my-shell, just-perfection and desktop-cube, all of which patch the same internals
 * a fat extension would need. A thin indicator plus a D-Bus proxy is the only shape that
 * coexists with them reliably. Concretely, that is why the Quick Settings grid lives in
 * our own popup rather than in GNOME's Quick Settings panel (see lib/quicksettings.js).
 *
 * File map:
 *   lib/daemon.js        D-Bus proxy. Every method we call must be in its XML.
 *   lib/components.js    reusable actors: BatteryArc, ProgressPill, IconStack, spring().
 *   lib/island.js        the Dynamic Island indicator and its T12 states.
 *   lib/clipboard.js     Meta.Selection capture — the one non-UI thing we own.
 *   lib/clipboardmenu.js clipboard history view (T4).
 *   lib/notesmenu.js     sticky notes: read, add, pin, delete (#31).
 *   lib/clippicker.js    the Super+V floating history picker, at the pointer.
 *   lib/notifications.js grouped notification list (T7/T8).
 *   lib/media.js         now-playing row (T6).
 *   lib/quicksettings.js the tile grid (T11).
 *
 * Teardown discipline: `disable()` must undo *everything*. The Shell process keeps
 * running, so a leaked timer or signal survives until logout, and the next enable() adds
 * a second one. `roomcontrol@rohit.local` is the local precedent for getting this right
 * (§1.9). Every `_something Id` field in this file is paired with a removal below.
 */
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import Clutter from 'gi://Clutter';
// Meta and Shell are needed by the Super+C keybinding: `addKeybinding` takes a
// Meta.KeyBindingFlags and a Shell.ActionMode mask, and returns Meta.KeyBindingAction.NONE
// when Mutter refuses the grab.
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import St from 'gi://St';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

import {Daemon} from './lib/daemon.js';
import {Island, State} from './lib/island.js';
import {ClipboardBridge} from './lib/clipboard.js';
import {ClipboardMenu} from './lib/clipboardmenu.js';
import {ClipPicker} from './lib/clippicker.js';
import {NotificationMenu} from './lib/notifications.js';
import {NotesMenu} from './lib/notesmenu.js';
import {MediaSection} from './lib/media.js';
import {Deck} from './lib/deck.js';

/**
 * What the hint row says when nothing is hovered.
 *
 * The row exists at all times — see where it is built — so it needs something to say at rest, and this
 * doubles as the discovery hint for a grid whose buttons are deliberately unlabelled beyond a word.
 */
const HINT_IDLE = 'Point at a control to see what it does.';

/**
 * Longest hint the row will show, in characters.
 *
 * Two lines at this popup's width is roughly 110. A third line would change the menu's height while the
 * pointer is resting on a button, which is the whole failure this row was rebuilt to avoid — so the cap
 * is a layout guarantee, not tidiness.
 */
const HINT_MAX = 110;
import {QuickGrid} from './lib/quicksettings.js';
import {giconFromBase64Png} from './lib/components.js';

/**
 * Bumped by hand whenever this file changes materially. Printed at enable() so a stale
 * module is visible in one grep instead of an afternoon of deploying code that never ran.
 */
const BUILD_STAMP = '2026-09-30T08:50-picker-pin';

export default class OrbitExtension extends Extension {
    enable() {
        this._settings = this.getSettings();
        this._daemon = new Daemon();
        this._island = new Island();
        this._clipboard = null;
        this._picker = null;
        this._pollId = 0;
        this._menuOpenId = 0;
        this._settingsIds = [];
        this._menuOpen = false;
        /**
         * Transfer ids whose completion animation has already played. Without this the
         * poll loop re-fires the finished-transfer morph every interval for as long as
         * the daemon keeps the record, which looks like the file arriving repeatedly.
         */
        this._completedShown = new Set();

        // Logged deliberately and permanently. This one line is how you tell whether the
        // Shell is running the code you just deployed: if it is absent after a reload, the
        // Shell is still running a previously imported copy and only a logout will replace
        // it. See tools/install-extension.sh.
        log(`Orbit: enable() — build ${BUILD_STAMP}`);
        this._buildMenu();

        // Right of the system status area, left of the aggregate menu. Placing it here
        // rather than centre-stage keeps just-perfection's panel edits from hiding it.
        Main.panel.addToStatusArea(this.uuid, this._island, 0, 'right');

        this._island.setEffects(this._settings.get_boolean('island-effects'));

        // Refresh the heavy surfaces only while the menu is open. roomcontrol does the
        // same thing for the same reason (§1.9): there is no point rebuilding a list
        // nobody is looking at, and a rebuild while the user is typing a reply would
        // throw the entry away.
        this._menuOpenId = this._island.menu.connect('open-state-changed', (_m, open) => {
            this._menuOpen = open;
            this._mediaSection?.setMenuOpen(open);
            this._deck?.setMenuOpen(open);
            if (open)
                this._refresh();
        });

        this._watchSettings();

        this._daemon.connect_(available => this._onAvailability(available));
        this._startPolling();
    }

    disable() {
        // Teardown must be complete and ordered: the Shell keeps running, so anything
        // left connected is a leak that survives until logout. roomcontrol@rohit.local
        // is the local precedent for getting this right (§1.9).
        this._stopPolling();

        for (const id of this._settingsIds ?? [])
            this._settings?.disconnect(id);
        this._settingsIds = [];

        if (this._menuOpenId) {
            this._island?.menu.disconnect(this._menuOpenId);
            this._menuOpenId = 0;
        }

        // Sub-objects before the actors they live in: each drops its own signals and
        // timers, and none of them own the menu items themselves.
        // The picker first: it owns a keybinding and, if it is open, a modal grab. A
        // leaked grab is a desktop that ignores the keyboard until logout, which is a much
        // worse outcome than a leaked timer.
        this._picker?.destroy();
        this._picker = null;

        this._clipboardMenu?.destroy();
        this._clipboardMenu = null;
        this._notifications?.destroy();
        this._notifications = null;
        this._mediaSection?.destroy();
        this._mediaSection = null;
        this._deck?.destroy();
        this._deck = null;
        this._notesMenu?.destroy();
        this._notesMenu = null;
        this._quick?.destroy();
        this._quick = null;

        this._clipboard?.disable();
        this._clipboard = null;

        this._daemon?.destroy();
        this._daemon = null;

        // Destroying the island destroys its menu and therefore every item added above,
        // including the ones the sub-objects were pointing at.
        this._island?.destroy();
        this._island = null;

        this._completedShown = null;
        this._settings = null;
    }

    // ── menu ────────────────────────────────────────────────────────────────
    _buildMenu() {
        const menu = this._island.menu;

        // ── One status line, not three ─────────────────────────────────────────
        //
        // This was three full-height menu rows: the daemon version, the peer, and the link. Three rows
        // of small dim text at the top of a popup is three rows nobody reads after the first day, and
        // it pushed the thing the menu is *for* below the fold. They are now one line, joined by
        // middle dots, kept dim, and never ellipsized — the whole point of them is the numbers.
        this._statusItem = new PopupMenu.PopupMenuItem('Checking daemon…', {
            reactive: false,
        });
        this._statusItem.label.clutter_text.ellipsize = 0;
        this._statusItem.label.add_style_class_name('orbit-menu-dim');
        this._statusItem.label.x_expand = true;

        // ── Three lights, on the right edge of the status line ──────────────────
        //
        // The phone has the animated rings; this is their still cousin, because a rotating arc in a
        // GNOME popup would be an animation running whenever the menu is open and a Clutter timeline
        // per light to tear down. Three dots say the same three things at a glance.
        //
        // Left to right: phone, strip, room — the user's own order. Colour is the whole message, so
        // each also carries an accessible name and a hover description: a colour-only indicator is
        // unreadable to anyone who cannot separate red from green.
        this._lights = new Map();
        const lightBox = new St.BoxLayout({
            style_class: 'orbit-lights',
            y_align: Clutter.ActorAlign.CENTER,
        });
        for (const [id, name, desc] of [
            ['phone', 'Phone', 'The phone\'s link to this laptop.'],
            ['strip', 'LED strip', 'The ESP32-C3 running the strip. Answers over Wi-Fi, independently of the phone.'],
            ['room', 'Room', 'The ESP8266 running the lights and fan. Independent of both other devices.'],
        ]) {
            const dot = new St.Widget({
                style_class: 'orbit-light orbit-light-unknown',
                y_align: Clutter.ActorAlign.CENTER,
                reactive: true,
                track_hover: true,
            });
            dot.accessible_name = `${name}: unknown`;
            dot.connect('notify::hover', () => this._setHint(dot.hover ? `${name} — ${desc}` : null));
            lightBox.add_child(dot);
            this._lights.set(id, {dot, name});
        }
        this._statusItem.add_child(lightBox);
        menu.addMenuItem(this._statusItem);

        // ── The hover hint, in a permanently reserved area ──────────────────────
        //
        // The first version hid this row when nothing was hovered, and that was a **layout feedback
        // loop**: showing the row grew the menu, which pushed every control down, which slid the
        // hovered button out from under the pointer, which hid the row, which pulled the button back
        // under the pointer — flickering for as long as the cursor sat still. Reported as *"makign
        // infinite glitch"*, and the user's own suggestion is what is implemented here: keep the area,
        // change the text.
        //
        // So the row is always present and always the same height. That means the height cannot depend
        // on the text, which is why `_setHint` truncates: two lines of this width is about 110
        // characters, and a third line would move the buttons again and bring the whole loop back.
        this._hintItem = new PopupMenu.PopupMenuItem(HINT_IDLE, {reactive: false});
        this._hintItem.label.add_style_class_name('orbit-hint');
        this._hintItem.label.clutter_text.line_wrap = true;
        // Wrap at the width the stylesheet pins, and ellipsize rather than overflow if three lines
        // somehow are not enough. Both are needed: `line_wrap` alone still reports a natural width as
        // wide as the longest word-run, which is what widened the popup and restarted the flicker loop.
        this._hintItem.label.clutter_text.line_wrap_mode = Pango.WrapMode.WORD_CHAR;
        this._hintItem.label.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        menu.addMenuItem(this._hintItem);
        // Kept as fields because `_refresh` writes to them from three different places; they simply no
        // longer have rows of their own. Composed into `_statusItem` by `_paintStatus`.
        this._peerText = '';
        this._linkText = '';

        // Now playing. A section rather than a submenu: when the phone is playing
        // something, that is the thing you opened the menu for.
        this._mediaSection = new MediaSection({daemon: this._daemon});
        menu.addMenuItem(this._mediaSection.section);

        menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());

        // Media, then volume, then lights, then the phone — the order they are reached for, which is
        // the order the user asked for. Everything in here is a button row rather than a row per
        // control; see lib/deck.js for why that is a rewrite and not a restyle.
        this._deck = new Deck({
            daemon: this._daemon,
            onNote: text => this._quick?.note(text),
            onHint: text => this._setHint(text),
        });
        menu.addMenuItem(this._deck.section);

        menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());

        this._clipboardMenu = new ClipboardMenu({
            daemon: this._daemon,
            setClipboard: text => this._setClipboardText(text),
            getLimit: () => this._settings.get_int('clipboard-history-items'),
        });
        menu.addMenuItem(this._clipboardMenu.item);

        // The Super+V picker. It is not a menu surface — it opens at the pointer — but it
        // gets a row here for two reasons: it is the only place the *shortcut* is
        // discoverable, and it is the fallback when the grab was declined because somebody
        // else owns the key. §3.2: a feature that cannot work says why, where the user is
        // already looking.
        this._picker = new ClipPicker({
            daemon: this._daemon,
            settings: this._settings,
            setText: text => this._setClipboardText(text),
            setImage: (mime, bytes) => this._setClipboardImage(mime, bytes),
        });
        this._picker.bind();

        this._pickerItem = new PopupMenu.PopupMenuItem('');
        this._pickerItem.label.clutter_text.line_wrap = true;
        this._pickerItem.connect('activate', () => {
            // Activating a menu item closes the island menu, which is what pops *its*
            // modal grab. Opening the picker in the same turn would push a second grab
            // underneath that pop and leave the stack in the wrong order, so it waits one
            // idle tick — by which time the island menu is closed and the pointer is
            // wherever the user clicked, which is where the picker should appear.
            GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
                this._picker?.open();
                return GLib.SOURCE_REMOVE;
            });
        });
        menu.addMenuItem(this._pickerItem);
        this._syncPickerItem();

        // Notes go next to the clipboard rather than next to the notifications, and the grouping is
        // the point: both are content the two devices share, and both are things you came here to
        // fetch. Notifications below are things that arrived at you.
        //
        // No visibility switch of its own, unlike the three surfaces above it. That is deliberate and
        // not an omission: a new gschema key needs a recompile and a recopy of the schema or enable()
        // throws on the first get_boolean (GOTCHAS), and one collapsed row that carries its own count
        // is not worth that. Add the key when there is a reason to hide it.
        this._notesMenu = new NotesMenu({
            daemon: this._daemon,
            setClipboard: text => this._setClipboardText(text),
            onHint: text => this._setHint(text),
        });
        menu.addMenuItem(this._notesMenu.item);

        this._notifications = new NotificationMenu({
            daemon: this._daemon,
            onCall: (active, who) => this._island?.setCall(active, who),
            onArrival: () => this._island?.pulse(),
        });
        menu.addMenuItem(this._notifications.item);

        menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());

        // ── Everything that is settings rather than control ────────────────────
        //
        // *"if you fin dnaythign else, you can move them yo barycentre, if soemthing that wont be
        // touched daily."* Barycentre does not exist yet, so these go behind one collapsed row instead
        // of being deleted — announce, refresh, the display toggles, the tray and lock-on-leave
        // switches, remote control. Each is real and each is touched about once a month, and together
        // they were half the popup's height.
        //
        // Limitations moves in here too. §3.2 says a feature that cannot work must say why where the
        // user is already looking, and that still holds — but the count is on this row, so a
        // limitation announces itself without spending a row on the days there are none.
        this._moreExpander = new PopupMenu.PopupSubMenuMenuItem('Settings');
        menu.addMenuItem(this._moreExpander);

        // The grid keeps its long-press detail text, which is the right place for a sentence: it is
        // opened deliberately, so it can afford words the tiles themselves cannot.
        this._quick = new QuickGrid({
            daemon: this._daemon,
            settings: this._settings,
            onRefresh: () => this._refresh(),
        });
        this._moreExpander.menu.addMenuItem(this._quick.section);

        this._limitsExpander = new PopupMenu.PopupSubMenuMenuItem('Limitations');
        this._moreExpander.menu.addMenuItem(this._limitsExpander);

        // The TLS fingerprint: 64 hex characters, wrapped over three lines, at the bottom of the
        // popup. It is there so a pairing can be verified by eye and that is worth keeping — but it is
        // read once, ever, so it goes in with the settings rather than costing three rows every day.
        this._fingerprintItem = new PopupMenu.PopupMenuItem('', {reactive: false});
        this._fingerprintItem.label.add_style_class_name('orbit-menu-mono');
        this._fingerprintItem.label.clutter_text.line_wrap = true;
        this._moreExpander.menu.addMenuItem(this._fingerprintItem);

        this._applyVisibility();
    }

    /**
     * Section visibility from GSettings.
     *
     * Note what this does *not* do: nothing here can hide an individual notification,
     * clipboard entry or media session. It only decides whether a whole surface is drawn,
     * which is a different thing from the demote-only rule in §6/T8.
     */
    /**
     * The one status line, composed from the three facts that used to have a row each.
     *
     * Joined with middle dots and only for the parts that have something to say, so a machine with no
     * peer shows "orbitd 0.1.0" rather than "orbitd 0.1.0 · · ". Called from every writer rather than
     * on a timer: there are three of them and they land at different points in one refresh.
     */
    _paintStatus() {
        if (!this._statusItem)
            return;
        const parts = [this._daemonText, this._peerText, this._linkText].filter(t => t);
        this._statusItem.label.text = parts.join('  ·  ') || 'Checking daemon…';
    }

    /**
     * Show a hover description, or fall back to the idle line.
     *
     * Never hides the row and never lets the text exceed two lines — both would change the menu's
     * height under the pointer, which is the loop described where this row is built.
     */
    _setHint(text) {
        if (!this._hintItem)
            return;
        const t = text ? String(text) : HINT_IDLE;
        this._hintItem.label.text = t.length > HINT_MAX
            ? `${t.slice(0, HINT_MAX - 1).trimEnd()}…`
            : t;
    }

    /**
     * Paint the three status lights.
     *
     * `state` is `true`, `false` or `null` — and the third is not a shade of the second. `null` means
     * nothing asked or nothing answered on a network where an answer was not expected; `false` means
     * asked, on a network where it should have answered, and silence. The phone's rings draw the same
     * three states for the same reason, and collapsing unknown into fault is how an indicator starts
     * lying the moment you leave the house.
     */
    _setLight(id, state) {
        const entry = this._lights?.get(id);
        if (!entry)
            return;
        const {dot, name} = entry;
        for (const cls of ['orbit-light-ok', 'orbit-light-bad', 'orbit-light-unknown'])
            dot.remove_style_class_name(cls);
        if (state === true) {
            dot.add_style_class_name('orbit-light-ok');
            dot.accessible_name = `${name}: reachable`;
        } else if (state === false) {
            dot.add_style_class_name('orbit-light-bad');
            dot.accessible_name = `${name}: not answering`;
        } else {
            dot.add_style_class_name('orbit-light-unknown');
            dot.accessible_name = `${name}: unknown`;
        }
    }

    _applyVisibility() {
        if (!this._settings)
            return;
        this._clipboardMenu.item.visible =
            this._settings.get_boolean('show-clipboard-history');
        this._notifications.item.visible =
            this._settings.get_boolean('show-notifications');
        this._moreExpander.visible =
            this._settings.get_boolean('show-quick-settings');
        // The media row hides itself when there is no session; this only gates it further.
        this._mediaSection.section.actor.visible =
            this._settings.get_boolean('show-media');
    }

    _watchSettings() {
        const on = (key, fn) =>
            this._settingsIds.push(this._settings.connect(`changed::${key}`, fn));

        // Capture consent and daemon registration are two separate facts, and the daemon
        // reports a different degraded reason for each — so flipping this key has to tell
        // the daemon, not just start or stop the bridge locally.
        on('clipboard-sync', () => {
            const enabled = this._settings.get_boolean('clipboard-sync');
            if (enabled)
                this._maybeEnableClipboard();
            else
                this._teardownClipboard();
            this._daemon?.call('RegisterShellBridge', enabled);
            this._quick?.sync();
        });

        // Rebinding has to be a full unbind/bind: Mutter caches the accelerator when the
        // binding is registered, so changing the key without re-registering leaves the old
        // combination live and the new one dead.
        for (const key of ['clip-picker', 'clip-picker-hotkey']) {
            on(key, () => {
                this._picker?.bind();
                this._syncPickerItem();
            });
        }

        on('poll-seconds', () => this._startPolling());
        on('island-effects', () =>
            this._island?.setEffects(this._settings.get_boolean('island-effects')));

        for (const key of ['show-battery', 'show-clipboard-history', 'show-notifications',
            'show-media', 'show-quick-settings']) {
            on(key, () => {
                this._applyVisibility();
                this._quick?.sync();
                this._refresh();
            });
        }
    }

    // ── daemon availability ─────────────────────────────────────────────────
    _onAvailability(available) {
        log(`Orbit: daemon ${available ? 'appeared' : 'vanished'}`);
        if (!available) {
            this._island.setState(State.NO_DAEMON);
            this._island.setBattery(null);
            this._island.setCall(false);
            this._island.setTransfer(null);
            this._daemonText =
                'orbitd is not running — systemctl --user start orbit-daemon';
            this._peerText = '';
            this._linkText = '';
            this._paintStatus();
            // Unknown, not broken. With no daemon we have not asked, and the devices may be perfectly
            // fine — three red dots would be a claim we cannot support.
            for (const id of ['phone', 'strip', 'room'])
                this._setLight(id, null);
            this._fingerprintItem.label.text = '';
            this._teardownClipboard();
            return;
        }
        this._daemonText = `orbitd ${this._daemon.version}`;
        this._paintStatus();
        // Register whether or not capture is enabled: presence and consent are separate
        // facts, and the daemon reports different reasons for each.
        this._daemon.call('RegisterShellBridge',
            this._settings.get_boolean('clipboard-sync'))
            .then(r => log(`Orbit: RegisterShellBridge -> ${r}`));
        this._maybeEnableClipboard();
        this._refresh();
    }

    _maybeEnableClipboard() {
        // Opt-in only. clipboard-indicator@tudmotu.com is installed and two clipboard
        // owners feed each other in a loop (§8.3), so this stays off until the user
        // disables that extension and turns this on deliberately.
        if (!this._settings.get_boolean('clipboard-sync') || this._clipboard)
            return;
        this._clipboard = new ClipboardBridge(text => {
            // Hand straight to the daemon. Filtering, history and forwarding to the
            // phone all live there — this side only captures (§1.1).
            this._daemon.call('ClipboardPush', text);
        }, (bytes, mime) => {
            this._pushClipboardImage(bytes, mime);
        });
        this._clipboard.enable();
        this._bindPrivateCopy();
    }


    /**
     * Write a copied image to a file and tell the daemon where it is.
     *
     * A file rather than the bytes over D-Bus: a screenshot is megabytes and D-Bus is the wrong pipe
     * for that. The daemon already stores images by path (`ImageInfo` holds a path, not pixels), so
     * this costs one write and no copy.
     *
     * The file goes in the daemon's own state directory rather than /tmp, because the history now
     * survives reboots — and an entry pointing into a tmpfs that the next boot empties would be a row
     * that looks fine and does nothing. (The daemon drops such entries on load, so the failure is
     * tidy rather than confusing, but not creating it is better.)
     */
    _pushClipboardImage(bytes, mime) {
        try {
            const ext = mime === 'image/png' ? 'png'
                : mime === 'image/jpeg' ? 'jpg'
                : mime === 'image/webp' ? 'webp' : 'gif';
            const dir = GLib.build_filenamev(
                [GLib.get_user_state_dir(), 'orbit', 'clipboard-images']);
            GLib.mkdir_with_parents(dir, 0o700);
            const path = GLib.build_filenamev(
                [dir, `clip-${GLib.DateTime.new_now_local().format('%Y%m%d-%H%M%S')}.${ext}`]);
            const ok = GLib.file_set_contents(path, bytes.get_data());
            if (!ok) {
                log('Orbit: could not write the copied image');
                return;
            }
            this._daemon.call('ClipboardIngestImage', path, mime);
        } catch (e) {
            log(`Orbit: clipboard image capture failed — ${e}`);
        }
    }


    /**
     * Super+C — copy, but keep it out of the history.
     *
     * Two steps, and the order matters: arm the bridge to drop the *next* clipboard change, then
     * synthesise the focused app's copy shortcut. Arming first means that even if the app is
     * unusually fast there is no window in which the copy could be recorded.
     *
     * **The terminal exception is not a nicety.** In a terminal, copy is Ctrl+Shift+C — Ctrl+C is
     * SIGINT and would kill whatever is running instead of copying. Sending the wrong one there
     * would be actively destructive, so terminals are detected by WM class and get the shifted form.
     * That list is a guess about which apps are terminals and will be incomplete; being wrong in the
     * other direction (sending Ctrl+Shift+C to a non-terminal) does nothing at all, which is why the
     * check is written to err that way.
     */
    _privateCopy() {
        // A longer arm than the default: the synthesis below waits for the user to let go of Super,
        // so the clipboard change can be most of a second away.
        this._clipboard?.armPrivate(3000);
        log('Orbit: private copy armed; waiting for modifiers to clear');
        this._whenModifiersClear(() => this._synthesiseCopy());
    }

    /**
     * Call `fn` once no modifier keys are held, or after a short grace period regardless.
     *
     * **This is the bug that made Super+C copy nothing.** The binding fires while Super is still
     * physically down, so a synthesised Ctrl+C arrives at the application as *Super+Ctrl+C* — which
     * is not the copy accelerator in anything, so nothing was copied and nothing could be pasted.
     * Reported 2026-09-11 as "win plus c doesnt copy anythuing that can be pasted".
     *
     * Waiting is the whole fix. 600 ms is far longer than a key release takes and still short enough
     * that a user who holds Super deliberately is not left wondering; after that it fires anyway,
     * because a copy that might fail beats one that certainly never happens.
     */
    _whenModifiersClear(fn, waitedMs = 0) {
        const HELD = Clutter.ModifierType.MOD4_MASK | Clutter.ModifierType.CONTROL_MASK |
                     Clutter.ModifierType.SHIFT_MASK | Clutter.ModifierType.MOD1_MASK;
        const [, , mods] = global.get_pointer();
        if (!(mods & HELD) || waitedMs >= 600) {
            fn();
            return;
        }
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 20, () => {
            this._whenModifiersClear(fn, waitedMs + 20);
            return GLib.SOURCE_REMOVE;
        });
    }

    /**
     * Send the focused application its own copy accelerator.
     *
     * **The terminal exception is not a nicety.** In a terminal, copy is Ctrl+Shift+C — Ctrl+C there
     * is SIGINT and would kill whatever is running instead of copying. Terminals are matched by WM
     * class, a list that will be incomplete; the check errs toward the shifted form because sending
     * Ctrl+Shift+C to a non-terminal does nothing at all, while the reverse is destructive.
     *
     * The virtual device is created once and kept. A fresh one per keystroke is both wasteful and a
     * lifetime hazard — a local that GJS may collect while its events are still queued.
     */
    _synthesiseCopy() {
        const cls = (global.display.focus_window?.get_wm_class() ?? '').toLowerCase();
        const TERMINALS = [
            'gnome-terminal', 'org.gnome.terminal', 'org.gnome.console', 'kgx', 'konsole',
            'xterm', 'urxvt', 'alacritty', 'kitty', 'foot', 'wezterm', 'tilix', 'terminator',
            'org.wezfurlong.wezterm', 'contour', 'ptyxis', 'org.gnome.ptyxis',
        ];
        const shifted = TERMINALS.some(t => cls.includes(t));

        try {
            if (!this._virtualKbd) {
                const seat = Clutter.get_default_backend().get_default_seat();
                this._virtualKbd = seat.create_virtual_device(
                    Clutter.InputDeviceType.KEYBOARD_DEVICE);
            }
            const kbd = this._virtualKbd;
            const t = () => GLib.get_monotonic_time();

            kbd.notify_keyval(t(), Clutter.KEY_Control_L, Clutter.KeyState.PRESSED);
            if (shifted)
                kbd.notify_keyval(t(), Clutter.KEY_Shift_L, Clutter.KeyState.PRESSED);
            kbd.notify_keyval(t(), Clutter.KEY_c, Clutter.KeyState.PRESSED);
            kbd.notify_keyval(t(), Clutter.KEY_c, Clutter.KeyState.RELEASED);
            if (shifted)
                kbd.notify_keyval(t(), Clutter.KEY_Shift_L, Clutter.KeyState.RELEASED);
            kbd.notify_keyval(t(), Clutter.KEY_Control_L, Clutter.KeyState.RELEASED);
            log(`Orbit: private copy sent ${shifted ? 'Ctrl+Shift+C' : 'Ctrl+C'} to "${cls}"`);
        } catch (e) {
            // The arm is left standing; it expires on its own. Dropping one ordinary copy from the
            // history is a far smaller harm than recording one the user asked to keep out.
            log(`Orbit: private copy could not synthesise a keystroke — ${e}`);
        }
    }

    _bindPrivateCopy() {
        const action = Main.wm.addKeybinding(
            'private-copy-hotkey',
            this._settings,
            Meta.KeyBindingFlags.IGNORE_AUTOREPEAT,
            Shell.ActionMode.NORMAL | Shell.ActionMode.OVERVIEW,
            () => this._privateCopy());
        if (action === Meta.KeyBindingAction.NONE) {
            // Say *why*, not just that it failed. The first time this fired the message named the
            // usual cause and left no way to tell whether that was actually it — so the next hour
            // went on checking for an accelerator conflict that did not exist.
            //
            // A settings object whose schema predates the key is the real suspect, and it is
            // directly observable: `list_keys()` on the live object shows what this process actually
            // has, as opposed to what is compiled on disk.
            const keys = this._settings.list_keys();
            const known = keys.includes('private-copy-hotkey');
            log(`Orbit: Super+C not bound. private-copy-hotkey in this process's schema: ${known}. ` +
                (known
                    ? 'The key is present, so this is a genuine grab refusal — something else holds ' +
                      'the combination.'
                    : 'The key is MISSING from the running schema, so gnome-shell is using a ' +
                      'gschemas.compiled from before it existed. A logout fixes it; nothing else will.'));
            return;
        }
        log('Orbit: private copy bound to Super+C');
        this._privateCopyBound = true;
    }

    _unbindPrivateCopy() {
        this._virtualKbd = null;
        if (this._privateCopyBound) {
            Main.wm.removeKeybinding('private-copy-hotkey');
            this._privateCopyBound = false;
        }
    }

    _teardownClipboard() {
        this._unbindPrivateCopy();
        this._clipboard?.disable();
        this._clipboard = null;
    }

    /**
     * Put text on the local selection.
     *
     * Routed through the bridge when it is live, so our own write is not re-captured and
     * pushed back to the daemon as a brand-new entry — that loop is exactly what makes two
     * clipboard managers fight (§8.3). Shared by the panel submenu and the Super+V picker
     * so there is one write path and one suppression rule, not two.
     */
    _setClipboardText(text) {
        if (this._clipboard)
            this._clipboard.setText(text);
        else
            St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, text);
    }

    /**
     * Put image bytes on the local selection, under their own MIME type.
     *
     * No echo suppression, and none needed: the bridge only ever reads *text*, and
     * `St.Clipboard.get_text` on an image selection yields nothing, so an image write
     * cannot come back round as a history entry.
     */
    _setClipboardImage(mime, bytes) {
        St.Clipboard.get_default().set_content(St.ClipboardType.CLIPBOARD, mime, bytes);
    }

    /** Keep the picker's menu row saying what is actually true of the shortcut. */
    _syncPickerItem() {
        if (!this._pickerItem || !this._picker)
            return;
        const {bound, text} = this._picker.status();
        this._pickerItem.label.text = text;
        // Dim when there is no shortcut, but stay activatable: the row is the only way in
        // when the grab was declined, so greying it out would remove the fallback at
        // exactly the moment it is needed.
        if (bound)
            this._pickerItem.label.remove_style_class_name('orbit-menu-dim');
        else
            this._pickerItem.label.add_style_class_name('orbit-menu-dim');
    }

    // ── refresh ─────────────────────────────────────────────────────────────
    _startPolling() {
        this._stopPolling();
        const secs = this._settings.get_int('poll-seconds');
        this._pollId = GLib.timeout_add_seconds(GLib.PRIORITY_LOW, secs, () => {
            this._refresh();
            return GLib.SOURCE_CONTINUE;
        });
    }

    _stopPolling() {
        if (this._pollId) {
            GLib.Source.remove(this._pollId);
            this._pollId = 0;
        }
    }

    async _refresh() {
        if (!this._daemon?.available)
            return;

        // `Sessions`, not `Peers`. This distinction is the whole bug: `Peers` is every device
        // *seen since the daemon started* and nothing ever removes an entry from it — not a closed
        // session, not a timeout — so a phone that announced itself once left the green light on for
        // the rest of the daemon's life. Reported from the office with the phone on a different
        // network entirely and the indicator still showing it connected.
        //
        // `Sessions` is the map the daemon maintains for live links, with removal on close and a
        // per-session `silent_for()`. orbitctl already drew the line correctly in its own help:
        // "a phone can be known and paired but not reachable".
        const sessions = await this._daemon.call('Sessions');
        // Guard every step after an await: disable() can land mid-refresh, and touching a
        // destroyed actor from a resolved promise is the classic way an extension throws
        // into the Shell's main loop long after it stopped existing.
        if (!this._island)
            return;
        const connected = Array.isArray(sessions) && sessions.length > 0;

        this._setLight('phone', connected);
        if (connected) {
            const [, name] = sessions[0];
            this._island.setState(State.CONNECTED, name);
            this._peerText = sessions.map(([, n]) => n).join(', ');
        } else {
            this._island.setState(State.DISCONNECTED);
            // Distinguished, because "nothing has ever paired" and "the paired phone is not here
            // right now" need different actions from the user and used to read identically.
            const peers = await this._daemon.call('Peers');
            if (!this._island)
                return;
            const known = Array.isArray(peers) && peers.length > 0;
            this._peerText = known
                ? `${peers.map(([, n]) => n).join(', ')} — not reachable`
                : 'no devices paired yet';
        }

        // Link summary: show the *best* path and its numbers, since §2.3 makes the
        // choice automatically and the useful question is "what am I on right now".
        const linksJson = await this._daemon.callJson('ProbeLinks');
        if (!this._island)
            return;
        if (Array.isArray(linksJson) && linksJson.length) {
            const usable = linksJson.filter(l => l.loss_pct < 100);
            const best = usable.sort((a, b) =>
                (a.rtt_ms ?? Infinity) - (b.rtt_ms ?? Infinity))[0];
            if (best) {
                const rtt = best.rtt_ms === null || best.rtt_ms === undefined
                    ? '—' : `${best.rtt_ms.toFixed(2)} ms`;
                this._linkText =
                    `${best.kind} · ${rtt} · ${best.loss_pct.toFixed(1)}% loss`;
            }
        } else {
            this._linkText = 'no link measured';
        }

        const snap = await this._daemon.callJson('PluginSnapshot');
        if (!this._island)
            return;

        // Phone battery, once a battery plugin reports it. Null until then — the
        // performance-matrix rule applies to the UI too: show nothing rather than a guess.
        if (this._settings.get_boolean('show-battery')) {
            const bat = snap?.['battery-phone'];
            // `charging` is passed through as null when absent rather than coerced to
            // false, because the island uses a false→true edge to fire the charger
            // animation and a fabricated `false` would make it fire spuriously.
            this._island.setBattery(bat?.capacity_pct ?? null, bat?.charging ?? null);
        } else {
            this._island.setBattery(null);
        }

        this._island.setTransfer(this._pickTransfer(snap));

        // Always polled, menu open or not: the incoming-call ring has to fire whether or
        // not anyone has the popup open. NotificationMenu itself decides whether to
        // rebuild actors, and skips it when nothing changed.
        if (this._settings.get_boolean('show-notifications'))
            await this._notifications?.refresh();

        // Polled whether or not the popup is open, because the panel capsule says what is playing and
        // the capsule is visible all the time. `refresh()` only touches actors while the menu is open —
        // see its note — so the closed case is one D-Bus call and no drawing.
        if (this._settings.get_boolean('show-media')) {
            await this._mediaSection?.refresh();
            if (!this._island)
                return;
            this._island.setNowPlaying(this._mediaSection?.capsuleLine ?? null);
        } else {
            // The setting is off, so the capsule must fall back to the peer name rather than keeping
            // whatever was playing when it was last on.
            this._island?.setNowPlaying(null);
        }

        if (this._menuOpen)
            await this._clipboardMenu?.refresh();

        // Menu-open only, like the clipboard's. The count on the collapsed row is the only thing that
        // wants refreshing when nobody is looking, and it is drawn from this same call the moment the
        // popup opens — so polling it while closed would buy a number nobody can see.
        if (this._menuOpen)
            await this._notesMenu?.refresh();

        // ── The two microcontrollers, for the status lights ─────────────────────
        //
        // Polled whether or not the menu is open, unlike everything the Deck reads, because the lights
        // are the one thing here whose whole purpose is answering "is that device there" *before* you
        // go looking for it — and the panel is visible all the time.
        //
        // Both are cheap and both are independent of each other and of the phone: the strip answers
        // over Wi-Fi on its own address, and the room's ESP8266 on another. That independence is the
        // reason there are three lights and not one.
        const esp = await this._daemon.callJson('EspState');
        if (!this._island)
            return;
        this._setLight('room', esp === null ? null : esp.available !== false);

        const strip = await this._daemon.callJson('LightStatus');
        if (!this._island)
            return;
        // `answered`, NOT `reachable`. This light was green while the strip was two networks away,
        // because `wled.reachable` means "realtime frames can be *sent*" — true for any address that
        // resolves, since UDP is fire-and-forget and nothing reports that nobody is listening. Worse on
        // a foreign network, where a pinned private address like 192.168.1.30 may exist and not be the
        // strip. `answered` is the only field here that means a device replied.
        //
        // Reported by the user from the office, with the phone showing the same strip as unreachable —
        // the phone probes it directly, so the two surfaces disagreeing was the tell.
        this._setLight('strip', strip === null ? null : !!strip.wled?.answered);

        // Gated on the menu being open, and this one is not just about drawing: every read here is a
        // request the ESP answers over the same serial line its own sampler uses.
        if (this._menuOpen)
            await this._deck?.refresh();

        // The tiles whose state lives in the daemon rather than in GSettings. Also menu-open only —
        // `sync()` stays cheap and runs regardless; this is the half that costs round trips.
        if (this._menuOpen)
            await this._quick?.syncLive();

        const limits = await this._daemon.call('Limitations');
        if (!this._island)
            return;
        this._limitsExpander.menu.removeAll();
        if (Array.isArray(limits) && limits.length) {
            this._limitsExpander.label.text = `Limitations (${limits.length})`;
            for (const l of limits) {
                const item = new PopupMenu.PopupMenuItem(l, {reactive: false});
                item.label.clutter_text.line_wrap = true;
                item.label.add_style_class_name('orbit-menu-dim');
                this._limitsExpander.menu.addMenuItem(item);
            }
        } else {
            this._limitsExpander.label.text = 'No limitations';
        }

        const fp = this._daemon.fingerprint;
        this._fingerprintItem.label.text = fp
            ? `this laptop\n${fp}`
            : '';
    }

    /**
     * Pick the transfer the island should show, out of `PluginSnapshot`'s `filetransfer`
     * entry.
     *
     * ⚠ The exact snapshot shape is not yet fixed — T5 is unwritten as this ships, and
     * PROTOCOL.md specifies the *wire* (`offer`/`progress`/`done`) rather than the
     * daemon's snapshot JSON. So this reads tolerantly: an array, or an object with
     * `transfers`/`active`, and per-item it accepts `received`/`transferred`/`offset` for
     * the byte count. If the lead settles on one shape, delete the alternatives — but do
     * not make it strict *and* silent, or a shape change becomes an empty panel with no
     * explanation.
     *
     * Fields used: `{id, name, size, received, done|state, thumbnail_png_b64}`.
     */
    _pickTransfer(snap) {
        const ft = snap?.['filetransfer'] ?? snap?.['file-transfer'] ?? null;
        if (!ft)
            return null;

        const list = Array.isArray(ft)
            ? ft
            : (ft.transfers ?? ft.active ?? (ft.id ? [ft] : []));
        if (!Array.isArray(list) || list.length === 0)
            return null;

        const shaped = list.map(t => {
            const done = t.done === true ||
                ['done', 'complete', 'completed', 'finished'].includes(
                    (t.state ?? '').toString().toLowerCase());
            return {
                id: t.id ?? t.name ?? 'transfer',
                name: t.name ?? 'file',
                size: Number(t.size ?? t.total ?? NaN),
                received: Number(t.received ?? t.transferred ?? t.offset ?? 0),
                done,
                thumbnail: giconFromBase64Png(t.thumbnail_png_b64),
            };
        });

        // An in-flight transfer always wins: it is the one with a changing number on it.
        const active = shaped.find(t => !t.done);
        if (active) {
            this._completedShown.delete(active.id);
            return active;
        }

        const finished = shaped[0];
        if (this._completedShown.has(finished.id))
            return null;   // its morph already played; do not replay it every poll
        this._completedShown.add(finished.id);
        // Bounded, because this set lives for the whole Shell session.
        if (this._completedShown.size > 64)
            this._completedShown.delete(this._completedShown.values().next().value);
        return finished;
    }
}
