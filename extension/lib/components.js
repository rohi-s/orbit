/**
 * Orbit component library — PROJECT_PLAN §5.4, task T10.
 *
 * §5.4 asks for components "written once and surfaced in five places": top bar, Quick
 * Settings, app window, notifications, desktop layer. So everything here is a real
 * reusable actor with no knowledge of the island, the menu, or D-Bus. If a component
 * needs daemon data it takes it as an argument.
 *
 * Three constraints are baked in rather than left to callers, because getting any of
 * them wrong is a bug that only shows up on *this* machine:
 *
 *  1. **60 Hz, one mode.** The panel has exactly one refresh mode (RECON §5.2), and
 *     `mDefaultPeakRefreshRate: 120.0` in dumpsys is a framework default, not a
 *     capability. Every duration below is an exact multiple of `FRAME` = 16 ms, so no
 *     animation ends mid-frame and gets rounded up by the compositor.
 *  2. **Display scale is 1.25.** Anything sized in code must be multiplied by
 *     `St.ThemeContext.get_for_stage(global.stage).scale_factor`; anything sized in CSS
 *     is scaled by St already. Mixing the two is the trap — a hardcoded pixel next to a
 *     CSS length is a component that is subtly the wrong size, which is exactly the
 *     failure the Mutter screencast note in TASKS.md describes (a 1920×40 request
 *     yielding a 2400×50 buffer).
 *  3. **Animation is a preference, not a given.** `St.Settings.get().enable_animations`
 *     is false for reduced-motion users and inside some remote sessions. Every animated
 *     path here has a defined, immediate, *identical-end-state* fallback. Degrading by
 *     not arriving at the final state would be the §3.2 sin: a silent failure.
 *
 * Colours come from the theme node wherever a theme could reasonably have an opinion,
 * because `user-theme` is enabled (§5.4) and hardcoding would look wrong under an
 * arbitrary shell theme. Only the semantic accents (charging, low, alert) are fixed,
 * and even those are CSS-overridable — see `stylesheet.css`.
 */
import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';
import St from 'gi://St';
// gjs's built-in cairo module, not a `gi://` namespace. Needed only for the line-cap
// and fill-rule enums; the drawing calls themselves hang off the context.
import Cairo from 'cairo';

/** One frame at 60 Hz, in ms. The panel has exactly one mode, so this is a constant. */
export const FRAME = 16;

/**
 * Named durations, all exact frame multiples.
 *
 * Not an arbitrary palette: a duration that is not a whole number of frames cannot be
 * displayed as written, so it lands on the next frame boundary and the *ratios* between
 * our animations drift. Naming them keeps the whole extension in one rhythm.
 */
export const DURATION = {
    TAP: FRAME * 6,      //  96 ms — press feedback, must feel instant
    MORPH: FRAME * 12,   // 192 ms — the island changing shape
    EXPAND: FRAME * 20,  // 320 ms — pill growing to show a transfer
    RING: FRAME * 40,    // 640 ms — one half-cycle of the incoming-call pulse
};

const TAU = Math.PI * 2;

/** Round a duration to whole frames; never below one frame or the ease never runs. */
function quantise(ms) {
    return Math.max(FRAME, Math.round(ms / FRAME) * FRAME);
}

/** Current integer scale factor. Read fresh: the user can change scale at runtime. */
export function scaleFactor() {
    return St.ThemeContext.get_for_stage(global.stage).scale_factor;
}

/**
 * The shared spring-ish easing helper. Everything animated in Orbit goes through here.
 *
 * `overshoot` picks EASE_OUT_BACK (the pill *arrives* with a small bounce, which is what
 * makes it read as one object morphing rather than two states swapping). Pass
 * `overshoot: false` for opacity and for anything whose value range is hard-clamped —
 * BACK deliberately overshoots the target, and an opacity of 280 silently clamps to 255,
 * which turns the bounce into a visible stall at full brightness.
 *
 * Never rejects and never throws: this is called from D-Bus callbacks, and an exception
 * escaping here lands in the Shell's main loop.
 */
export function spring(actor, props, {duration = DURATION.MORPH, overshoot = true,
    delay = 0, onComplete = null} = {}) {
    const done = () => {
        try {
            onComplete?.();
        } catch (e) {
            logError(e, 'Orbit: spring onComplete threw');
        }
    };

    // A destroyed actor is the normal case during teardown, not an error. `ease` on a
    // finalized actor throws, which would take the Shell's main loop with it.
    if (!actor || actor.is_finalized?.()) {
        done();
        return;
    }

    if (!St.Settings.get().enable_animations) {
        // Identical end state, applied now. This is the whole contract of the reduced
        // motion path: the UI must be *in the same place*, just without the journey.
        try {
            actor.set(props);
        } catch (e) {
            logError(e, 'Orbit: spring instant-apply failed');
        }
        done();
        return;
    }

    try {
        actor.ease({
            ...props,
            duration: quantise(duration),
            delay: delay ? quantise(delay) : 0,
            mode: overshoot
                ? Clutter.AnimationMode.EASE_OUT_BACK
                : Clutter.AnimationMode.EASE_OUT_QUAD,
            onComplete: done,
        });
    } catch (e) {
        logError(e, 'Orbit: spring ease failed; applying instantly');
        try {
            actor.set(props);
        } catch (_) { /* actor died between the two calls; nothing left to do */ }
        done();
    }
}

/**
 * Spring a single named GObject property, including custom ones on our own subclasses.
 *
 * `actor.ease()` only handles properties Clutter can animate implicitly; a `progress`
 * double we registered ourselves needs a PropertyTransition, which is what
 * `ease_property` builds. Used for anything cairo-drawn, where the animated value is an
 * input to `vfunc_repaint` rather than an actor property the compositor understands.
 */
export function springProperty(actor, propName, target, {duration = DURATION.MORPH,
    overshoot = false, onComplete = null} = {}) {
    const done = () => {
        try {
            onComplete?.();
        } catch (e) {
            logError(e, 'Orbit: springProperty onComplete threw');
        }
    };

    if (!actor || actor.is_finalized?.()) {
        done();
        return;
    }

    if (!St.Settings.get().enable_animations) {
        try {
            actor[propName] = target;
        } catch (e) {
            logError(e, `Orbit: springProperty instant-apply of ${propName} failed`);
        }
        done();
        return;
    }

    try {
        actor.ease_property(propName, target, {
            duration: quantise(duration),
            mode: overshoot
                ? Clutter.AnimationMode.EASE_OUT_BACK
                : Clutter.AnimationMode.EASE_OUT_QUAD,
            onComplete: done,
        });
    } catch (e) {
        logError(e, `Orbit: springProperty ${propName} failed; applying instantly`);
        try {
            actor[propName] = target;
        } catch (_) { /* nothing left to do */ }
        done();
    }
}

/** Look a colour up in CSS, falling back to an RGBA tuple. Never warns, never throws. */
function cssColor(node, name) {
    try {
        // `lookup_color`, not `get_color`: get_color logs a warning for every missing
        // property, and a user theme is entitled not to define ours.
        const [found, color] = node.lookup_color(name, false);
        return found ? color : null;
    } catch (e) {
        return null;
    }
}

/** Set a cairo source from a theme colour if we have one, else from a literal. */
function setSource(cr, color, fallback) {
    if (color)
        cr.setSourceColor(color);
    else
        cr.setSourceRGBA(...fallback);
}

// ── BatteryArc ──────────────────────────────────────────────────────────────────
//
// A real arc drawn with cairo, replacing the "87%" text stand-in that lib/island.js
// carried while this file did not exist.

/** Logical (unscaled) geometry. Multiplied by the scale factor at size time. */
const ARC_DIAMETER = 15;
const ARC_THICKNESS = 2.5;

export const BatteryArc = GObject.registerClass({
    Properties: {
        // Registered as a real property, not a plain field, so it can be the target of
        // a PropertyTransition — the level *sweeps* to its new value.
        'level': GObject.ParamSpec.double(
            'level', null, null, GObject.ParamFlags.READWRITE, 0, 100, 0),
    },
}, class BatteryArc extends St.DrawingArea {
    _init({diameter = ARC_DIAMETER, thickness = ARC_THICKNESS, ...params} = {}) {
        super._init({
            style_class: 'orbit-arc',
            y_align: Clutter.ActorAlign.CENTER,
            ...params,
        });

        this._diameter = diameter;
        this._thickness = thickness;
        this._level = 0;
        this._charging = false;
        /**
         * Whether we have ever been given a reading.
         *
         * §4.2 applied to the UI: an unmeasured value is not zero. Until the daemon
         * reports a battery we draw the empty track and no fill, which reads as "no
         * reading" rather than "flat battery".
         */
        this._known = false;

        this._trackColor = null;
        this._arcColor = null;
        this._chargeColor = null;
        this._lowColor = null;

        // Scale is read at size time and again whenever it changes. Connecting to the
        // theme context rather than caching once is what makes this survive the user
        // moving to an external display with a different scale.
        this._themeContext = St.ThemeContext.get_for_stage(global.stage);
        this._scaleChangedId = this._themeContext.connect(
            'notify::scale-factor', () => this._applyScale());

        this.connect('destroy', () => this._onDestroy());
        this.connect('notify::level', () => this.queue_repaint());

        this._applyScale();
    }

    _onDestroy() {
        // The theme context outlives every extension, so a signal left on it is a leak
        // that survives `disable()` and lives until logout.
        if (this._scaleChangedId) {
            this._themeContext.disconnect(this._scaleChangedId);
            this._scaleChangedId = 0;
        }
        this._themeContext = null;
    }

    _applyScale() {
        this._scale = this._themeContext?.scale_factor ?? 1;
        const px = Math.round(this._diameter * this._scale);
        this.set_size(px, px);
        this.queue_repaint();
    }

    vfunc_style_changed() {
        super.vfunc_style_changed();
        const node = this.get_theme_node();
        // Foreground colour is always defined, so the arc itself tracks the theme.
        // The accents are semantic and only overridable.
        this._arcColor = cssColor(node, '-orbit-arc-color') ?? node.get_foreground_color();
        this._trackColor = cssColor(node, '-orbit-arc-track-color');
        this._chargeColor = cssColor(node, '-orbit-arc-charge-color');
        this._lowColor = cssColor(node, '-orbit-arc-low-color');
        this.queue_repaint();
    }

    vfunc_repaint() {
        const cr = this.get_context();
        try {
            // Surface size, not the logical constant: St has already applied the
            // resource scale to the surface and set its device scale, so these numbers
            // are the correct user-space units to draw in. Using `this._diameter` here
            // instead would draw a 15px arc into a 19px surface on a 1.25 display.
            const [width, height] = this.get_surface_size();
            const thickness = Math.max(1, this._thickness * this._scale);
            const radius = Math.min(width, height) / 2 - thickness / 2;
            if (radius <= 0)
                return;

            const cx = width / 2;
            const cy = height / 2;

            cr.setLineWidth(thickness);
            cr.setLineCap(Cairo.LineCap.ROUND);

            // Track. Always drawn, so the component has a shape even with no reading.
            setSource(cr, this._trackColor, [1, 1, 1, 0.20]);
            cr.arc(cx, cy, radius, 0, TAU);
            cr.stroke();

            const frac = this._known
                ? Math.max(0, Math.min(1, this._level / 100))
                : 0;

            if (frac > 0) {
                if (this._charging)
                    setSource(cr, this._chargeColor, [0.35, 0.78, 0.31, 1]);
                else if (this._level <= 20)
                    setSource(cr, this._lowColor, [1, 0.48, 0.45, 1]);
                else
                    setSource(cr, this._arcColor, [1, 1, 1, 0.9]);

                // Start at 12 o'clock and sweep clockwise: the only orientation that
                // reads as "filling up" without a legend.
                const start = -TAU / 4;
                cr.arc(cx, cy, radius, start, start + TAU * frac);
                cr.stroke();
            }

            if (this._charging)
                this._paintBolt(cr, cx, cy, radius - thickness);
        } catch (e) {
            logError(e, 'Orbit: BatteryArc repaint failed');
        } finally {
            // Not optional. A leaked cairo context shows up as a GJS warning per frame
            // and holds the surface alive.
            cr.$dispose();
        }
    }

    /** A bolt glyph inside the ring. Path is in unit coords, then scaled — no pixels. */
    _paintBolt(cr, cx, cy, inner) {
        if (inner <= 2)
            return;
        const s = inner * 1.5;   // fits a 0..1 path inside the inner circle
        const x = cx - s / 2;
        const y = cy - s / 2;
        const P = [
            [0.58, 0.02], [0.26, 0.56], [0.46, 0.56],
            [0.40, 0.98], [0.74, 0.42], [0.52, 0.42],
        ];
        cr.newPath();
        cr.moveTo(x + P[0][0] * s, y + P[0][1] * s);
        for (let i = 1; i < P.length; i++)
            cr.lineTo(x + P[i][0] * s, y + P[i][1] * s);
        cr.closePath();
        setSource(cr, this._chargeColor, [0.35, 0.78, 0.31, 1]);
        cr.fill();
    }

    /**
     * `level` 0-100 or null for "no reading". `charging` may be null for unknown, which
     * is treated as not charging for drawing but reported honestly by `charging`.
     */
    setBattery(level, charging = false, {animate = true} = {}) {
        const next = level === null || level === undefined ? null : Math.round(level);
        this._charging = !!charging;

        if (next === null) {
            this._known = false;
            this._level = 0;
            this.queue_repaint();
            return;
        }

        const first = !this._known;
        this._known = true;

        if (first || !animate) {
            // No sweep from zero on the first reading: that animation would look like
            // the battery charging from empty, which is a lie.
            this.level = next;
            this.queue_repaint();
            return;
        }
        springProperty(this, 'level', next, {duration: DURATION.MORPH});
    }

    get charging() {
        return this._charging;
    }

    get level() {
        return this._level;
    }

    set level(value) {
        if (this._level === value)
            return;
        this._level = value;
        this.notify('level');
    }
});

// ── ProgressPill ────────────────────────────────────────────────────────────────

const PILL_WIDTH = 96;    // logical px, the collapsed-but-visible width
const PILL_HEIGHT = 14;

/** The drawn part of ProgressPill. Separate actor so the label can sit on top of it. */
const PillBar = GObject.registerClass({
    Properties: {
        'progress': GObject.ParamSpec.double(
            'progress', null, null, GObject.ParamFlags.READWRITE, 0, 1, 0),
    },
}, class PillBar extends St.DrawingArea {
    _init(params = {}) {
        super._init({style_class: 'orbit-pill-bar', ...params});
        this._progress = 0;
        this._indeterminate = false;
        this._trackColor = null;
        this._fillColor = null;
        this.connect('notify::progress', () => this.queue_repaint());
    }

    vfunc_style_changed() {
        super.vfunc_style_changed();
        const node = this.get_theme_node();
        this._trackColor = cssColor(node, '-orbit-pill-track-color');
        this._fillColor = cssColor(node, '-orbit-pill-fill-color')
            ?? node.get_foreground_color();
        this.queue_repaint();
    }

    /** No `size` known yet → draw the track only, never a guessed fill (§4.2). */
    setIndeterminate(indeterminate) {
        this._indeterminate = indeterminate;
        this.queue_repaint();
    }

    get progress() {
        return this._progress;
    }

    set progress(value) {
        if (this._progress === value)
            return;
        this._progress = value;
        this.notify('progress');
    }

    vfunc_repaint() {
        const cr = this.get_context();
        try {
            const [width, height] = this.get_surface_size();
            if (width <= 0 || height <= 0)
                return;
            const r = height / 2;

            const rounded = (x1, x2) => {
                if (x2 - x1 < height) {
                    // Too short for two full caps; a circle is the honest shape.
                    cr.arc((x1 + x2) / 2, r, Math.max(0.5, (x2 - x1) / 2), 0, TAU);
                    return;
                }
                cr.newPath();
                cr.arc(x1 + r, r, r, TAU / 4, TAU * 3 / 4);
                cr.arc(x2 - r, r, r, TAU * 3 / 4, TAU / 4);
                cr.closePath();
            };

            setSource(cr, this._trackColor, [1, 1, 1, 0.16]);
            rounded(0, width);
            cr.fill();

            if (this._indeterminate)
                return;

            const filled = width * Math.max(0, Math.min(1, this._progress));
            if (filled > 0) {
                setSource(cr, this._fillColor, [0.35, 0.65, 1, 1]);
                rounded(0, filled);
                cr.fill();
            }
        } catch (e) {
            logError(e, 'Orbit: PillBar repaint failed');
        } finally {
            cr.$dispose();
        }
    }
});

/**
 * A morphing pill for file transfers: a track that fills 0→100% with a label over it,
 * and a completion state it morphs *into* rather than being replaced by.
 *
 * The morph matters for T12: a transfer that finishes by swapping one widget for another
 * reads as two events. Keeping one actor and changing its shape reads as one thing
 * finishing, which is the entire point of the Dynamic Island language (§5.4).
 */
export const ProgressPill = GObject.registerClass(
class ProgressPill extends St.BoxLayout {
    _init({width = PILL_WIDTH, height = PILL_HEIGHT, ...params} = {}) {
        super._init({
            style_class: 'orbit-pill',
            orientation: Clutter.Orientation.HORIZONTAL,
            y_align: Clutter.ActorAlign.CENTER,
            ...params,
        });

        this._baseWidth = width;
        this._baseHeight = height;
        this._complete = false;

        this._icon = new St.Icon({
            style_class: 'orbit-pill-icon',
            y_align: Clutter.ActorAlign.CENTER,
            visible: false,
        });

        // BinLayout, so the label floats over the bar instead of stealing width from it.
        this._stack = new St.Widget({
            layout_manager: new Clutter.BinLayout(),
            x_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });
        this._bar = new PillBar({x_expand: true, y_expand: true});
        this._label = new St.Label({
            style_class: 'orbit-pill-label',
            x_align: Clutter.ActorAlign.CENTER,
            y_align: Clutter.ActorAlign.CENTER,
        });
        this._label.clutter_text.ellipsize = Pango.EllipsizeMode.END;

        this._stack.add_child(this._bar);
        this._stack.add_child(this._label);
        this.add_child(this._icon);
        this.add_child(this._stack);

        this._themeContext = St.ThemeContext.get_for_stage(global.stage);
        this._scaleChangedId = this._themeContext.connect(
            'notify::scale-factor', () => this._applyScale());
        this.connect('destroy', () => this._onDestroy());
        this._applyScale();
    }

    _onDestroy() {
        if (this._scaleChangedId) {
            this._themeContext.disconnect(this._scaleChangedId);
            this._scaleChangedId = 0;
        }
        this._themeContext = null;
    }

    _applyScale() {
        const sf = this._themeContext?.scale_factor ?? 1;
        this._stack.set_width(Math.round(this._baseWidth * sf));
        this._bar.set_height(Math.round(this._baseHeight * sf));
        this._icon.icon_size = Math.round(this._baseHeight * sf);
    }

    /** `fraction` 0..1, or null when the total size is not yet known. */
    setProgress(fraction, text = null) {
        if (this._complete)
            this._reopen();

        if (fraction === null || fraction === undefined) {
            this._bar.setIndeterminate(true);
        } else {
            this._bar.setIndeterminate(false);
            springProperty(this._bar, 'progress',
                Math.max(0, Math.min(1, fraction)), {duration: DURATION.MORPH});
        }
        if (text !== null)
            this._label.text = text;
    }

    /**
     * Morph to a finished state: the bar fills, then the pill contracts around an icon.
     * `iconGicon` is optional — a real thumbnail when we have one (T12's
     * transfer→thumbnail morph), a symbolic tick when we do not.
     */
    setComplete(text, iconGicon = null) {
        this._complete = true;
        this._bar.setIndeterminate(false);
        this._label.text = text;

        this._icon.visible = true;
        if (iconGicon)
            this._icon.gicon = iconGicon;
        else
            this._icon.icon_name = 'object-select-symbolic';
        this._icon.set_pivot_point(0.5, 0.5);

        // Fill to full first, then pop the icon in. With animations off both land
        // immediately, in the same end state.
        springProperty(this._bar, 'progress', 1, {
            duration: DURATION.TAP,
            onComplete: () => {
                this._icon.set_scale(0.4, 0.4);
                spring(this._icon, {scale_x: 1, scale_y: 1}, {duration: DURATION.MORPH});
            },
        });
    }

    _reopen() {
        this._complete = false;
        this._icon.visible = false;
        this._bar.progress = 0;
    }

    setLabel(text) {
        this._label.text = text;
    }
});

// ── IconStack ───────────────────────────────────────────────────────────────────

const STACK_ICON = 16;      // logical px
const STACK_OVERLAP = 0.42; // fraction of an icon hidden behind the next one

/**
 * Overlapping app icons, for grouped notifications.
 *
 * FixedLayout with hand-computed positions, not a BoxLayout with negative spacing: St
 * clamps `spacing` at zero, so the "obvious" version silently renders as a plain row.
 */
export const IconStack = GObject.registerClass(
class IconStack extends St.Widget {
    _init({iconSize = STACK_ICON, max = 3, ...params} = {}) {
        super._init({
            style_class: 'orbit-icon-stack',
            layout_manager: new Clutter.FixedLayout(),
            y_align: Clutter.ActorAlign.CENTER,
            ...params,
        });
        this._iconSize = iconSize;
        this._max = max;
        this._icons = [];

        this._themeContext = St.ThemeContext.get_for_stage(global.stage);
        this._scaleChangedId = this._themeContext.connect(
            'notify::scale-factor', () => this._relayout());
        this.connect('destroy', () => this._onDestroy());
    }

    _onDestroy() {
        if (this._scaleChangedId) {
            this._themeContext.disconnect(this._scaleChangedId);
            this._scaleChangedId = 0;
        }
        this._themeContext = null;
    }

    get _px() {
        return Math.round(this._iconSize * (this._themeContext?.scale_factor ?? 1));
    }

    get _step() {
        return Math.round(this._px * (1 - STACK_OVERLAP));
    }

    /**
     * `gicons` — newest first. Anything past `max` is dropped from the *stack graphic*
     * only; the count badge and the list itself still show everything. Dropping icons
     * from a decorative stack is not the "never hide" rule (§6/T8) being broken, because
     * no notification becomes unreachable.
     */
    setIcons(gicons) {
        this.destroy_all_children();
        this._icons = [];

        const list = (gicons ?? []).filter(g => !!g).slice(0, this._max);
        // Painted back-to-front so the newest ends up on top.
        for (let i = list.length - 1; i >= 0; i--) {
            const icon = new St.Icon({
                gicon: list[i],
                style_class: 'orbit-icon-stack-item',
            });
            this.add_child(icon);
            this._icons[i] = icon;
        }
        this._relayout();
    }

    _relayout() {
        const px = this._px;
        const step = this._step;
        for (let i = 0; i < this._icons.length; i++) {
            const icon = this._icons[i];
            if (!icon)
                continue;
            icon.icon_size = this._iconSize;
            icon.set_size(px, px);
            icon.set_position(i * step, 0);
        }
        this.queue_relayout();
    }

    vfunc_get_preferred_width() {
        const n = this._icons.length;
        const w = n === 0 ? 0 : this._px + (n - 1) * this._step;
        return [w, w];
    }

    vfunc_get_preferred_height() {
        const h = this._icons.length === 0 ? 0 : this._px;
        return [h, h];
    }
});

// ── shared helpers ──────────────────────────────────────────────────────────────

/**
 * Decode a base64 PNG from the wire into something St can display.
 *
 * Both `notification.icon_png_b64` and `media.art_png_b64` arrive this way
 * (PROTOCOL.md). Returns null on anything unexpected — a malformed icon must cost us a
 * missing image, never an exception in a menu rebuild.
 */
export function giconFromBase64Png(b64) {
    if (!b64 || typeof b64 !== 'string')
        return null;
    try {
        const bytes = GLib.base64_decode(b64);
        if (!bytes || bytes.length === 0)
            return null;
        return Gio.BytesIcon.new(GLib.Bytes.new(bytes));
    } catch (e) {
        log('Orbit: could not decode a base64 PNG; showing no icon');
        return null;
    }
}

/**
 * "3 min ago" from a Unix timestamp.
 *
 * Accepts seconds or milliseconds, because the two halves of the system genuinely use
 * both: PROTOCOL.md fixes wire times at milliseconds, while the daemon's clipboard
 * `Entry.at` is Unix *seconds*. Sniffing the magnitude is uglier than two functions but
 * it cannot be called with the wrong one, which is the failure that actually happens.
 */
export function formatRelative(stamp) {
    if (stamp === null || stamp === undefined || !isFinite(stamp))
        return 'unknown time';
    // 1e11 seconds is the year 5138; 1e11 ms is 1973. Anything above is milliseconds.
    const secs = stamp > 1e11 ? stamp / 1000 : stamp;
    const delta = Math.floor(Date.now() / 1000 - secs);

    if (delta < 0)
        return 'just now';          // clock skew between phone and laptop; not an error
    if (delta < 45)
        return 'just now';
    if (delta < 90)
        return '1 min ago';
    if (delta < 3600)
        return `${Math.round(delta / 60)} min ago`;
    if (delta < 7200)
        return '1 hour ago';
    if (delta < 86400)
        return `${Math.round(delta / 3600)} hours ago`;
    if (delta < 172800)
        return 'yesterday';
    if (delta < 604800)
        return `${Math.round(delta / 86400)} days ago`;
    return GLib.DateTime.new_from_unix_local(Math.floor(secs)).format('%e %b');
}

/** mm:ss for a millisecond duration. Returns "--:--" for unknown, never "00:00". */
export function formatMs(ms) {
    if (ms === null || ms === undefined || !isFinite(ms) || ms < 0)
        return '--:--';
    const total = Math.floor(ms / 1000);
    const m = Math.floor(total / 60);
    const s = total % 60;
    return `${m}:${s.toString().padStart(2, '0')}`;
}

/** Human bytes. Used by the transfer pill and the cost view. */
export function formatBytes(n) {
    if (n === null || n === undefined || !isFinite(n))
        return '—';
    const units = ['B', 'KiB', 'MiB', 'GiB'];
    let v = n;
    let i = 0;
    while (v >= 1024 && i < units.length - 1) {
        v /= 1024;
        i++;
    }
    return `${i === 0 ? v : v.toFixed(1)} ${units[i]}`;
}

/**
 * Collapse text to one display line.
 *
 * Ellipsizing in Pango alone is not enough: a 64 KiB clipboard entry (the daemon's
 * `MAX_ENTRY_BYTES`) makes Pango lay out 64 KiB before deciding to show 40 characters,
 * and it does that on the Shell's main thread every time the menu opens. Cutting the
 * string first is the difference between an instant menu and a visible stall.
 */
export function oneLine(text, max = 120) {
    if (!text)
        return '';
    // Newlines and tabs would otherwise render as boxes or blow up the row height.
    const flat = text.slice(0, max * 4).replace(/\s+/g, ' ').trim();
    return flat.length > max ? `${flat.slice(0, max - 1)}…` : flat;
}

/**
 * Attach tap and long-press handlers to a reactive actor.
 *
 * `Clutter.LongPressGesture` is the GNOME 50 way — Shell's own AppIcon does exactly this
 * (ui/appDisplay.js). Hand-rolling it with button-press plus a timer fights St.Button's
 * internal ClickGesture and misfires on touch. Returns a teardown function; call it in
 * `disable()` or the gesture keeps the actor alive.
 */
export function addTapAndLongPress(actor, {onTap, onLongPress}) {
    const gesture = new Clutter.LongPressGesture();
    const id = gesture.connect('recognize', () => {
        try {
            onLongPress?.();
        } catch (e) {
            logError(e, 'Orbit: long-press handler threw');
        }
    });
    actor.add_action(gesture);

    let clickedId = 0;
    if (onTap && actor.connect) {
        clickedId = actor.connect('clicked', () => {
            try {
                onTap();
            } catch (e) {
                logError(e, 'Orbit: tap handler threw');
            }
        });
    }

    return () => {
        if (id)
            gesture.disconnect(id);
        if (clickedId)
            actor.disconnect(clickedId);
        actor.remove_action(gesture);
    };
}
