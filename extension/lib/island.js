/**
 * The Dynamic Island indicator — PROJECT_PLAN §5.4, tasks T10 and T12.
 *
 * This is the signature component and the visual language for everything else, so a few
 * constraints are baked in here rather than left to callers:
 *
 * * **60 fps ceiling.** The phone panel has exactly one mode, 60 Hz. Every duration comes
 *   from `components.js`'s `DURATION`, all exact multiples of 16 ms.
 * * **Spring-ish easing, not linear.** The pill *morphs* between states; it never pops.
 *   All easing goes through `spring()` so the reduced-motion path is one code path.
 * * **No colour assumptions.** `user-theme` is enabled, and the phone panel is LCD/sRGB
 *   with no HDR, so nothing here relies on true blacks or a specific palette.
 * * **Animations off ⇒ static, not absent.** Each T12 state has a still form that is
 *   still legible: the charger flash becomes a charging arc, the call ring becomes a
 *   solid ring, the transfer pill becomes a filled bar. §3.2 in miniature — degrade, but
 *   never silently.
 *
 * Layout note that matters: `PanelMenu.Button` (really `PanelMenu.ButtonBox`) allocates
 * **only its first child**. Adding the ring as a second child of `this` would leave it
 * unallocated and invisible. Hence one root `St.Widget` with a `BinLayout` holding the
 * ring behind the row.
 *
 * Known-hostile neighbours (§5.4): `blur-my-shell` patches panel actors and inserts blur
 * behind them, `just-perfection` can hide panel elements outright, and `desktop-cube`
 * reparents workspace actors. If this indicator misbehaves visually, check those three
 * before suspecting this file.
 */
import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import St from 'gi://St';

import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';

import {
    BatteryArc, DURATION, ProgressPill, formatBytes, oneLine, spring,
} from './components.js';

export const State = {
    NO_DAEMON: 'no-daemon',
    DISCONNECTED: 'disconnected',
    CONNECTED: 'connected',
    BUSY: 'busy',
};

/**
 * How long a transient label (charger flash, transfer done) holds the pill.
 *
 * Was eight morphs, 1536 ms. Raised on the user's report that "the charging text or any activity text
 * being shown is shown for a small time". 1536 ms is long enough to *notice* a change and not long enough
 * to *read* one when it appears in peripheral vision — which is where a top-bar pill lives. Fourteen
 * morphs is 2688 ms, still an exact frame multiple, and roughly the dwell a glance-and-return needs.
 *
 * Deliberately not longer: the pill is a status surface that has to get out of the way, and a transient
 * label that outstays the event it describes starts lying about the present.
 */
const FLASH_MS = DURATION.MORPH * 14;  // 2688 ms — fourteen morphs, still a frame multiple
/**
 * How long the completed-transfer thumbnail stays before the pill collapses.
 *
 * Scaled with [FLASH_MS] for the same reason, and kept longer than it because this one has something to
 * look *at* rather than only something to read.
 */
const DONE_MS = DURATION.MORPH * 18;   // 3456 ms

export const Island = GObject.registerClass(
class Island extends PanelMenu.Button {
    _init() {
        // `true` = don't take keyboard focus by default; the pill is a status surface.
        super._init(0.5, 'Orbit', false);

        this._state = State.NO_DAEMON;
        this._baseText = 'Orbit';
        this._flashId = 0;
        this._doneId = 0;
        this._callActive = false;
        /**
         * Whether the T12 flourishes are wanted (`island-effects`). Distinct from
         * `St.Settings.enable_animations`, which always wins: this switch turns off the
         * *animation* while keeping every state visible statically. Turning off the
         * information as well would be the §3.2 failure — a user who disables an
         * animation has not asked to stop being told about incoming calls.
         */
        this._effects = true;
        /**
         * Last *known* charging state, tri-state on purpose. `null` means "never had a
         * reading", and the charger animation must not fire on the first reading — a
         * flash on Shell startup because the phone happens to be plugged in is noise,
         * not an event. Only a genuine false→true transition counts.
         */
        this._charging = null;

        // One root with a BinLayout: the ring paints behind the row and contributes no
        // width, so the pill's size is still driven by its contents.
        this._root = new St.Widget({
            layout_manager: new Clutter.BinLayout(),
            y_expand: true,
            y_align: Clutter.ActorAlign.FILL,
        });

        this._ring = new St.Widget({
            style_class: 'orbit-ring',
            x_expand: true,
            y_expand: true,
            visible: false,
            opacity: 0,
        });
        // Scale from the centre; the default pivot at (0,0) would make the ring grow out
        // of the top-left corner of the pill. Set with the method, not a `pivot_point`
        // constructor property: Clutter 18 dropped `Clutter.Point` (it is Graphene.Point
        // now), so `new Clutter.Point(...)` throws "not a constructor" at load time and
        // takes the whole extension with it.
        this._ring.set_pivot_point(0.5, 0.5);

        // A single row that grows and shrinks. Keeping one container and animating its
        // children is what makes this morph instead of rebuilding.
        this._box = new St.BoxLayout({
            style_class: 'orbit-island',
            y_align: Clutter.ActorAlign.CENTER,
            orientation: Clutter.Orientation.HORIZONTAL,
        });

        this._dot = new St.Widget({
            style_class: 'orbit-dot',
            y_align: Clutter.ActorAlign.CENTER,
        });
        this._dot.set_pivot_point(0.5, 0.5);   // pulses from its centre

        this._label = new St.Label({
            text: 'Orbit',
            style_class: 'orbit-label',
            y_align: Clutter.ActorAlign.CENTER,
        });
        this._label.clutter_text.ellipsize = 0; // never chop our own text

        // The two halves of the connected label. Both start null; see `_composedText`.
        this._peerName = null;
        this._nowPlaying = null;

        // The real arc, from the component library. This replaces the "87%" text
        // stand-in this file carried until T10 landed.
        this._arc = new BatteryArc({visible: false});

        // Transfer pill. Hidden until there is a transfer, because an empty progress bar
        // in the panel is a permanent lie about state.
        this._pill = new ProgressPill({
            visible: false,
            opacity: 0,
        });
        // Pivot on the left edge: the pill grows *rightwards* out of the pill body rather
        // than expanding in both directions and shoving the label sideways.
        this._pill.set_pivot_point(0, 0.5);

        this._box.add_child(this._dot);
        this._box.add_child(this._label);
        this._box.add_child(this._arc);
        this._box.add_child(this._pill);

        this._root.add_child(this._ring);
        this._root.add_child(this._box);
        this.add_child(this._root);

        this.connect('destroy', () => this._onDestroy());

        this.setState(State.NO_DAEMON);
    }

    _onDestroy() {
        // Timers first: a timeout that fires after the actors are gone throws into the
        // main loop, and the Shell keeps running long after we are disabled.
        this._clearFlash();
        this._clearDone();
        this._stopRing();
    }

    /** Whether the desktop wants animation at all. */
    get _animate() {
        return St.Settings.get().enable_animations;
    }

    /** Called from the `island-effects` GSettings watcher. */
    setEffects(enabled) {
        this._effects = !!enabled;
        if (!this._effects && this._callActive) {
            // Drop straight to the static ring rather than leaving a half-finished
            // transition parked at whatever opacity it happened to reach.
            this._stopRing();
            this._ring.visible = true;
            this._ring.opacity = 255;
        } else if (this._effects && this._callActive) {
            this._startRing();
        }
    }

    /** spring(), but a no-op animation when the user has turned flourishes off. */
    _fx(actor, props, opts = {}) {
        if (!this._effects) {
            try {
                actor.set(props);
            } catch (e) {
                logError(e, 'Orbit: island effect instant-apply failed');
            }
            opts.onComplete?.();
            return;
        }
        spring(actor, props, opts);
    }

    _clearFlash() {
        if (this._flashId) {
            GLib.Source.remove(this._flashId);
            this._flashId = 0;
        }
    }

    _clearDone() {
        if (this._doneId) {
            GLib.Source.remove(this._doneId);
            this._doneId = 0;
        }
    }

    setState(state, detail = null) {
        this._state = state;

        for (const s of Object.values(State))
            this._box.remove_style_class_name(`orbit-${s}`);
        this._box.add_style_class_name(`orbit-${state}`);

        let text;
        switch (state) {
        case State.NO_DAEMON:
            text = 'Orbit off';
            break;
        case State.DISCONNECTED:
            text = 'No device';
            break;
        case State.CONNECTED:
            // The peer name is remembered rather than used directly, because the media line
            // outranks it while something is playing and the poll must not undo that. See
            // `setNowPlaying`.
            this._peerName = detail ?? null;
            text = this._composedText();
            break;
        case State.BUSY:
            text = detail ?? 'Working…';
            break;
        }
        this._baseText = text;

        // A flash owns the label until it expires. Without this the 10-second poll
        // stomps the charger message half a second after it appears.
        if (!this._flashId)
            this._morphLabel(text);
    }

    /**
     * What the capsule says while connected: what is playing if anything is, else who is paired.
     *
     * Media wins because it is the thing that changes — a peer name is the same string all day, and a
     * panel item that never changes is one you stop reading.
     */
    _composedText() {
        return this._nowPlaying ?? this._peerName ?? 'Connected';
    }

    /**
     * The media line, or null when nothing is playing.
     *
     * Held apart from the state for a reason found by looking at the call order: the 10-second poll
     * calls `setState` *before* it refreshes media, so a single shared field would have the poll
     * blanking the title every cycle and the media refresh putting it back — a capsule that flickered
     * between two texts on a timer.
     *
     * Only takes effect while connected and while no flash owns the label, which is the same rule
     * `setState` follows and for the same reason: a transient message must not be stomped half a
     * second after it appears.
     */
    setNowPlaying(text) {
        const next = text || null;
        if (next === this._nowPlaying)
            return;
        this._nowPlaying = next;
        if (this._state !== State.CONNECTED)
            return;
        this._baseText = this._composedText();
        if (!this._flashId)
            this._morphLabel(this._baseText);
    }

    /**
     * Cross-fade the label rather than swapping text, so a state change reads as one
     * object changing shape instead of two separate things.
     */
    _morphLabel(text) {
        if (this._label.text === text)
            return;

        // opacity is hard-clamped at 255, so no overshoot here — see spring()'s note.
        spring(this._label, {opacity: 0}, {
            duration: DURATION.MORPH / 2,
            overshoot: false,
            onComplete: () => {
                this._label.text = text;
                spring(this._label, {opacity: 255}, {
                    duration: DURATION.MORPH / 2,
                    overshoot: false,
                });
            },
        });
    }

    /** Show `text` for a moment, then fall back to whatever the state says. */
    _flash(text, ms = FLASH_MS) {
        this._clearFlash();
        this._morphLabel(text);
        this._flashId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            this._flashId = 0;
            this._morphLabel(this._baseText);
            return GLib.SOURCE_REMOVE;
        });
    }

    // ── battery ─────────────────────────────────────────────────────────────
    /**
     * `level` 0-100 or null to hide. `charging` may be null for "unknown", which is not
     * the same as false and must not trigger the charger animation.
     */
    setBattery(level, charging = false) {
        if (level === null || level === undefined) {
            this._arc.visible = false;
            this._arc.setBattery(null);
            // Deliberately *not* resetting `_charging`: a dropped reading is not the
            // charger being unplugged, and treating it as one would fire a spurious
            // animation the moment the reading comes back.
            return;
        }

        const was = this._charging;
        const now = charging === null || charging === undefined ? was : !!charging;

        this._arc.visible = true;
        this._arc.setBattery(level, now === true);

        this._box.remove_style_class_name('orbit-battery-low');
        if (level <= 20 && now !== true)
            this._box.add_style_class_name('orbit-battery-low');

        // T12: charger connected. Fires only on a real false→true edge.
        if (was === false && now === true)
            this._chargerConnected(level);
        else if (was === true && now === false)
            // Full duration, not half. Unplugging used to get `FLASH_MS / 2` — 768 ms before this change,
            // which was the shortest message the pill could show and the one most likely to be missed
            // entirely. There is no reason it deserves less time than plugging in: both are the same kind
            // of fact about the same cable, and the asymmetry only made the pair feel unreliable.
            this._flash(`${Math.round(level)}% · unplugged`);

        this._charging = now ?? null;
    }

    /**
     * Charger-connected animation (T12).
     *
     * The arc pops once and the label announces the level. With animations off the arc
     * simply switches to its charging colour and the label still flashes — the *event is
     * still reported*, which is the part that matters (§3.2).
     */
    _chargerConnected(level) {
        this._flash(`Charging · ${Math.round(level)}%`);
        this.pulse();

        this._arc.set_pivot_point(0.5, 0.5);
        this._fx(this._arc, {scale_x: 1.35, scale_y: 1.35}, {
            duration: DURATION.TAP,
            overshoot: false,
            onComplete: () => this._fx(this._arc, {scale_x: 1, scale_y: 1}, {
                duration: DURATION.MORPH,
            }),
        });
    }

    // ── incoming call (T12) ─────────────────────────────────────────────────
    /**
     * A pulsing ring around the pill, driven by a notification the daemon classed as
     * `call`. Idempotent: the poll loop calls this with the same value repeatedly and
     * restarting the pulse every 10 seconds would visibly stutter.
     */
    setCall(active, who = null) {
        if (active === this._callActive) {
            if (active && who)
                this._baseText = `Call · ${oneLine(who, 24)}`;
            return;
        }
        this._callActive = active;

        if (!active) {
            this._stopRing();
            this._box.remove_style_class_name('orbit-calling');
            this._morphLabel(this._baseText);
            return;
        }

        this._box.add_style_class_name('orbit-calling');
        this._baseText = who ? `Call · ${oneLine(who, 24)}` : 'Incoming call';
        this._morphLabel(this._baseText);
        this._startRing();
    }

    _startRing() {
        this._ring.visible = true;

        if (!this._animate || !this._effects) {
            // Static fallback: a solid ring. Not "no indication" — a call is exactly the
            // event that must never be dropped for a display preference.
            this._ring.opacity = 255;
            this._ring.set_scale(1, 1);
            return;
        }

        this._ring.opacity = 60;
        this._ring.set_scale(1, 1);
        // repeatCount -1 with autoReverse is one Clutter transition that breathes
        // forever, rather than a GLib timer re-arming a new ease every 640 ms. Stopped
        // by removing the transitions in _stopRing().
        this._ring.ease({
            opacity: 255,
            scale_x: 1.12,
            scale_y: 1.12,
            duration: DURATION.RING,
            mode: Clutter.AnimationMode.EASE_IN_OUT_SINE,
            repeatCount: -1,
            autoReverse: true,
        });
    }

    _stopRing() {
        this._ring.remove_transition('opacity');
        this._ring.remove_transition('scale-x');
        this._ring.remove_transition('scale-y');
        this._ring.set_scale(1, 1);
        this._ring.opacity = 0;
        this._ring.visible = false;
    }

    // ── file transfer (T12) ─────────────────────────────────────────────────
    /**
     * Transfer → thumbnail morph.
     *
     * `t` is null for "nothing in flight", otherwise
     * `{name, received, size, done, thumbnail}` where `size` may be null (the offer did
     * not state one) and `thumbnail` is an optional Gio.Icon. A null `size` renders as an
     * indeterminate pill rather than a fabricated percentage — §4.2 again.
     */
    setTransfer(t) {
        if (!t) {
            this._hidePill();
            return;
        }

        this._showPill();

        const size = Number.isFinite(t.size) && t.size > 0 ? t.size : null;
        const received = Number.isFinite(t.received) ? t.received : 0;
        const name = oneLine(t.name ?? 'file', 18);

        if (t.done) {
            this._clearDone();
            this._pill.setComplete(name, t.thumbnail ?? null);
            this.pulse();
            // Collapse after a beat. Leaving a finished transfer in the panel forever
            // turns the indicator into a log.
            this._doneId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, DONE_MS, () => {
                this._doneId = 0;
                this._hidePill();
                return GLib.SOURCE_REMOVE;
            });
            return;
        }

        this._clearDone();
        if (size === null)
            this._pill.setProgress(null, `${name} · ${formatBytes(received)}`);
        else
            this._pill.setProgress(received / size, `${name} · ${Math.round(100 * received / size)}%`);
    }

    _showPill() {
        if (this._pill.visible && this._pill.opacity === 255)
            return;
        this._pill.visible = true;
        this._pill.set_scale(0.6, 1);
        this._fx(this._pill, {opacity: 255, scale_x: 1, scale_y: 1}, {
            duration: DURATION.EXPAND,
        });
    }

    _hidePill() {
        if (!this._pill.visible)
            return;
        this._fx(this._pill, {opacity: 0, scale_x: 0.6}, {
            duration: DURATION.MORPH,
            overshoot: false,
            onComplete: () => {
                this._pill.visible = false;
                this._pill.set_scale(1, 1);
            },
        });
    }

    // ── attention ───────────────────────────────────────────────────────────
    /** Brief attention pulse. Used for a completed transfer or an arriving notification. */
    pulse() {
        this._fx(this._dot, {scale_x: 1.6, scale_y: 1.6}, {
            duration: DURATION.MORPH / 2,
            overshoot: false,
            onComplete: () => this._fx(this._dot, {scale_x: 1, scale_y: 1}, {
                duration: DURATION.MORPH,
            }),
        });
    }
});
