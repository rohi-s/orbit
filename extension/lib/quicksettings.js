/**
 * Quick Settings grid — task T11.
 *
 * **Deliberately inside our own menu, not GNOME's Quick Settings panel.** §5.4 is explicit
 * that the Shell surface stays small, and the system panel is precisely the surface
 * `just-perfection` rearranges and `blur-my-shell` composites behind. Injecting tiles
 * there means fighting two extensions that are already installed and enabled, for a
 * placement nobody asked for. Our own grid, in our own popup, is ours to lay out — and it
 * is the same component library either way (§5.4: "written once and surfaced in five
 * places"), so nothing is lost by choosing the surface we control.
 *
 * Interaction, iOS-style: **tap to fire, long-press to expand.** Long-press uses
 * `Clutter.LongPressGesture`, which is how Shell 50's own AppIcon does it
 * (ui/appDisplay.js) — hand-rolling it from button-press plus a timer fights St.Button's
 * internal ClickGesture and misfires on touch.
 *
 * Every tile is one of three states, straight from §3.2:
 *   available          — works now
 *   unavailable+reason — greyed, *never hidden*, and says why in words
 *   degraded+reason    — works with a named limitation
 *
 * The `profiles` tile used to be the second kind, saying "not yet — Phase 4". Profiles have
 * worked for weeks, and the tile went on claiming otherwise because nothing made a stale
 * "unavailable" reason wrong in a way anyone would notice. Room profiles now live in the room
 * section, where they can be listed by name; the tile is gone.
 *
 * Tiles come in a fourth *kind*, `live`, whose state is read from the daemon rather than from
 * GSettings. Those are refreshed by `syncLive()` — separate from `sync()` on purpose, because
 * `sync()` is a cheap GSettings pass that runs on every menu open while `syncLive()` costs a
 * handful of D-Bus round trips and must only run while the menu is actually open.
 *
 * **`live` was missing from `_onTap`'s switch**, so for a while the three tiles built on it — tray,
 * lock-on-leave, remote control — drew correctly, read their state correctly, and did nothing at all
 * when tapped. Everything about them worked except the part that mattered, which is why review did
 * not catch it. Any new kind needs a case there.
 *
 * The last five tiles — lock, Do Not Disturb, sleep, hibernate, shut down — go through GNOME and
 * logind rather than through orbitd, which is a deliberate exception to "every tile is a daemon
 * call": these are the desktop's own business, the daemon has no such methods, and adding them would
 * buy a hop and a second place to be wrong. Shut down goes via gnome-session precisely so GNOME's own
 * confirmation dialog appears; hibernate is greyed here with the real reason, because this machine's
 * only swap is zram and zram lives in the memory hibernation would have to write out.
 */
import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import St from 'gi://St';

import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

import {DURATION, addTapAndLongPress, spring} from './components.js';

const COLUMNS = 2;

export class QuickGrid {
    /**
     * @param {object} opts
     * @param {object}   opts.daemon
     * @param {Gio.Settings} opts.settings
     * @param {Function} opts.onRefresh   re-poll everything (the "Refresh" tile)
     */
    constructor({daemon, settings, onRefresh}) {
        this._daemon = daemon;
        this._settings = settings;
        this._onRefresh = onRefresh;
        this._teardowns = [];
        this._tiles = new Map();

        this.section = new PopupMenu.PopupMenuSection();

        const holder = new PopupMenu.PopupBaseMenuItem({
            style_class: 'orbit-qs-holder',
            reactive: false,
            can_focus: false,
        });

        this._grid = new St.Widget({
            style_class: 'orbit-qs-grid',
            layout_manager: new Clutter.GridLayout({
                orientation: Clutter.Orientation.HORIZONTAL,
                column_homogeneous: true,
                row_homogeneous: true,
            }),
            x_expand: true,
        });
        holder.add_child(this._grid);
        this.section.addMenuItem(holder);

        // The long-press detail area. One shared row rather than per-tile expanders: the
        // popup has a finite height, and six expandable rows would push the fingerprint
        // off the bottom of the screen.
        this._detail = new PopupMenu.PopupMenuItem('', {reactive: false});
        this._detail.label.clutter_text.line_wrap = true;
        this._detail.label.add_style_class_name('orbit-qs-detail');
        this._detail.visible = false;
        this._detail.opacity = 0;
        this.section.addMenuItem(this._detail);

        this._build();
        this.sync();
    }

    destroy() {
        // Gestures hold a reference to the actor they are attached to, so an
        // un-torn-down gesture keeps a slice of the menu alive past disable().
        for (const teardown of this._teardowns) {
            try {
                teardown();
            } catch (e) {
                logError(e, 'Orbit: quick-settings teardown failed');
            }
        }
        this._teardowns = [];
        this._tiles.clear();
        this._dnd = undefined;
        this.section = null;
        this._daemon = null;
        this._settings = null;
        this._onRefresh = null;
    }

    // ── tile definitions ────────────────────────────────────────────────────
    get _defs() {
        return [
            {
                id: 'announce',
                label: 'Announce',
                icon: 'network-transmit-symbolic',
                kind: 'action',
                tap: () => this._announce(),
                detail: 'Sends the UDP announce on 5290 that starts discovery. Wired to ' +
                        'the daemon\'s Announce() — the same call orbitctl makes, so if ' +
                        'one works and the other does not, the bug is in the extension.',
            },
            {
                id: 'refresh',
                label: 'Refresh',
                icon: 'view-refresh-symbolic',
                kind: 'action',
                tap: () => this._onRefresh?.(),
                detail: 'Re-reads peers, link quality, battery, clipboard, notifications ' +
                        'and media now, instead of waiting for the next poll.',
            },
            {
                id: 'clipboard-sync',
                label: 'Clipboard',
                icon: 'edit-paste-symbolic',
                kind: 'toggle',
                key: 'clipboard-sync',
                detail: 'Forwards this laptop\'s clipboard to the daemon. Off by default ' +
                        'because clipboard-indicator@tudmotu.com is installed and two ' +
                        'clipboard owners feed each other in a loop (§8.3) — disable that ' +
                        'extension first. History and phone→laptop sync work either way.',
            },
            {
                id: 'show-battery',
                label: 'Battery arc',
                icon: 'battery-symbolic',
                kind: 'toggle',
                key: 'show-battery',
                detail: 'Draws the phone battery as an arc in the panel. Stays blank until ' +
                        'the battery plugin actually reports a value — an unmeasured ' +
                        'reading is shown as nothing, never as 0%.',
            },
            {
                id: 'show-notifications',
                label: 'Notifications',
                icon: 'user-available-symbolic',
                kind: 'toggle',
                key: 'show-notifications',
                detail: 'Shows the grouped notification list in this menu. This only ' +
                        'controls the *list*; it never filters individual notifications, ' +
                        'because the rule is demote only, never hide (§6/T8).',
            },
            // ── Things that existed only on the command line ────────────────────
            //
            // Every tile below drives a D-Bus method that has worked for weeks and had no desktop
            // surface at all. The `live` kind is new: its state comes from the daemon rather than from
            // GSettings, so it is refreshed by `syncLive()` and only while this menu is open.
            {
                id: 'tray',
                label: 'In GNOME tray',
                icon: 'preferences-system-notifications-symbolic',
                kind: 'live',
                tap: () => this._toggleTray(),
                read: () => this._readTray(),
                detail: 'Whether phone notifications become real desktop notifications. Not the ' +
                        'same switch as the Notifications tile above: that one controls the grouped ' +
                        'list inside this menu, this one decides whether they reach GNOME\'s tray ' +
                        'at all, live, honouring Do Not Disturb like any other app.',
            },
            {
                id: 'proximity',
                label: 'Lock on leave',
                icon: 'changes-prevent-symbolic',
                kind: 'live',
                tap: () => this._toggleProximity(),
                read: () => this._readProximity(),
                detail: 'Locks this laptop when the phone leaves the room, after a grace period. ' +
                        'Off by default and deliberately so: a false positive locks a machine ' +
                        'somebody is sitting at. Turning it on here keeps whatever grace is already ' +
                        'configured rather than resetting it.',
            },
            {
                id: 'remote-input',
                label: 'Remote control',
                icon: 'input-mouse-symbolic',
                kind: 'live',
                tap: () => this._toggleInput(),
                read: () => this._readInput(),
                detail: 'Lets the phone move this laptop\'s pointer and type on it. Off by ' +
                        'default, and it is on this grid mainly so that it is *visible*: it was ' +
                        'previously only settable and only checkable from the command line, ' +
                        'which is the wrong place for the one switch that hands another device ' +
                        'control of this desktop.',
            },
            // ── This laptop: lock, quiet, power ─────────────────────────────────
            //
            // These three go through GNOME and logind rather than through the daemon, which is a
            // deliberate exception to "everything on this grid is a daemon call". Locking, Do Not
            // Disturb and suspending are the desktop's own business; routing them via orbitd would
            // add a hop, a failure mode and a second place to be wrong, and the daemon has no such
            // methods to begin with.
            {
                id: 'btaudio',
                label: 'Phone sound here',
                icon: 'audio-headset-symbolic',
                kind: 'live',
                tap: () => this._toggleBtAudio(),
                read: () => this._readBtAudio(),
                detail: 'Connects this laptop as the phone\'s Bluetooth hands-free unit, so the ' +
                        'phone\'s audio comes out of here — including CALLS, which no app can ' +
                        'forward because Android forbids third-party call-audio capture. This is the ' +
                        'phone\'s own routing, which is why it works. Pairing itself stays in ' +
                        'Bluetooth settings: it needs a confirmation on both screens.',
            },
            {
                id: 'lock',
                label: 'Lock',
                icon: 'system-lock-screen-symbolic',
                kind: 'action',
                tap: () => this._lockScreen(),
                detail: 'Locks this laptop now, through org.gnome.ScreenSaver — the same interface ' +
                        'the proximity lock uses, so the two cannot behave differently. This is a ' +
                        'lock, not a sleep: everything keeps running.',
            },
            {
                id: 'dnd',
                label: 'Do not disturb',
                icon: 'notifications-disabled-symbolic',
                kind: 'live',
                tap: () => this._toggleDnd(),
                read: () => this._readDnd(),
                detail: 'GNOME\'s own Do Not Disturb, not an Orbit setting — the same switch as the ' +
                        'one in the calendar popover, so turning it on here shows there too. Phone ' +
                        'notifications still arrive and are still listed in this menu; they just ' +
                        'stop appearing as banners, like every other app\'s.',
            },
            {
                id: 'sleep',
                label: 'Sleep',
                icon: 'weather-clear-night-symbolic',
                kind: 'live',
                tap: () => this._power('Suspend'),
                read: () => this._readPower('CanSuspend', 'Suspend'),
                detail: 'Suspends this laptop through logind. The strip follows it down and comes ' +
                        'back in the same source on wake — see daemon/src/suspend.rs. One tap and ' +
                        'no confirmation, which matches GNOME\'s own suspend button: it is the one ' +
                        'power action that costs nothing to undo.',
            },
            {
                id: 'hibernate',
                label: 'Hibernate',
                icon: 'media-floppy-symbolic',
                kind: 'live',
                tap: () => this._power('Hibernate'),
                read: () => this._readPower('CanHibernate', 'Hibernate'),
                detail: 'Writes memory to swap and powers off. Needs disk swap of at least the size ' +
                        'of RAM; zram does not count, because it lives in the memory being saved.',
            },
            {
                id: 'shutdown',
                label: 'Shut down',
                icon: 'system-shutdown-symbolic',
                kind: 'action',
                tap: () => this._shutdown(),
                detail: 'Asks GNOME to shut down, which raises GNOME\'s own confirmation dialog ' +
                        'with its sixty-second countdown. Deliberately not logind\'s PowerOff: that ' +
                        'one goes immediately, and a mis-tap two tiles from Refresh should not be ' +
                        'able to switch the machine off.',
            },
        ];
    }

    _build() {
        const layout = this._grid.layout_manager;
        const defs = this._defs;

        for (let i = 0; i < defs.length; i++) {
            const def = defs[i];
            const tile = this._buildTile(def);
            layout.attach(tile.actor, i % COLUMNS, Math.floor(i / COLUMNS), 1, 1);
            this._tiles.set(def.id, tile);
        }
    }

    _buildTile(def) {
        const button = new St.Button({
            style_class: 'orbit-tile',
            can_focus: true,
            x_expand: true,
            y_expand: true,
            // Unavailable tiles stay focusable and long-pressable on purpose: the reason
            // has to be reachable, which is the whole difference between "greyed" and
            // "hidden".
            reactive: true,
        });

        const box = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL,
            x_expand: true,
            style_class: 'orbit-tile-box',
        });

        const icon = new St.Icon({
            icon_name: def.icon,
            style_class: 'orbit-tile-icon',
            x_align: Clutter.ActorAlign.CENTER,
        });
        const label = new St.Label({
            text: def.label,
            style_class: 'orbit-tile-label',
            x_align: Clutter.ActorAlign.CENTER,
        });
        label.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        const state = new St.Label({
            text: '',
            style_class: 'orbit-tile-state',
            x_align: Clutter.ActorAlign.CENTER,
        });
        state.clutter_text.ellipsize = Pango.EllipsizeMode.END;

        box.add_child(icon);
        box.add_child(label);
        box.add_child(state);
        button.set_child(box);

        const tile = {def, actor: button, icon, label, state};

        const teardown = addTapAndLongPress(button, {
            onTap: () => this._onTap(tile),
            onLongPress: () => this._expand(tile),
        });
        this._teardowns.push(teardown);

        return tile;
    }

    // ── interaction ─────────────────────────────────────────────────────────
    _onTap(tile) {
        const {def} = tile;

        // Press feedback. Goes through spring() so it disappears entirely — rather than
        // half-working — when animations are off.
        tile.actor.set_pivot_point(0.5, 0.5);
        spring(tile.actor, {scale_x: 0.94, scale_y: 0.94}, {
            duration: DURATION.TAP,
            overshoot: false,
            onComplete: () => spring(tile.actor, {scale_x: 1, scale_y: 1},
                {duration: DURATION.TAP}),
        });

        // A tile that has read itself as unavailable explains itself instead of firing, whatever
        // its kind. This is the same rule as the `unavailable` kind below, applied to the `live`
        // tiles — which learn they cannot work only after asking. Without it, tapping a Hibernate
        // tile that already knows there is no swap would still call `Hibernate()`.
        if (tile.live?.unavailable) {
            this._expand(tile);
            return;
        }

        switch (def.kind) {
        case 'toggle':
            this._settings?.set_boolean(def.key, !this._settings.get_boolean(def.key));
            this.sync();
            break;
        // `live` was missing from this switch, and the three tiles built for it — tray,
        // lock-on-leave, remote control — were therefore **dead on tap**: they drew, they read
        // their state from the daemon every time the menu opened, and a tap did nothing at all.
        // The bug was invisible in review precisely because everything else about them worked.
        case 'live':
        case 'action':
            def.tap?.();
            break;
        case 'unavailable':
            // A tap on an unavailable tile explains itself. Doing nothing here is the
            // failure mode §3.2 exists to prevent.
            this._expand(tile);
            break;
        }
    }

    /** Long-press: show this tile's detail text, or collapse if it is already showing. */
    _expand(tile) {
        // A reason discovered at read time beats the static detail text: "there is no disk swap on
        // this machine" is the answer, and the tile's general description is not.
        const why = tile.live?.reason ??
            (tile.def.kind === 'unavailable' ? tile.def.reason : tile.def.detail);
        const text = `${tile.def.label}: ${why}`;

        if (this._detail.visible && this._detail.label.text === text) {
            this._collapse();
            return;
        }

        this._detail.label.text = text;
        this._detail.visible = true;
        spring(this._detail, {opacity: 255}, {
            duration: DURATION.MORPH,
            overshoot: false,
        });
    }

    _collapse() {
        spring(this._detail, {opacity: 0}, {
            duration: DURATION.MORPH,
            overshoot: false,
            onComplete: () => {
                if (this._detail)
                    this._detail.visible = false;
            },
        });
    }

    /** Show a one-off result (an Announce reply, a failure) in the detail row. */
    note(text) {
        if (!this._detail)
            return;
        this._detail.label.text = text;
        this._detail.visible = true;
        this._detail.opacity = 255;
    }

    async _announce() {
        const reply = await this._daemon?.call('Announce');
        this.note(reply
            ? `Announce: ${reply}`
            : 'Announce got no answer from orbitd — is the daemon running? ' +
              'systemctl --user status orbit-daemon');
    }

    // ── the command-line-only actions, now tiles ────────────────────────────









    /**
     * One system-bus call to logind's Manager, awaited.
     *
     * `Gio.DBus.system.call` is promisified in GJS, so this reads as a normal await. Every caller
     * catches: logind refusing (polkit, no seat) must show as a tile that says why, never as an
     * unhandled rejection that takes the menu down with it.
     */
    async _login1(method, params = null) {
        return Gio.DBus.system.call(
            'org.freedesktop.login1',
            '/org/freedesktop/login1',
            'org.freedesktop.login1.Manager',
            method,
            params,
            null,
            Gio.DBusCallFlags.NONE,
            -1,
            null);
    }

    async _lockScreen() {
        try {
            await Gio.DBus.session.call(
                'org.gnome.ScreenSaver',
                '/org/gnome/ScreenSaver',
                'org.gnome.ScreenSaver',
                'Lock',
                null, null, Gio.DBusCallFlags.NONE, -1, null);
        } catch (e) {
            this.note(`Could not lock: ${e.message}`);
        }
    }

    /**
     * GNOME's Do Not Disturb is `org.gnome.desktop.notifications show-banners`, inverted. There is no
     * "dnd" key anywhere — the calendar popover's switch writes exactly this.
     *
     * The Gio.Settings object is built on demand and cached rather than in the constructor: it is a
     * schema this extension does not own, and a missing schema would abort construction of the whole
     * grid instead of greying out one tile.
     */
    _dndSettings() {
        if (this._dnd === undefined) {
            try {
                this._dnd = new Gio.Settings({schema_id: 'org.gnome.desktop.notifications'});
            } catch (e) {
                logError(e, 'Orbit: org.gnome.desktop.notifications is unavailable');
                this._dnd = null;
            }
        }
        return this._dnd;
    }

    _readDnd() {
        const g = this._dndSettings();
        if (!g) {
            return {
                text: '—',
                unavailable: true,
                reason: 'GNOME\'s notification settings schema is not installed on this system.',
            };
        }
        const quiet = !g.get_boolean('show-banners');
        return {text: quiet ? 'On' : 'Off', on: quiet};
    }

    async _toggleDnd() {
        const g = this._dndSettings();
        if (!g)
            return;
        const quiet = !g.get_boolean('show-banners');
        g.set_boolean('show-banners', quiet);   // was quiet, so now show them
        this.note(quiet
            ? 'Banners are back. Notifications will pop up again.'
            : 'Do Not Disturb is on. Notifications still arrive and are still listed here.');
        await this.syncLive();
    }

    /**
     * logind's `CanSuspend`/`CanHibernate` answer with a word, and all four matter:
     *
     *   yes        — allowed
     *   challenge  — allowed, but polkit will ask; the call still works, interactively
     *   no         — refused by policy
     *   na         — the *kernel or the machine* cannot do it at all
     *
     * `na` is the interesting one and it is the case on this laptop: swap is zram only, and zram
     * lives in the memory hibernation is trying to write out, so there is nowhere to write it. §3.2
     * says such a tile is greyed and says why, never hidden — an absent button teaches nothing.
     */
    async _readPower(canMethod, verb) {
        let answer;
        try {
            const reply = await this._login1(canMethod);
            answer = reply.deepUnpack()[0];
        } catch (e) {
            return {text: '—', unavailable: true, reason: `logind did not answer: ${e.message}`};
        }
        switch (answer) {
        case 'yes':
            return {text: 'Ready'};
        case 'challenge':
            return {text: 'Will ask'};
        case 'no':
            return {
                text: 'Not allowed',
                unavailable: true,
                reason: `this session is not permitted to ${verb.toLowerCase()} (polkit policy).`,
            };
        default:
            return {
                text: 'No swap',
                unavailable: true,
                reason: canMethod === 'CanHibernate'
                    ? 'this machine has no disk swap. Swap here is zram, which lives in the ' +
                      'memory hibernation would have to write out, so there is nowhere to put it.'
                    : `logind reports ${verb.toLowerCase()} as unavailable on this machine.`,
            };
        }
    }

    async _power(verb) {
        try {
            // `true` is logind's *interactive* flag: it lets polkit raise a prompt rather than
            // failing outright when the session needs authorising. It does not add a confirmation.
            await this._login1(verb, new GLib.Variant('(b)', [true]));
        } catch (e) {
            this.note(`Could not ${verb.toLowerCase()}: ${e.message}`);
        }
    }

    async _shutdown() {
        try {
            // gnome-session, not logind. This raises GNOME's own confirmation dialog with its
            // countdown; logind's PowerOff would go straight down with no way back.
            await Gio.DBus.session.call(
                'org.gnome.SessionManager',
                '/org/gnome/SessionManager',
                'org.gnome.SessionManager',
                'Shutdown',
                null, null, Gio.DBusCallFlags.NONE, -1, null);
        } catch (e) {
            this.note(`Could not ask GNOME to shut down: ${e.message}`);
        }
    }

    async _readBtAudio() {
        const doc = await this._daemon?.callJson('BtAudio');
        if (!doc)
            return {text: '—', unavailable: true, reason: 'the daemon did not answer.'};
        if (!doc.paired) {
            // Unavailable rather than "off": there is nothing to switch on, and the reason names the
            // one place the user can fix it.
            return {
                text: 'Not paired',
                unavailable: true,
                reason: doc.reason || 'no phone is paired with this laptop as a hands-free gateway.',
            };
        }
        if (!doc.connected)
            return {text: 'Off'};
        // Connected is not the same as carrying sound: a card in its `off` profile looks identical
        // over BlueZ. Saying so here is the difference between a tile that is right and one that is
        // merely green.
        if (doc.profile === 'off')
            return {text: 'No audio', on: true, reason: doc.reason};
        return {text: 'On', on: true};
    }

    async _toggleBtAudio() {
        const doc = await this._daemon?.callJson('BtAudio');
        const on = !!doc?.connected;
        // Reported before the call, because connecting took a measured 9.4 s against this phone and a
        // button that looks dead for nine seconds reads as broken.
        this.note(on ? 'Disconnecting…' : 'Connecting… this can take about ten seconds.');
        const msg = await this._daemon?.call('BtAudioConnect', !on);
        this.note(msg || 'Could not change the Bluetooth link.');
        await this.syncLive();
    }

    async _readInput() {
        const doc = await this._daemon?.callJson('InputStatus');
        if (!doc)
            return {text: '—', unavailable: true};
        if (!doc.enabled)
            return {text: 'Off'};
        // The binding matters: `relative` is trackpad-only, so touch and absolute positioning do not
        // work, and a tile that just said "On" would be hiding half the answer.
        return {text: doc.bound === 'relative' ? 'On · relative' : 'On', on: true};
    }

    async _toggleInput() {
        const doc = await this._daemon?.callJson('InputStatus');
        const on = !!doc?.enabled;
        // Re-enabled as `relative` rather than plain `on`. Relative is trackpad-only and cheaper, and
        // it is the weaker of the two grants — the right default for a switch that hands another
        // device control of this desktop. Absolute positioning is a deliberate `orbitctl input on`.
        const ok = await this._daemon?.call('InputEnable', !on, on ? '' : 'relative');
        this.note(ok
            ? (on
                ? 'The phone can no longer control this desktop.'
                : 'The phone can now move the pointer and type here, in relative mode.')
            : 'Could not change the remote-control switch.');
        await this.syncLive();
    }

    async _readTray() {
        const doc = await this._daemon?.callJson('DesktopNotifications');
        if (!doc)
            return {text: '—', unavailable: true};
        return doc.enabled ? {text: 'On', on: true} : {text: 'Off'};
    }

    async _toggleTray() {
        const doc = await this._daemon?.callJson('DesktopNotifications');
        const on = !!doc?.enabled;
        await this._daemon?.call('SetDesktopNotifications', !on);
        this.note(on
            ? 'Phone notifications will no longer appear in GNOME\'s tray. They are still listed here.'
            : 'Phone notifications will appear in GNOME\'s tray, live.');
        await this.syncLive();
    }

    async _readProximity() {
        const doc = await this._daemon?.callJson('ProximityStatus');
        if (!doc)
            return {text: '—', unavailable: true};
        if (!doc.enabled)
            return {text: 'Off'};
        // Enabled is not the same as armed, and the difference is the whole feature: armed means the
        // phone has been seen and a departure would now count. A tile saying only "On" would hide the
        // case where this is switched on and watching nothing.
        if (!doc.armed)
            return {text: 'On · not armed', on: true};
        return {text: doc.phone_present ? 'On · phone here' : 'On · phone away', on: true};
    }

    async _toggleProximity() {
        const doc = await this._daemon?.callJson('ProximityStatus');
        const on = !!doc?.enabled;
        // Grace 0 means "keep the configured grace". Passing the current value back would look
        // equivalent and is not: it would silently re-apply a number this UI never showed the user.
        const reply = await this._daemon?.call('SetProximityLock', !on, 0);
        this.note(reply
            ? (on
                ? 'This laptop will no longer lock when the phone leaves.'
                : `This laptop will lock when the phone leaves, after ${doc?.grace_secs ?? 90}s.`)
            : 'Could not change the proximity lock.');
        await this.syncLive();
    }

    /**
     * Re-read the tiles whose state lives in the daemon.
     *
     * Separate from [`sync`] because it is not free — a handful of D-Bus round trips — so the caller
     * only runs it while the menu is open. Every read is written into `tile.live` and then `sync()`
     * paints from it, which keeps one place deciding how a tile looks.
     */
    async syncLive() {
        if (!this._tiles)
            return;
        for (const tile of this._tiles.values()) {
            if (tile.def.kind !== 'live')
                continue;
            const live = await tile.def.read?.();
            if (!this._tiles)
                return;
            tile.live = live ?? {text: '—', unavailable: true};
            tile.state.text = tile.live.text ?? '';
        }
        this.sync();
    }

    /** Re-read every tile's state. Cheap: GSettings reads, no D-Bus. */
    sync() {
        if (!this._tiles)
            return;
        for (const tile of this._tiles.values()) {
            const {def} = tile;
            tile.actor.remove_style_class_name('orbit-tile-active');
            tile.actor.remove_style_class_name('orbit-tile-unavailable');

            switch (def.kind) {
            case 'toggle': {
                const on = this._settings?.get_boolean(def.key) ?? false;
                if (on)
                    tile.actor.add_style_class_name('orbit-tile-active');
                tile.state.text = on ? 'On' : 'Off';
                tile.actor.accessible_name = `${def.label}: ${on ? 'on' : 'off'}`;
                break;
            }
            case 'action':
                tile.state.text = '';
                tile.actor.accessible_name = def.label;
                break;
            case 'live':
                // Deliberately does not touch `state.text`. This method is the cheap GSettings pass
                // and runs on every open; blanking a live label here would make each of these tiles
                // flash to empty and back on every single sync.
                tile.actor.accessible_name = `${def.label}: ${tile.state.text || 'reading'}`;
                if (tile.live?.on)
                    tile.actor.add_style_class_name('orbit-tile-active');
                if (tile.live?.unavailable)
                    tile.actor.add_style_class_name('orbit-tile-unavailable');
                break;
            case 'unavailable':
                tile.actor.add_style_class_name('orbit-tile-unavailable');
                tile.state.text = 'Phase 4';
                tile.actor.accessible_name = `${def.label}: unavailable — ${def.reason}`;
                break;
            }
        }
    }
}
