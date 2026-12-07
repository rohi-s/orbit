/**
 * Media controls — task T6, Shell side.
 *
 * Daemon interface used (mirrored in lib/daemon.js's introspection XML):
 *
 *   MediaSessions() → s                                JSON array
 *   MediaCommand(s key, s action, s value) → b          action ∈ play|pause|toggle|next|
 *                                                       previous|stop|seek|volume
 *   SetPhoneMute(b muted) → s                           JSON {ok, device, muted}
 *
 * `MediaSessions` also carries `phone_audio` (each phone's own music output, by device id) and
 * `mute_target` (the phone a mute would address). Those two and `SetPhoneMute` are BACKLOG #62's
 * laptop-side half: the phone's speaker is muted from here, level untouched, so that a phone
 * forwarding its playback to this laptop can stop playing it in the room as well.
 *
 * Session shape is PROTOCOL.md's `media` / `op:"state"` element:
 *   { key, package, app_name, title, artist, album, duration_ms, position_ms,
 *     position_at (Unix ms), playing, can_seek, volume, volume_max, art_png_b64 }
 *
 * Two details from PROTOCOL.md drive the whole design of this file:
 *
 * 1. **`position_ms` is paired with `position_at` so the laptop can extrapolate.** The
 *    protocol calls this "the single most bandwidth-relevant decision in this plugin".
 *    So the progress bar here is advanced by a local timer from
 *    `position_ms + (now − position_at)`, and the daemon is never polled for it. Asking
 *    the daemon — which would ask the phone — 60 times a second for a number we can
 *    compute exactly is the thing the protocol was shaped to avoid.
 *
 * 2. **`art_png_b64` is sent once per `key` change, never on every update.** A state
 *    update for a session we already know legitimately arrives with no art, and treating
 *    that as "art removed" makes the cover flicker away one poll after it appears. Hence
 *    `_artCache`, keyed by session key.
 */
import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import St from 'gi://St';

import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import * as Slider from 'resource:///org/gnome/shell/ui/slider.js';

import {formatMs, giconFromBase64Png, oneLine, scaleFactor} from './components.js';
// One import from a sibling section rather than a fourth copy of a six-line helper. `deck.js` is
// where the accent-state convention lives, and the mute glyph here has to look like the mute glyph
// there — they are the same control aimed at two different machines.
import {setChecked} from './deck.js';

/** How often the local position estimate is redrawn while the menu is open. */
const TICK_MS = 500;
/** Art size in logical px; multiplied by the scale factor at build time. */
const ART_SIZE = 48;
/**
 * Longest track title the panel capsule will carry.
 *
 * Short on purpose. The capsule sits in the top bar next to everything else GNOME puts there, and its
 * label never ellipsizes, so every extra character pushes the clock along. 24 is enough to recognise a
 * track and short enough that a change is a nudge rather than a reflow.
 */
const CAPSULE_CHARS = 24;

/**
 * One card, whichever device it came from.
 *
 * The two sources describe the same thing in different units, and normalising once here is what lets
 * every painter and every control below stay ignorant of which device it is addressing:
 *
 * * The phone reports volume as an **index** out of `volume_max` (3 of 15), because that is what
 *   Android's stream volume is. The laptop reports a **0.0-1.0 fraction**, because that is what
 *   PipeWire and MPRIS use. Cards carry the fraction, and the phone's step is remembered so a write
 *   can be converted back.
 * * The phone reports milliseconds; MPRIS reports microseconds.
 * * The phone says `playing: true`; MPRIS says `status: "Playing"`.
 */
function phoneCard(s) {
    const max = Number(s.volume_max) > 0 ? Number(s.volume_max) : 0;
    const vol = Number(s.volume);
    return {
        kind: 'phone',
        key: s.key ?? '',
        app_name: s.app_name ?? '',
        title: s.title ?? '',
        artist: [s.artist, s.album].filter(Boolean).join(' — '),
        playing: !!s.playing,
        can_seek: !!s.can_seek,
        duration_ms: Number(s.duration_ms) || 0,
        position_ms: Number(s.position_ms) || 0,
        position_at: Number(s.position_at) || 0,
        volume: max > 0 && Number.isFinite(vol) ? vol / max : null,
        volume_max: max,
        art_png_b64: s.art_png_b64 ?? null,
    };
}

function laptopCard(p) {
    const vol = Number(p.volume);
    return {
        kind: 'laptop',
        key: p.id ?? '',
        app_name: p.identity ?? '',
        title: p.title ?? '',
        artist: [p.artist, p.album].filter(Boolean).join(' — '),
        playing: p.status === 'Playing',
        can_seek: !!p.can_seek,
        duration_ms: Math.round((Number(p.length_us) || 0) / 1000),
        position_ms: Math.round((Number(p.position_us) || 0) / 1000),
        position_at: Number(p.position_at) || 0,
        volume: Number.isFinite(vol) ? vol : null,
        volume_max: 0,
        // MPRIS gives art as an http URL. St cannot load one without a fetch, and the artifact rule
        // is no network from the Shell, so laptop cards show the generic glyph rather than a hole.
        art_png_b64: null,
    };
}

export class MediaSection {
    constructor({daemon}) {
        this._daemon = daemon;
        this._sessions = [];
        /**
         * Values the user has just set, held briefly against stale state.
         *
         * Keyed by session key: `{position_ms, position_at, volume, at}`. Every field optional.
         *
         * Why this is needed at all. Dragging the seek bar or the volume slider sends a command and
         * then writes the new value onto the current session optimistically — but `_refresh` replaces
         * `this._sessions` wholesale, and the packet already in flight still carries the *old*
         * position or volume, because the player has not been told yet. So the handle snaps back for
         * one tick and then jumps forward when the truth arrives. That is the glitch reported on
         * 2026-09-10 for both controls, and it is one bug wearing two hats.
         *
         * A hold is cleared as soon as an incoming value agrees with it, so the authoritative state
         * wins the moment it catches up — this delays reality, it does not replace it.
         */
        this._holds = new Map();
        this._index = 0;
        /** The key of the card the user chose, or null for "whatever is playing". */
        this._pinned = null;
        this._volDebounce = 0;
        this._volGuard = false;
        this._artCache = new Map();
        this._tickId = 0;
        this._open = false;
        this._seeking = false;
        this._unreachable = false;
        /**
         * What each connected phone last said about its own music output, keyed by device id, and
         * which phone a mute would address. Both straight off `MediaSessions` — BACKLOG #62.
         *
         * Kept on the section rather than folded into the cards because it is not per *session*: the
         * music stream belongs to the phone, and two players on one phone share it. The daemon
         * already picks the phone a mute goes to (the owner of the active session, else whichever is
         * connected) and publishes that choice as `mute_target`, so the glyph can draw the state of
         * the phone the button will actually hit rather than guessing at the same rule twice.
         */
        this._phoneAudio = {};
        this._muteTarget = null;

        this.section = new PopupMenu.PopupMenuSection();

        this._note = new PopupMenu.PopupMenuItem('', {reactive: false});
        this._note.label.clutter_text.line_wrap = true;
        this._note.label.add_style_class_name('orbit-menu-dim');
        this._note.visible = false;
        this.section.addMenuItem(this._note);

        this._header = this._buildHeader();
        this.section.addMenuItem(this._header);

        this._row = this._buildRow();
        this.section.addMenuItem(this._row);

        this._volumeRow = this._buildVolumeRow();
        this.section.addMenuItem(this._volumeRow);

        // Nothing to show until a session exists. This is not a §3.2 "hidden feature" —
        // silence is the honest rendering of "nothing is playing on either device". A *broken*
        // media plugin gets the note row instead, with the reason spelled out.
        //
        // All three, not just the card: the header and the volume row are part of the same object and
        // a stray "Laptop · 1/1" above an empty space is worse than nothing at all.
        this._row.visible = false;
        this._header.visible = false;
        this._volumeRow.visible = false;
    }

    destroy() {
        this._stopTicker();
        if (this._volDebounce) {
            GLib.Source.remove(this._volDebounce);
            this._volDebounce = 0;
        }
        this._artCache.clear();
        this.section = null;
        this._daemon = null;
    }

    /** The parent menu tells us when it opens; the ticker only runs while visible. */
    setMenuOpen(open) {
        this._open = open;
        this._syncTicker();
    }

    // ── build ───────────────────────────────────────────────────────────────
    _buildRow() {
        const row = new PopupMenu.PopupBaseMenuItem({
            style_class: 'orbit-media-row',
            reactive: false,
            can_focus: false,
        });

        const px = Math.round(ART_SIZE * scaleFactor());
        this._art = new St.Icon({
            style_class: 'orbit-media-art',
            icon_name: 'audio-x-generic-symbolic',
            icon_size: ART_SIZE,
            y_align: Clutter.ActorAlign.CENTER,
        });
        this._art.set_size(px, px);
        row.add_child(this._art);

        const column = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL,
            x_expand: true,
            style_class: 'orbit-media-column',
        });

        this._title = new St.Label({
            text: '',
            style_class: 'orbit-media-title',
            x_align: Clutter.ActorAlign.START,
        });
        this._title.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        this._title.clutter_text.single_line_mode = true;
        column.add_child(this._title);

        this._artist = new St.Label({
            text: '',
            style_class: 'orbit-menu-dim',
            x_align: Clutter.ActorAlign.START,
        });
        this._artist.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        this._artist.clutter_text.single_line_mode = true;
        column.add_child(this._artist);

        // Seek row: elapsed, slider, total.
        const seekRow = new St.BoxLayout({style_class: 'orbit-media-seek'});
        this._position = new St.Label({
            text: '--:--',
            style_class: 'orbit-media-time',
            y_align: Clutter.ActorAlign.CENTER,
        });
        this._duration = new St.Label({
            text: '--:--',
            style_class: 'orbit-media-time',
            y_align: Clutter.ActorAlign.CENTER,
        });

        this._slider = new Slider.Slider(0);
        this._slider.y_align = Clutter.ActorAlign.CENTER;
        // Freeze the extrapolation while a drag is in progress, or the local tick fights
        // the user's thumb and the handle jumps back every 500 ms.
        this._slider.connect('drag-begin', () => {
            this._seeking = true;
        });
        this._slider.connect('drag-end', () => {
            this._seeking = false;
            this._commitSeek();
        });

        seekRow.add_child(this._position);
        seekRow.add_child(this._slider);
        seekRow.add_child(this._duration);
        column.add_child(seekRow);

        // Transport. Symbolic names only, so an icon theme can restyle them.
        const controls = new St.BoxLayout({style_class: 'orbit-media-controls'});
        this._prev = this._transportButton('media-skip-backward-symbolic',
            () => this._command('previous'));
        this._toggle = this._transportButton('media-playback-start-symbolic',
            () => this._command('toggle'));
        this._next = this._transportButton('media-skip-forward-symbolic',
            () => this._command('next'));
        controls.add_child(this._prev);
        controls.add_child(this._toggle);
        controls.add_child(this._next);
        column.add_child(controls);

        row.add_child(column);
        return row;
    }

    /**
     * The card counter and the two arrows that walk the stack.
     *
     * A stack rather than "whichever is playing", which is what `_current` used to mean. With two
     * YouTube tabs and a phone session there are three things playing and only one was reachable — and
     * *which* one changed under you as playback state changed, which is the same complaint the phone's
     * source list had. The selection is now yours until you move it.
     */
    _buildHeader() {
        const item = new PopupMenu.PopupBaseMenuItem({
            reactive: false,
            can_focus: false,
            activate: false,
        });
        const box = new St.BoxLayout({x_expand: true});

        this._where = new St.Label({
            text: '',
            style_class: 'orbit-deck-heading',
            y_align: Clutter.ActorAlign.CENTER,
            x_expand: true,
        });
        this._where.clutter_text.ellipsize = Pango.EllipsizeMode.NONE;
        box.add_child(this._where);

        this._back = this._transportButton('go-previous-symbolic', () => this._step(-1));
        this._fwd = this._transportButton('go-next-symbolic', () => this._step(1));
        box.add_child(this._back);
        box.add_child(this._fwd);

        item.add_child(box);
        return item;
    }

    /**
     * Move the selection, wrapping.
     *
     * Wrapping because the stack is small: with three cards, "next" hitting a wall on the third is a
     * dead button more often than it is a useful boundary.
     */
    _step(by) {
        if (!this._sessions?.length)
            return;
        const n = this._sessions.length;
        this._index = ((this._index + by) % n + n) % n;
        // The selection is now explicit, so `_apply` must stop re-deriving it from what is playing.
        this._pinned = this._sessions[this._index]?.key ?? null;
        this._apply();
        this._syncTicker();
    }

    /** This card's own volume. Per tab, because each browser tab is its own player. */
    _buildVolumeRow() {
        const item = new PopupMenu.PopupBaseMenuItem({activate: false});
        // ── The speaker is a button, and it mutes the PHONE ──────────────────────────
        //
        // BACKLOG #62's laptop-side surface. The conventional place: the speaker at the head of a
        // volume row is where every other volume control puts mute, so it needs no label and costs no
        // extra row — the same argument `deck.js`'s `sliderRow` makes for the laptop's own mute.
        //
        // **It mutes the phone and only the phone.** On a laptop card the glyph stays inert, for a
        // reason rather than an omission: a laptop card is one MPRIS *player*, and a player has a
        // level and no mute bit — synthesising one from the level is precisely the fake this item
        // exists to replace, and `protocol/mute.rs` refuses a player scope with that reason. This
        // laptop's real mute is one row away, on the Deck's own volume row, where it already works.
        this._muteBtn = new St.Button({
            style_class: 'orbit-media-button',
            can_focus: true,
            child: new St.Icon({
                icon_name: 'audio-volume-high-symbolic',
                style_class: 'popup-menu-icon',
            }),
        });
        this._muteBtn.connect('clicked', () => this._togglePhoneMute());
        item.add_child(this._muteBtn);
        this._vol = new Slider.Slider(0);
        this._vol.x_expand = true;
        this._vol.y_align = Clutter.ActorAlign.CENTER;
        this._vol.connect('notify::value', () => {
            if (this._volGuard)
                return;
            // Coalesced: a drag emits a stream, and each write is a D-Bus call that ends in either a
            // browser message or an Android volume step.
            if (this._volDebounce)
                GLib.Source.remove(this._volDebounce);
            this._volDebounce = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 200, () => {
                this._volDebounce = 0;
                this._commitVolume();
                return GLib.SOURCE_REMOVE;
            });
        });
        item.add_child(this._vol);
        return item;
    }

    /** How long a just-set value outranks incoming state. */
    static HOLD_MS = 2500;

    /** Position within this many ms counts as "the seek landed". */
    static HOLD_POS_TOLERANCE_MS = 1500;

    /** Volume within this fraction counts as "the volume landed". */
    static HOLD_VOL_TOLERANCE = 0.02;

    _hold(key, patch) {
        if (!key)
            return;
        this._holds.set(key, {...(this._holds.get(key) ?? {}), ...patch, at: Date.now()});
    }

    /**
     * Re-assert anything the user set in the last `HOLD_MS`, and forget it once reality agrees.
     *
     * Runs immediately after `_sessions` is rebuilt, so the freshly-parsed cards carry the user's
     * value rather than the one that was true before they touched it.
     */
    _applyHolds() {
        if (!this._holds.size)
            return;
        const now = Date.now();
        for (const [key, h] of [...this._holds]) {
            if (now - h.at > MediaSection.HOLD_MS) {
                // Expired. The command was sent; if it never took effect, showing the truth is now
                // the more useful thing — a slider stuck on a value the player rejected is worse
                // than one that moves back.
                this._holds.delete(key);
                continue;
            }
            const s = this._sessions.find(x => x?.key === key);
            if (!s) {
                this._holds.delete(key);
                continue;
            }

            if (Number.isFinite(h.position_ms)) {
                const incoming = Number(s.position_ms);
                if (Number.isFinite(incoming) &&
                    Math.abs(incoming - h.position_ms) <= MediaSection.HOLD_POS_TOLERANCE_MS) {
                    delete h.position_ms;
                    delete h.position_at;
                } else {
                    s.position_ms = h.position_ms;
                    s.position_at = h.position_at;
                }
            }

            if (Number.isFinite(h.volume)) {
                const incoming = Number(s.volume);
                if (Number.isFinite(incoming) &&
                    Math.abs(incoming - h.volume) <= MediaSection.HOLD_VOL_TOLERANCE)
                    delete h.volume;
                else
                    s.volume = h.volume;
            }

            if (h.position_ms === undefined && h.volume === undefined)
                this._holds.delete(key);
        }
    }

    _setVolumeShown(fraction) {
        this._volGuard = true;
        this._vol.value = Math.max(0, Math.min(1, fraction));
        this._volGuard = false;
    }

    async _commitVolume() {
        const s = this._current;
        if (!s)
            return;
        const want = this._vol.value;
        // Held for the same reason as a seek: the next state packet was assembled before this
        // command existed, so without a hold the slider snaps back to where it was.
        this._hold(s.key, {volume: want});
        if (s.kind === 'laptop') {
            await this._daemon?.call('DeskMediaVolume', s.key, want);
            return;
        }
        // The phone takes an absolute *step*, not a fraction, and the signature is (s,s,s) so it goes
        // as a string. Rounding to the nearest step and sending that is the whole conversion; sending
        // a fraction would be read as step 0 or 1 and mute the phone.
        if (!s.volume_max)
            return;
        const step = Math.round(want * s.volume_max);
        await this._daemon?.call('MediaCommand', s.key, 'volume', String(step));
    }

    /**
     * Whether the phone a mute would hit is muted: true, false, or null for "it did not say".
     *
     * Null is a real third state and is not drawn as "not muted". An older phone build sends no flag
     * at all, and a speaker glyph confidently saying "sound is coming out" when nothing knows is the
     * failure this item is about — so an unknown leaves the glyph reading the level instead.
     */
    _phoneMuted() {
        const a = this._muteTarget ? this._phoneAudio?.[this._muteTarget] : null;
        return typeof a?.muted === 'boolean' ? a.muted : null;
    }

    /**
     * Mute or unmute the phone's music stream, leaving its level alone.
     *
     * Absolute, never a toggle *on the wire*: the state is decided here from what the user could see
     * and sent as a boolean. Same rule as the relays and for the same reason — the phone's own volume
     * row, `orbitctl media mute` and this button can all be looking at the same state, and a toggle
     * resolves to whichever packet happened to arrive last.
     *
     * `SetPhoneMute` answers `{ok, device, muted}` and `ok` means the request *reached* a phone, not
     * that Android honoured it. A refusal comes back later as `phone_audio[device].error`, which
     * [_apply] shows on the note row. Painting optimistically and letting the next poll correct it is
     * the same choice the Deck's mute makes: waiting a whole poll interval reads as a dead button even
     * when the mute worked.
     */
    async _togglePhoneMute() {
        const s = this._current;
        if (!s || s.kind !== 'phone')
            return;
        const known = this._phoneMuted();
        // With no flag to read, fall back to what the row is showing. Better than refusing the tap:
        // the daemon's answer will seed the flag either way.
        const want = !(known ?? (this._vol.value < 0.005));
        const doc = await this._daemon?.callJson('SetPhoneMute', want);
        if (!this.section)
            return;
        if (!doc?.ok) {
            this._note.visible = true;
            this._note.label.text = doc?.error
                ? `Could not mute the phone: ${doc.error}`
                : 'Could not mute the phone.';
            return;
        }
        const device = doc.device;
        if (device) {
            this._phoneAudio = {
                ...this._phoneAudio,
                [device]: {...(this._phoneAudio?.[device] ?? {}), muted: want, error: null},
            };
            this._muteTarget = device;
        }
        this._paintMute(s);
    }

    /**
     * The glyph, its accent state and its tooltip, for whichever card is showing.
     *
     * Three levels rather than two when it is not muted, because a speaker drawn at full next to a
     * slider at 5% is a small lie the icon set need not tell — the same three `deck.js` uses, so the
     * two rows cannot end up describing loudness differently.
     */
    _paintMute(s) {
        const btn = this._muteBtn;
        if (!btn)
            return;
        const isPhone = s?.kind === 'phone';
        const muted = isPhone && this._phoneMuted() === true;
        const child = btn.get_child();
        if (child) {
            child.icon_name = muted
                ? 'audio-volume-muted-symbolic'
                : (this._vol.value < 0.02 ? 'audio-volume-low-symbolic'
                    : this._vol.value < 0.55 ? 'audio-volume-medium-symbolic'
                        : 'audio-volume-high-symbolic');
        }
        setChecked(btn, muted);
        // Inert on a laptop card, and dimmed so it reads as an indicator rather than a dead button.
        btn.reactive = isPhone;
        btn.can_focus = isPhone;
        btn.opacity = isPhone ? 255 : 140;
        btn.accessible_name = !isPhone
            ? 'The laptop\'s own mute is on the Deck\'s volume row'
            : muted ? 'Unmute the phone' : 'Mute the phone';
    }

    _transportButton(iconName, onClick) {
        const button = new St.Button({
            style_class: 'orbit-media-button',
            can_focus: true,
            child: new St.Icon({icon_name: iconName, style_class: 'popup-menu-icon'}),
        });
        button.connect('clicked', () => onClick());
        return button;
    }

    // ── data ────────────────────────────────────────────────────────────────
    async refresh() {
        if (!this.section)
            return;
        try {
            const doc = await this._daemon?.callJson('MediaSessions');
            this._unreachable = doc === null;

            // ── The shape bug that hid this card entirely ────────────────────────
            //
            // This line read `Array.isArray(list) ? list : []`. `MediaSessions` returns
            // `{active_key, sessions: [...]}` and once returned a bare array — so after the daemon
            // changed shape, every session silently became zero, `_current` was null, and the row hid
            // itself. Not a crash and not a log line: the card simply was not there, which is why it
            // went unnoticed while two players were live. The panel capsule's now-playing line was
            // reading the same empty list and never worked either.
            //
            // Both shapes are accepted, because being tolerant here costs one `||` and the alternative
            // is this exact failure the next time either side moves.
            // The phone's own music output, and which phone a mute would address. Both are new in the
            // same daemon change as `SetPhoneMute`; on an older daemon they are simply absent and the
            // glyph falls back to reading the level. See [_phoneMuted].
            this._phoneAudio = (!Array.isArray(doc) && doc?.phone_audio) || {};
            this._muteTarget = (!Array.isArray(doc) && doc?.mute_target) || null;

            const phone = (Array.isArray(doc) ? doc : (doc?.sessions ?? []))
                // ── Drop our own echo ────────────────────────────────────────────
                //
                // Orbit publishes the *laptop's* media to the phone as a media session, so the phone
                // can control this machine. Reading the phone's sessions back therefore includes this
                // laptop's own playback, wearing Orbit's name — `package: dev.orbit.companion`,
                // artist "… · on your laptop". With the laptop's real players now in the same stack,
                // every laptop track appeared twice, once as itself and once as its own reflection.
                //
                // Filtered by package rather than by the artist suffix: the suffix is a label someone
                // may reword, the package is what the thing *is*.
                .filter(x => x?.package !== 'dev.orbit.companion');

            // The laptop's own players, which were never here at all. `DeskMedia.players` is one entry
            // per browser tab as well as per app, which is what makes per-tab volume possible: each
            // carries its own `volume` and its own id.
            const desk = await this._daemon?.callJson('DeskMedia');
            const laptop = desk?.players ?? [];

            this._sessions = [
                ...phone.map(phoneCard),
                ...laptop.map(laptopCard),
            ];

            this._applyHolds();

            // Drop cached art for sessions that are gone. Base64 PNGs are up to 64 KiB
            // each; a Map that only ever grows is a slow leak in a process that runs for
            // weeks.
            const live = new Set(this._sessions.map(s => s?.key).filter(Boolean));
            for (const key of [...this._artCache.keys()]) {
                if (!live.has(key))
                    this._artCache.delete(key);
            }

            // Actors are only touched while the popup is open. The poll now refreshes sessions even
            // when it is closed, because the panel capsule needs the *data* — and rebuilding labels,
            // decoding a 64 KiB cover and running the position ticker for a menu nobody is looking at
            // would be paying the whole cost of the popup to render one line of text.
            //
            // Opening the menu is safe: `open-state-changed` sets this flag *before* it triggers the
            // refresh, so the first apply after opening is a real one.
            if (this._open)
                this._apply();
        } catch (e) {
            logError(e, 'Orbit: media refresh failed');
        }
    }

    /**
     * What the panel capsule should say, or null.
     *
     * **Playing only.** A paused session must not hold the panel: the capsule's job is to say what is
     * happening, and a title sitting there for an hour after the music stopped is worse than the peer
     * name it replaced.
     *
     * Capped hard at [CAPSULE_CHARS] because this text is in the top bar, the label deliberately never
     * ellipsizes (see `island.js`), and a long track title would shove the panel's own items sideways
     * on every track change. The note glyph is what stops "Bohemian Rhapsody" reading like the name of
     * a paired device.
     */
    get capsuleLine() {
        const s = this._sessions.find(x => x?.playing);
        if (!s)
            return null;
        const text = (s.title || '').trim() || (s.app_name || '').trim();
        return text ? `♪ ${oneLine(text, CAPSULE_CHARS)}` : null;
    }

    /** The session the controls address: whatever is playing, else the first reported. */
    /**
     * The selected card.
     *
     * Pinned by key rather than by index, so a card keeps the selection when the list is rebuilt
     * around it — sessions come and go, and holding an index would silently move the selection to
     * whatever slid into that slot. Falls back to whatever is playing only when nothing is pinned,
     * which is the old behaviour and the right first choice on opening.
     */
    get _current() {
        if (!this._sessions?.length)
            return null;
        if (this._pinned) {
            const i = this._sessions.findIndex(s => s?.key === this._pinned);
            if (i >= 0) {
                this._index = i;
                return this._sessions[i];
            }
            // The pinned card is gone. Drop the pin rather than holding a dead key for ever.
            this._pinned = null;
        }
        const i = this._sessions.findIndex(s => s?.playing);
        this._index = i >= 0 ? i : 0;
        return this._sessions[this._index];
    }

    _apply() {
        if (this._unreachable) {
            this._note.visible = true;
            this._note.label.text =
                'orbitd did not answer MediaSessions() — this daemon build does not ' +
                'export it yet (T6). Transport control is unavailable until it does.';
            this._row.visible = false;
            this._header.visible = false;
            this._volumeRow.visible = false;
            this._syncTicker();
            return;
        }
        this._note.visible = false;

        const s = this._current;
        if (!s) {
            this._row.visible = false;
            this._header.visible = false;
            this._volumeRow.visible = false;
            this._syncTicker();
            return;
        }
        this._row.visible = true;
        this._header.visible = true;

        this._title.text = oneLine(s.title || s.app_name || 'Playing', 40);
        // The card already joined artist and album; `app_name` is the fallback and also the only thing
        // that says *which device and which tab*, which with four cards is the useful half.
        this._artist.text = oneLine(s.artist || s.app_name || '', 44);

        // The counter, and where this card came from. "2/4" alone does not say whether the thing you
        // are about to pause is on the laptop or in your pocket.
        const n = this._sessions.length;
        this._where.text = n > 1
            ? `${s.kind === 'phone' ? 'Phone' : 'Laptop'}  ·  ${this._index + 1}/${n}`
            : (s.kind === 'phone' ? 'Phone' : 'Laptop');
        this._back.reactive = n > 1;
        this._fwd.reactive = n > 1;
        this._back.opacity = n > 1 ? 255 : 90;
        this._fwd.opacity = n > 1 ? 255 : 90;

        // Volume, when the source reports one. A slider with nothing behind it is worse than no
        // slider: it would sit at zero and jump the level the moment it was touched.
        const hasVol = typeof s.volume === 'number';
        this._volumeRow.visible = hasVol;
        if (hasVol && !this._volDebounce)
            this._setVolumeShown(s.volume);
        // After the level is set, because the glyph's three loudness steps read it.
        this._paintMute(s);

        // A mute Android refused. Said out loud rather than left as a button that appears to do
        // nothing: the failure is on the phone and not fixable from here, so the only useful thing
        // this end can do is name it. Cleared by the phone's next good state, which clears the field.
        const muteError = this._muteTarget
            ? this._phoneAudio?.[this._muteTarget]?.error
            : null;
        if (muteError) {
            this._note.visible = true;
            this._note.label.text = `The phone could not mute its music: ${muteError}`;
        }

        // Art: cache-on-arrival, reuse otherwise. See the file header.
        if (s.art_png_b64) {
            const gicon = giconFromBase64Png(s.art_png_b64);
            if (gicon)
                this._artCache.set(s.key, gicon);
        }
        const art = this._artCache.get(s.key);
        if (art)
            this._art.gicon = art;
        else
            this._art.icon_name = 'audio-x-generic-symbolic';

        this._toggle.get_child().icon_name = s.playing
            ? 'media-playback-pause-symbolic'
            : 'media-playback-start-symbolic';

        // `can_seek:false` means the phone's session refuses seeks. Showing a draggable
        // bar that silently does nothing would be a lie; a dead bar with a reason on it
        // is the §3.2 answer.
        const seekable = s.can_seek !== false && Number.isFinite(Number(s.duration_ms));
        this._slider.reactive = seekable;
        this._slider.can_focus = seekable;
        this._slider.opacity = seekable ? 255 : 120;
        this._slider.accessible_name = seekable
            ? 'Seek'
            : 'This session does not allow seeking';

        this._duration.text = formatMs(Number(s.duration_ms));
        this._tick();
        this._syncTicker();
    }

    // ── local position extrapolation ────────────────────────────────────────
    /**
     * Best current position, computed locally.
     *
     * Returns null when the phone did not state a position: `position_ms` absent means
     * unknown, not zero (PROTOCOL.md's "absent means unknown"), and a bar parked at 0:00
     * would be a fabricated reading.
     */
    _estimate(s) {
        const base = Number(s?.position_ms);
        if (!Number.isFinite(base))
            return null;
        const at = Number(s?.position_at);
        // A paused session's position does not move, and neither does one that forgot to
        // send `position_at` — extrapolating from an unknown origin would drift forever.
        if (!s.playing || !Number.isFinite(at))
            return base;
        const est = base + (Date.now() - at);
        const dur = Number(s.duration_ms);
        return Number.isFinite(dur) && dur > 0 ? Math.min(est, dur) : est;
    }

    _tick() {
        const s = this._current;
        if (!s || this._seeking)
            return GLib.SOURCE_CONTINUE;

        const pos = this._estimate(s);
        const dur = Number(s.duration_ms);

        this._position.text = formatMs(pos);
        if (pos !== null && Number.isFinite(dur) && dur > 0)
            this._slider.value = Math.max(0, Math.min(1, pos / dur));
        else
            this._slider.value = 0;

        return GLib.SOURCE_CONTINUE;
    }

    _syncTicker() {
        const wanted = this._open && !!this._current?.playing && this._row?.visible;
        if (wanted)
            this._startTicker();
        else
            this._stopTicker();
    }

    _startTicker() {
        if (this._tickId)
            return;
        this._tickId = GLib.timeout_add(GLib.PRIORITY_LOW, TICK_MS, () => this._tick());
    }

    _stopTicker() {
        if (this._tickId) {
            GLib.Source.remove(this._tickId);
            this._tickId = 0;
        }
    }

    // ── commands ────────────────────────────────────────────────────────────
    _commitSeek() {
        const s = this._current;
        const dur = Number(s?.duration_ms);
        if (!s || !Number.isFinite(dur) || dur <= 0)
            return;
        const ms = Math.round(this._slider.value * dur);
        // Optimistic local update: re-base the extrapolation on where the user dropped the
        // handle, so the bar stays put instead of snapping back until the phone's next
        // state packet arrives.
        s.position_ms = ms;
        s.position_at = Date.now();
        // The optimistic write above only survives until `_refresh` rebuilds `_sessions`, which it
        // does every couple of seconds — and the packet in flight still carries the pre-seek
        // position. The hold re-applies this onto each rebuild until the player catches up.
        this._hold(s.key, {position_ms: ms, position_at: s.position_at});
        this._command('seek', String(ms));
    }

    /**
     * `value` is a string because the phone's D-Bus signature is (s,s,s); ms for seek.
     *
     * Dispatched by which device the card came from. The two interfaces are close but not the same:
     * the laptop's takes no value argument at all and has a separate `DeskMediaSeek` taking an int64,
     * so a shared call would have had to lie about one of them.
     */
    async _command(action, value = '') {
        const s = this._current;
        if (s?.kind === 'laptop') {
            const ok = action === 'seek'
                ? await this._daemon?.call('DeskMediaSeek', s.key, Number(value) || 0)
                : await this._daemon?.call('DeskMediaCommand', s.key, action);
            if (action === 'toggle' && ok) {
                s.playing = !s.playing;
                this._apply();
            }
            this.refresh();
            return;
        }
        // An empty key is legal per PROTOCOL.md — it addresses whichever session is
        // playing — so a missing key is not a reason to refuse the command.
        const key = s?.key ?? '';
        const ok = await this._daemon?.call('MediaCommand', key, action, value);
        if (ok === null || ok === undefined) {
            this._note.visible = true;
            this._note.label.text =
                `orbitd did not answer MediaCommand(${action}) — this daemon build does ` +
                'not export it yet (T6), so the phone was not told.';
            return;
        }
        // Reflect the toggle immediately, then confirm on the next refresh. Waiting a
        // whole poll interval for the play icon to change feels broken even when it is not.
        if (action === 'toggle' && s) {
            s.playing = !s.playing;
            this._apply();
        }
        this.refresh();
    }
}
