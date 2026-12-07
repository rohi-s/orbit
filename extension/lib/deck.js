/**
 * The Deck — the popup's daily controls, laid out as a grid.
 *
 * ## Where the look comes from
 *
 * `roomcontrol@rohit.local`, which the user asked this to match, and its own stylesheet explains the
 * trick in a comment worth repeating: the button class carries **geometry and a hairline edge only** —
 * no background, no radius, no colours. Fill, hover and the accent all come from `popup-menu-item` on
 * the buttons themselves, so the result follows the system theme instead of imitating it. That is why
 * the reference's strip toggle is pink on this machine: it is the user's own accent colour, not a
 * colour anybody chose.
 *
 * Two traps in there, both learned the hard way by whoever wrote it:
 *
 * * `popup-menu-item`, **not** `.button`. `.button` carries a solid grey fill whose hover is the same
 *   grey lightened four percent, which reads as dead.
 * * Menu-item labels ellipsize by default, which chopped the headings to "Lights & F…".
 *
 * ## Why a rewrite rather than a restyle
 *
 * The first version of this surface was a list: one full-height row per switch, each with a label on
 * the left and a control on the right, plus a grid of twelve captioned tiles. It worked and it was
 * three screens tall. *"i dont want to omuch text and a list, i want grid with proper alignment."*
 * A row per control spends the popup's whole height on six controls; a row of buttons spends one row on
 * five. Nothing here is shorter than it was — it is *narrower per fact*.
 *
 * ## Order
 *
 * Media, then volume, then lights, then everything else, because that is the order they are reached
 * for. Anything that is configuration rather than control — announce, the display toggles, the
 * fingerprint, the limitations list — is deliberately **not** here; see `extension.js`, which puts it
 * behind one "More" row until Barycentre exists to own it properly.
 */
import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import St from 'gi://St';

import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import * as Slider from 'resource:///org/gnome/shell/ui/slider.js';

/** A section heading: small, upper-case, dim. */
export function heading(text) {
    const item = new PopupMenu.PopupBaseMenuItem({reactive: false, can_focus: false});
    const label = new St.Label({text, style_class: 'orbit-deck-heading', x_expand: true});
    // Menu items ellipsize by default, which is how the reference once showed "Lights & F…".
    label.clutter_text.ellipsize = Pango.EllipsizeMode.NONE;
    item.add_child(label);
    // Exposed under our own name rather than reached through `get_children()[0]`, and not as `.label`
    // either: PopupBaseMenuItem already uses that for its own purposes on some subclasses, so shadowing
    // it is a collision waiting to happen.
    item.headingLabel = label;
    return item;
}

/**
 * One row of equal-width buttons in a single menu row.
 *
 * `entries` are `{label, onClick}`; the returned row exposes `buttons` by label so a caller can mark
 * one as current with `setChecked`.
 */
export function buttonRow(entries, onHint = null) {
    const item = new PopupMenu.PopupBaseMenuItem({
        reactive: false,
        can_focus: false,
        activate: false,
    });
    const box = new St.BoxLayout({style_class: 'orbit-deck-row', x_expand: true});
    const buttons = new Map();
    for (const e of entries) {
        const btn = new St.Button({
            label: e.label,
            style_class: 'popup-menu-item orbit-deck-btn',
            x_expand: true,
            can_focus: true,
        });
        // Deliberately does not close the menu: these get pressed in sequence.
        btn.connect('clicked', () => e.onClick());

        // ── The description, on hover only ───────────────────────────────────
        //
        // *"the text of description will only be shown on hover, not else."* Which is the only way a
        // grid this dense can explain itself: a caption under every button is the list layout coming
        // back in disguise, and a five-button row has no room for five sentences.
        //
        // `notify::hover` rather than enter/leave events: St.Button already tracks hover for its own
        // styling, so this reads the state it is keeping anyway instead of adding a second, parallel
        // notion of the same thing that can disagree with it.
        //
        // Keyboard focus counts as hover here for the same reason — someone tabbing through the grid
        // needs the description just as much, and more.
        // Held on the button and read *live* rather than captured, because some of these change: a
        // control that cannot work has to be able to say why, and the why is only known after a poll.
        btn.orbitDesc = e.desc ?? null;
        if (onHint) {
            btn.connect('notify::hover', () => onHint(btn.hover ? btn.orbitDesc : null));
            btn.connect('key-focus-in', () => onHint(btn.orbitDesc));
            btn.connect('key-focus-out', () => onHint(null));
        }

        box.add_child(btn);
        buttons.set(e.label, btn);
    }
    item.add_child(box);
    item.buttons = buttons;
    return item;
}

/** Mark a button as the current one. `checked` is the accent state, styled from the theme's accent. */
export function setChecked(button, on) {
    if (!button)
        return;
    if (on)
        button.add_style_pseudo_class('checked');
    else
        button.remove_style_pseudo_class('checked');
}

/** A slider row with a leading symbolic icon. */
export function sliderRow(iconName, onSettle, {onIcon = null, iconDesc = null, onHint = null} = {}) {
    const item = new PopupMenu.PopupBaseMenuItem({activate: false});
    // The leading glyph is a button when there is something for it to do. Conventional placement: the
    // speaker on a volume row is where every other volume control puts mute, so it needs no label and
    // costs no extra row — which is the whole point when the complaint was height.
    let icon;
    if (onIcon) {
        icon = new St.Button({
            style_class: 'orbit-deck-iconbtn',
            can_focus: true,
            child: new St.Icon({icon_name: iconName, style_class: 'popup-menu-icon'}),
        });
        icon.connect('clicked', () => onIcon());
        icon.orbitDesc = iconDesc;
        if (onHint) {
            icon.connect('notify::hover', () => onHint(icon.hover ? icon.orbitDesc : null));
            icon.connect('key-focus-in', () => onHint(icon.orbitDesc));
            icon.connect('key-focus-out', () => onHint(null));
        }
    } else {
        icon = new St.Icon({icon_name: iconName, style_class: 'popup-menu-icon'});
    }
    item.add_child(icon);
    const slider = new Slider.Slider(0);
    // Without this the slider renders zero-width — the reference carries the same note.
    slider.x_expand = true;
    item.add_child(slider);

    let debounce = 0;
    let guard = false;
    slider.connect('notify::value', () => {
        if (guard)
            return;
        // A drag emits a stream of values. Coalesce, so the device gets one request when the finger
        // settles rather than forty on the way there.
        if (debounce)
            GLib.Source.remove(debounce);
        debounce = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 250, () => {
            debounce = 0;
            onSettle(slider.value);
            return GLib.SOURCE_REMOVE;
        });
    });

    return {
        item,
        slider,
        icon,
        /** Write a value in without it reading as a drag. */
        set(v) {
            guard = true;
            slider.value = Math.max(0, Math.min(1, v));
            guard = false;
        },
        destroy() {
            if (debounce) {
                GLib.Source.remove(debounce);
                debounce = 0;
            }
        },
    };
}

/** Which relays exist, named as the firmware names them so every surface says the same words. */
const RELAYS = [
    {n: 1, label: 'Main light', desc: 'The room\'s main light. Absolute, so this agrees with the wall switch.'},
    {n: 2, label: 'Night light', desc: 'The night light.'},
    {n: 3, label: 'Fan power', desc: 'Mains power to the fan. Speed is set separately, below.'},
];

const FAN = [
    {label: 'Off', speed: 0},
    {label: '1', speed: 1},
    {label: '2', speed: 2},
    {label: '3', speed: 3},
    {label: '4', speed: 4},
];

/** Dim modes, in the firmware's own numbering. */
const DIM = [
    {label: 'Dim all', mode: 0, desc: 'Dim every light on the dimmer channel.'},
    {label: 'Dim lights', mode: 1, desc: 'Dim the lights only, leaving the fan alone.'},
    {label: 'Undim', mode: 2, desc: 'Back to full brightness.'},
];

/** Strip sources, with short labels. The daemon's own labels are sentences; a chip needs a word. */
const SOURCES = [
    {id: 'off', label: 'Off', desc: 'Power the strip down.'},
    {id: 'static', label: 'Static', desc: 'The strip\'s own colour or effect, with nothing streaming to it.'},
    {id: 'music-perimeter', label: 'Music', desc: 'Sound-reactive across the whole strip, split left and right of the screen.'},
    {id: 'music-edge', label: 'Edges', desc: 'Sound-reactive on the two vertical edges only, as meters climbing from the bottom.'},
    {id: 'screen', label: 'Screen', desc: 'Bias lighting: every LED takes the colour of the part of the screen it sits beside.'},
];

export class Deck {
    constructor({daemon, onNote, onHint}) {
        this._daemon = daemon;
        this._onNote = onNote;
        // One shared line at the top of the popup, written by whichever control is under the pointer.
        this._hint = text => onHint?.(text);
        this._open = false;
        this._pending = new Map();
        this._syncing = false;
        this._teardowns = [];

        this.section = new PopupMenu.PopupMenuSection();
        const add = i => this.section.addMenuItem(i);

        // ── Volume ───────────────────────────────────────────────────────────
        add(heading('Master volume'));
        // A 0.0-1.0 fraction, not a percentage: `orbitctl dm master` divides by 100 before calling,
        // which is the tell. Sending 48 instead of 0.48 is clamped to 1.0 - full volume, instantly.
        this._volume = sliderRow('audio-volume-high-symbolic', v => {
            this._daemon?.call('DeskMediaMasterVolume', v);
        }, {
            onIcon: () => this._toggleMute(),
            iconDesc: 'Mute this laptop, level untouched. Sound below duplicates, so this leaves ' +
                      'the phone playing.',
            onHint: this._hint,
        });
        this._teardowns.push(() => this._volume.destroy());
        add(this._volume.item);

        // ── Lights and fan ───────────────────────────────────────────────────
        this._roomHeading = heading('Lights & fan');
        add(this._roomHeading);
        this._relayRow = buttonRow(RELAYS.map(r => ({
            label: r.label,
            onClick: () => this._toggleRelay(r.n),
            desc: r.desc,
        })), this._hint);
        add(this._relayRow);

        add(heading('Fan speed'));
        this._fanRow = buttonRow(FAN.map(f => ({
            label: f.label,
            onClick: () => this._send('fan', f.speed),
            desc: f.speed === 0
                ? 'Stop the fan. The fan\'s own relay stays on.'
                : `Fan speed ${f.speed} of 4.`,
        })), this._hint);
        add(this._fanRow);

        add(heading('Scenes'));
        this._dimRow = buttonRow(DIM.map(d => ({
            label: d.label,
            onClick: () => this._send('dim', d.mode),
            desc: d.desc,
        })), this._hint);
        add(this._dimRow);

        // Room profiles get their own row, built on refresh because their names come from a file.
        this._profileRow = null;
        this._profileHeading = heading('Rooms');
        this._profileHeading.visible = false;
        add(this._profileHeading);
        this._profileHolder = new PopupMenu.PopupMenuSection();
        add(this._profileHolder);

        // ── Strip ────────────────────────────────────────────────────────────
        add(new PopupMenu.PopupSeparatorMenuItem());
        this._stripSwitch = new PopupMenu.PopupSwitchMenuItem('LED strip', false);
        const sid = this._stripSwitch.connect('toggled', (_i, on) => {
            // Required, not defensive: `setToggleState` assigns the switch's own state, the switch
            // emits notify::state, and the item turns that into `toggled` — indistinguishable from a
            // human flipping it. Read out of Shell 50's popupMenu.js. Without the guard, drawing a
            // reading commands the device to match the reading it came from.
            if (this._syncing)
                return;
            this._setSource(on ? 'static' : 'off');
        });
        this._teardowns.push(() => this._stripSwitch.disconnect(sid));
        add(this._stripSwitch);

        this._bri = sliderRow('display-brightness-symbolic', v => {
            const bri = Math.max(1, Math.round(v * 255));
            this._daemon?.call('LightBrightness', bri);
        });
        this._teardowns.push(() => this._bri.destroy());
        add(this._bri.item);

        this._sourceRow = buttonRow(SOURCES.map(s => ({
            label: s.label,
            onClick: () => this._setSource(s.id),
            desc: s.desc,
        })), this._hint);
        add(this._sourceRow);

        // ── Phone ────────────────────────────────────────────────────────────
        add(new PopupMenu.PopupSeparatorMenuItem());
        add(heading('Phone'));
        this._phoneRow = buttonRow([
            {
                label: 'Find',
                onClick: () => this._findPhone(),
                desc: 'Ring the phone at full volume, past silent mode. Stops after a minute; ' +
                      'press again to stop it now.',
            },
            {
                label: 'Code',
                onClick: () => this._takeOtp(),
                desc: 'Copy the phone\'s newest one-time code here. Taking one consumes it, so this ' +
                      'lights only while one waits.',
            },
            {
                label: 'Sound',
                onClick: () => this._toggleAudioOut(),
                desc: 'Play this laptop\'s sound through the phone. Silence is not sent, so leaving ' +
                      'it on is nearly free.',
            },
            {
                label: 'Screen',
                onClick: () => this._toggleMirror(),
                desc: 'Show the phone\'s screen here. The phone grants capture on its own side.',
            },
        ], this._hint);
        add(this._phoneRow);
    }

    destroy() {
        for (const t of this._teardowns) {
            try {
                t();
            } catch (e) {
                logError(e, 'Orbit: deck teardown failed');
            }
        }
        this._teardowns = [];
        this._clearRingTimer();
        this._pending.clear();
        this.section = null;
        this._daemon = null;
        this._onNote = null;
    }

    setMenuOpen(open) {
        this._open = open;
    }

    _note(text) {
        this._onNote?.(text);
    }

    // ── the house ────────────────────────────────────────────────────────────
    async _send(kind, value) {
        const ok = await this._daemon?.call('EspCommand', kind, value);
        if (this.section && ok)
            await this.refresh();
    }

    async _toggleRelay(n) {
        // Absolute, never the bare `relay` toggle kind: this row draws a known state, and a command
        // whose meaning depends on what the device believes would invert after any use of the wall
        // switch. Absolute is also idempotent, so a press that agrees with the wall costs one request.
        const want = !this._relayState(n);
        this._pending.set(n, want);
        this._paintRelays();
        const ok = await this._daemon?.call('EspCommand', want ? 'relay-on' : 'relay-off', n);
        if (!this.section)
            return;
        if (!ok) {
            this._pending.delete(n);
            this._paintRelays();
            return;
        }
        // Confirmed by a fresh reading, never by the command returning true: the daemon acknowledging
        // a queued command is not the wall having changed, and the firmware's inrush stagger puts
        // those more than a second apart.
        await this.refresh();
    }

    _relayState(n) {
        if (this._pending.has(n))
            return this._pending.get(n);
        return !!this._relays?.[String(n)];
    }

    _paintRelays() {
        for (const r of RELAYS)
            setChecked(this._relayRow.buttons.get(r.label), this._relayState(r.n));
        // The heading carries the pending state, because a button row has nowhere to put a word. It
        // matters because the firmware's inrush stagger can hold a command for over a second, and
        // without this a queued press is indistinguishable from a dead one.
        const waiting = this._pending.size > 0;
        this._roomHeading.headingLabel.text = waiting ? 'Lights & fan · waiting' : 'Lights & fan';
    }

    // ── the strip ────────────────────────────────────────────────────────────
    async _setSource(id) {
        const reply = await this._daemon?.call('LightSource', id);
        if (!this.section)
            return;
        if (!reply)
            this._note('The strip did not take that source.');
        await this.refresh();
    }

    // ── phone actions ────────────────────────────────────────────────────────
    _clearRingTimer() {
        if (this._ringTimerId) {
            GLib.Source.remove(this._ringTimerId);
            this._ringTimerId = 0;
        }
    }

    async _findPhone() {
        if (this._ringing) {
            const reply = await this._daemon?.call('StopRinging');
            this._clearRingTimer();
            this._ringing = false;
            this._note(reply || 'Asked the phone to stop.');
            this._paintPhone();
            return;
        }
        const reply = await this._daemon?.call('RingPhone');
        if (!this.section)
            return;
        this._ringing = !!reply;
        this._note(reply || 'No answer from orbitd.');
        this._clearRingTimer();
        if (this._ringing) {
            // The daemon stops after a minute, so the button has to stop claiming otherwise.
            this._ringTimerId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 62, () => {
                this._ringTimerId = 0;
                this._ringing = false;
                this._paintPhone();
                return GLib.SOURCE_REMOVE;
            });
        }
        this._paintPhone();
    }

    async _takeOtp() {
        // Read before taking. `OtpTake` *consumes* the code, so a speculative call destroys the one
        // thing wanted — the only button here where a wasted press is not free.
        const status = await this._daemon?.callJson('OtpStatus');
        if (!status?.available) {
            this._note('No one-time code waiting.');
            return;
        }
        const code = await this._daemon?.call('OtpTake');
        if (!code) {
            this._note('The code expired between reading and taking.');
            return;
        }
        const ok = await this._daemon?.call('ClipboardPush', code);
        // By length, never by value: this menu can be open on a shared screen.
        this._note(ok ? `Copied ${code.length} characters.` : 'Took the code but the clipboard refused it.');
        await this.refresh();
    }

    async _toggleAudioOut() {
        const doc = await this._daemon?.callJson('AudioOutStatus');
        if (doc?.requested) {
            await this._daemon?.call('AudioOutStop');
            this._note('Sound stays on this laptop.');
        } else {
            const reply = await this._daemon?.call('AudioOutStart');
            this._note(reply || 'Could not send sound to the phone.');
        }
        await this.refresh();
    }

    async _toggleMirror() {
        const streams = await this._daemon?.callJson('Streams');
        const live = Array.isArray(streams) && streams.some(s => s?.kind === 'mirror-in');
        if (live) {
            await this._daemon?.call('MirrorStop');
            this._note('Stopped the phone screen.');
        } else {
            const ok = await this._daemon?.call('MirrorPhone');
            this._note(ok ? 'Asked the phone for its screen.' : 'The phone declined.');
        }
        await this.refresh();
    }

    _paintPhone() {
        setChecked(this._phoneRow.buttons.get('Find'), !!this._ringing);
        setChecked(this._phoneRow.buttons.get('Sound'), !!this._audioOut);
        setChecked(this._phoneRow.buttons.get('Screen'), !!this._mirroring);
        setChecked(this._phoneRow.buttons.get('Code'), !!this._otpReady);

        // Greyed with the reason in its own description, never hidden — and the reason is actionable,
        // which is the only kind worth printing. One command, once, and this button works for ever.
        const screen = this._phoneRow.buttons.get('Screen');
        if (screen) {
            const ready = this._mirrorReady !== false;
            screen.reactive = ready;
            screen.orbitDesc = ready
                ? 'Show the phone\'s screen here. The phone grants capture on its own side.'
                // Actionable, and short enough to fit: one command, once, and it is remembered.
                : 'Needs the phone\'s screen passphrase. Run  orbitctl mirror phone  once and type it.';
        }

        // Same treatment: a code that is not there cannot be copied, and a button that looks live and
        // does nothing is worse than one that says why.
        const code = this._phoneRow.buttons.get('Code');
        if (code) {
            code.reactive = !!this._otpReady;
            code.orbitDesc = this._otpReady
                ? 'Copy the phone\'s newest one-time code here. Taking one consumes it.'
                : 'No code waiting. Codes are read out of notifications and forgotten once taken.';
        }
    }

    // ── data ─────────────────────────────────────────────────────────────────
    async refresh() {
        if (!this.section || !this._open)
            return;

        // The house. Every read here is a request the microcontroller answers over the same serial
        // line its own sampler uses, which is why none of this runs with the menu shut.
        const esp = await this._daemon?.callJson('EspState');
        if (!this.section)
            return;
        const reachable = !!esp && esp.available !== false;
        this._relays = reachable ? (esp.relays ?? {}) : null;

        for (const [n, want] of [...this._pending]) {
            if (this._relays && !!this._relays[String(n)] === want)
                this._pending.delete(n);
        }
        this._paintRelays();

        for (const r of RELAYS)
            this._relayRow.buttons.get(r.label).reactive = reachable;
        const fan = reachable && Number.isInteger(esp.fan_speed) ? esp.fan_speed : null;
        for (const f of FAN) {
            const b = this._fanRow.buttons.get(f.label);
            setChecked(b, f.speed === fan);
            b.reactive = reachable;
        }
        for (const d of DIM)
            this._dimRow.buttons.get(d.label).reactive = reachable;

        await this._refreshStrip();
        await this._refreshProfiles();
        await this._refreshPhone();
        await this._refreshVolume();
    }

    /**
     * Where the volume knob actually sits.
     *
     * `DeskMedia` was the obvious document and carries no master volume at all — its top level is
     * players, the browser extension, commands and a note. A slider initialised from a missing field
     * sits at zero and jumps the volume the moment it is touched, which is worse than no slider. The
     * daemon gained a `MasterVolume` getter for this; the setter had been on the bus since the phone's
     * volume panel was built, and nothing could read it back.
     */
    async _refreshVolume() {
        const doc = await this._daemon?.callJson('MasterVolume');
        if (!this.section)
            return;
        if (typeof doc?.level === 'number')
            this._volume.set(doc.level);
        this._muted = !!doc?.muted;
        this._paintMute();
    }

    _paintMute() {
        const btn = this._volume.icon;
        if (!btn || !btn.get_child)
            return;
        const child = btn.get_child();
        if (child) {
            // The glyph carries the state, which is what makes this affordable without a label. Three
            // levels rather than two, because a speaker at "high" next to a slider at 5% is a small
            // lie the icon set can just as easily tell the truth about.
            child.icon_name = this._muted
                ? 'audio-volume-muted-symbolic'
                : (this._volume.slider.value < 0.02 ? 'audio-volume-low-symbolic'
                    : this._volume.slider.value < 0.55 ? 'audio-volume-medium-symbolic'
                        : 'audio-volume-high-symbolic');
        }
        setChecked(btn, this._muted);
        btn.accessible_name = this._muted ? 'Unmute this laptop' : 'Mute this laptop';
    }

    async _toggleMute() {
        const want = !this._muted;
        const ok = await this._daemon?.call('SetMasterMute', want);
        if (!this.section)
            return;
        if (!ok) {
            this._note('Could not change this laptop\'s mute.');
            return;
        }
        // Painted immediately, then confirmed by the next poll. Waiting a whole interval for a mute
        // button to change reads as a dead button even when the mute worked.
        this._muted = want;
        this._paintMute();
        this._note(want
            ? 'Laptop speakers muted. Anything being sent to the phone keeps playing there.'
            : 'Laptop speakers unmuted.');
    }

    async _refreshStrip() {
        const doc = await this._daemon?.callJson('LightSources');
        if (!this.section)
            return;
        const driving = doc?.source ?? null;
        this._syncing = true;
        this._stripSwitch.setToggleState(!!driving && driving !== 'off' && driving !== 'unknown');
        this._syncing = false;

        for (const s of SOURCES) {
            const b = this._sourceRow.buttons.get(s.label);
            setChecked(b, s.id === driving);
            const known = doc?.sources?.find(x => x.id === s.id);
            // Greyed rather than hidden, but with no room for the reason — a chip cannot carry a
            // sentence. The reason still lives in `orbitctl light sources`, which is where a "why not"
            // belongs; the popup's job is to stop offering something that cannot work.
            b.reactive = known ? known.available !== false : false;
        }

        // Nested under `wled`, not at the top level: `LightStatus` describes the *stack* — which
        // backend answered — and the device's own numbers live in that backend's sub-object.
        const st = await this._daemon?.callJson('LightStatus');
        const bri = st?.wled?.brightness;
        if (this.section && typeof bri === 'number')
            this._bri.set(bri / 255);
    }

    async _refreshProfiles() {
        const doc = await this._daemon?.callJson('Profiles');
        if (!this.section)
            return;
        const names = (doc?.profiles ?? []).map(p => p.name).filter(Boolean);
        this._profileHolder.removeAll();
        this._profileHeading.visible = names.length > 0;
        if (!names.length)
            return;
        const row = buttonRow(names.map(n => {
            const p = doc.profiles.find(x => x.name === n);
            return {
                label: n,
                onClick: () => this._daemon?.call('ApplyProfile', n).then(() => this.refresh()),
                // The profile's own description, which is written where the profile is defined — so
                // this row explains itself without anything here knowing what a profile does.
                desc: p?.description || `Apply the ${n} profile.`,
            };
        }), this._hint);
        for (const n of names)
            setChecked(row.buttons.get(n), n === doc.active);
        this._profileHolder.addMenuItem(row);
    }

    async _refreshPhone() {
        const [otp, audio, streams, mirror] = await Promise.all([
            this._daemon?.callJson('OtpStatus'),
            this._daemon?.callJson('AudioOutStatus'),
            this._daemon?.callJson('Streams'),
            this._daemon?.callJson('MirrorStatus'),
        ]);
        if (!this.section)
            return;
        this._otpReady = !!otp?.available;
        this._audioOut = !!audio?.requested;
        this._mirroring = Array.isArray(streams) && streams.some(s => s?.kind === 'mirror-in');
        // The phone's screen has its own guard with its own passphrase, and this laptop has to have
        // been told it once. Until then `MirrorPhone` refuses — which looked exactly like a dead
        // button, and the first version of this tile reported it as "the phone declined". It had not:
        // nobody had asked it.
        this._mirrorReady = mirror === null ? true : !!mirror.phone_passphrase_known;
        this._paintPhone();
    }
}
