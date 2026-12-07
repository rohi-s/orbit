/**
 * Notification surface — tasks T7 and T8, Shell side.
 *
 * The daemon owns everything real: the phone's `NotificationListenerService` feeds
 * `orbitd`, which stores, groups and *classifies*. This file only draws what
 * `Notifications()` returns and sends the four documented actions back.
 *
 * Daemon interface used (see lib/daemon.js for the introspection XML — a method missing
 * from that XML fails at call time with a confusing error):
 *
 *   Notifications() → s                                  JSON array
 *   NotificationAction(s key, s action, s value) → b      action ∈ dismiss|activate|action|reply
 *
 * Element shape follows PROTOCOL.md's `notification` / `op:"post"` body, plus the
 * laptop-assigned `class` field which never appears on the wire:
 *   { key, package, app_name, title, text, sub_text, when (Unix ms), ongoing,
 *     clearable, android_category, android_importance, group, icon_png_b64,
 *     actions: [{index, title, is_reply}], class }
 *
 * ─────────────────────────────────────────────────────────────────────────────────
 * THE RULE, from PROJECT_PLAN §6 / PROTOCOL.md's categorisation note:
 * **collect and label first, demote only, never hide.**
 *
 * There is deliberately no filtering anywhere in this file. `class` affects *ordering*
 * and *opacity* and nothing else. Every notification the daemon returns gets a row, and
 * every row keeps its dismiss button and its actions. A wrongly classified notification
 * must still be reachable, so "quiet" here means "further down and dimmer", never
 * "absent". Any future change that drops an element from `this._all` breaks the rule.
 * ─────────────────────────────────────────────────────────────────────────────────
 */
import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import St from 'gi://St';

import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

import {IconStack, formatRelative, giconFromBase64Png, oneLine} from './components.js';

/**
 * How long the island's call ring is allowed to pulse for one call notification.
 *
 * The ring used to run for exactly as long as a `call`-classed notification stayed in the list,
 * which sounds right and is not: it assumes the phone always tells us the call ended. Reported
 * 2026-08-24 — *"the gnome top bar capsule still show calling one, but the call was cut long
 * ago"*. A dropped removal, a missed reconnect, or a notification the phone simply never
 * retracts leaves the pill pulsing indefinitely.
 *
 * So the ring gets a lifetime of its own. A real incoming call rings for something like 30-45
 * seconds; 90 gives that comfortable margin and still bounds the failure. The pulse is what is
 * capped, **not the notification** — it stays in the list, reachable, exactly as the project's
 * "demote but never hide" rule requires. What stops is only the animation demanding attention
 * for something that is no longer happening.
 *
 * This is a desktop-side bound on an unreliable input, not a fix for the phone half. If calls
 * routinely fail to retract, that is still worth chasing where it happens.
 */
const CALL_RING_MAX_MS = 90_000;

/**
 * Sort weight per daemon class. Lower sorts earlier.
 *
 * Unknown classes get `DEFAULT_RANK`, which sits mid-table and *not* at the bottom —
 * ORBIT.md is explicit that unknown senders are never auto-demoted. Only classes the
 * daemon has affirmatively judged low-value sort last, and even then they are still
 * present, still expanded, still actionable.
 */
const CLASS_RANK = {
    call: 0,
    alarm: 0,
    message: 1,
    msg: 1,
    social: 2,
    transfer: 2,
    media: 3,
    ongoing: 3,
    system: 3,
    service: 4,
    promotional: 8,
    promo: 8,
    spam: 8,
    silent: 8,
    low: 8,
};
const DEFAULT_RANK = 2;
/** At or above this rank a row renders dimmer. It is still a full, working row. */
const DEMOTE_AT = 8;

const TITLE_CHARS = 42;
const BODY_CHARS = 80;

function rankOf(n) {
    const c = (n?.class ?? '').toString().toLowerCase();
    return CLASS_RANK[c] ?? DEFAULT_RANK;
}

function whenOf(n) {
    const w = Number(n?.when);
    return Number.isFinite(w) ? w : 0;
}

export class NotificationMenu {
    /**
     * @param {object} opts
     * @param {object}   opts.daemon
     * @param {Function} opts.onCall   called with (active, whoOrNull) so the island can
     *        run T12's incoming-call ring. Driven from here because this is the only
     *        place that sees the `call` class.
     * @param {Function} opts.onArrival called when a genuinely new key appears, for the
     *        island's attention pulse.
     */
    constructor({daemon, onCall, onArrival}) {
        this._daemon = daemon;
        this._onCall = onCall;
        this._onArrival = onArrival;
        this._all = [];
        this._seen = new Set();
        this._signature = null;
        this._unreachable = false;
        this._open = false;

        this.item = new PopupMenu.PopupSubMenuMenuItem('Notifications');

        this._openId = this.item.menu.connect('open-state-changed', (_m, open) => {
            this._open = open;
            if (open)
                this._rebuild();
        });
    }

    destroy() {
        if (this._openId) {
            this.item.menu.disconnect(this._openId);
            this._openId = 0;
        }
        this.item = null;
        this._daemon = null;
        this._onCall = null;
        this._onArrival = null;
        this._all = [];
        this._seen.clear();
        this._callSeenAt?.clear();
    }

    /**
     * Pull the list. Called from the main poll loop even when the submenu is closed,
     * because the incoming-call ring has to fire whether or not anyone has the menu open.
     * Only the *actor rebuild* is skipped when closed, and only when nothing changed.
     */
    async refresh() {
        if (!this.item)
            return;
        try {
            const list = await this._daemon?.callJson('Notifications');
            this._unreachable = list === null;
            this._all = Array.isArray(list) ? list : [];

            this._driveIsland();

            // Cheap change detector: count plus the newest key. Rebuilding a 40-row menu
            // every 10 seconds is a visible stall and would also blow away a half-typed
            // reply, so it only happens when something actually moved.
            const sig = `${this._all.length}:${this._all[0]?.key ?? ''}:${this._unreachable}`;
            if (sig !== this._signature) {
                this._signature = sig;
                this._rebuild();
            } else if (this._open) {
                this._rebuild();
            }
        } catch (e) {
            logError(e, 'Orbit: notification refresh failed');
        }
    }

    /** Feed the island: incoming call ring, plus a pulse for anything genuinely new. */
    _driveIsland() {
        const call = this._all.find(n => (n?.class ?? '').toLowerCase() === 'call');

        // Age the ring out. Tracked from when *we* first saw the key rather than from the
        // notification's own `when`, because that field is the phone's clock and this only has
        // to answer "how long have I been ringing", which is a local question.
        this._callSeenAt ??= new Map();
        const nowMs = GLib.get_monotonic_time() / 1000;
        let ring = false;
        if (call?.key) {
            if (!this._callSeenAt.has(call.key))
                this._callSeenAt.set(call.key, nowMs);
            ring = (nowMs - this._callSeenAt.get(call.key)) < CALL_RING_MAX_MS;
        }
        // Forget keys that have gone, or this grows for the life of the Shell session — the same
        // bound `_seen` below is rebuilt for.
        for (const key of [...this._callSeenAt.keys()]) {
            if (!this._all.some(n => n?.key === key))
                this._callSeenAt.delete(key);
        }

        this._onCall?.(ring, call ? (call.title ?? call.app_name ?? null) : null);

        let fresh = false;
        const keys = new Set();
        for (const n of this._all) {
            if (!n?.key)
                continue;
            keys.add(n.key);
            if (!this._seen.has(n.key))
                fresh = true;
        }
        // Rebuild the seen-set from the current list rather than accumulating, or it grows
        // without bound for the life of the Shell session.
        this._seen = keys;
        if (fresh)
            this._onArrival?.();
    }

    _rebuild() {
        if (!this.item)
            return;
        const menu = this.item.menu;
        menu.removeAll();

        const total = this._all.length;
        this.item.label.text = total ? `Notifications (${total})` : 'Notifications';

        if (this._unreachable) {
            this._addNote('orbitd did not answer Notifications(). Either the daemon is ' +
                          'down, or this build does not export it yet — notification sync ' +
                          'is T7 and also needs the phone\'s notification-listener grant.');
            return;
        }
        if (total === 0) {
            this._addNote('Nothing from the phone right now.');
            return;
        }

        // Group by app. Insertion order of a Map is stable, which lets the group order be
        // decided once, below, instead of depending on object-key iteration order.
        const groups = new Map();
        for (const n of this._all) {
            const name = n?.app_name || n?.package || 'Unknown app';
            if (!groups.has(name))
                groups.set(name, []);
            groups.get(name).push(n);
        }

        const ordered = [...groups.entries()].map(([name, items]) => {
            const sorted = [...items].sort((a, b) =>
                rankOf(a) - rankOf(b) || whenOf(b) - whenOf(a));
            return {
                name,
                items: sorted,
                // A group is as important as its most important member, and as recent as
                // its newest. Demote-only means a group *containing* a promo is not itself
                // demoted unless everything in it is.
                rank: Math.min(...sorted.map(rankOf)),
                newest: Math.max(...sorted.map(whenOf)),
            };
        }).sort((a, b) => a.rank - b.rank || b.newest - a.newest);

        let first = true;
        for (const group of ordered) {
            if (!first)
                menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
            first = false;
            menu.addMenuItem(this._buildGroupHeader(group));
            for (const n of group.items)
                menu.addMenuItem(this._buildRow(n, group.rank));
        }
    }

    _addNote(text) {
        const note = new PopupMenu.PopupMenuItem(text, {reactive: false});
        note.label.clutter_text.line_wrap = true;
        note.label.add_style_class_name('orbit-menu-dim');
        this.item.menu.addMenuItem(note);
    }

    /** App name, count, and the overlapping IconStack of that group's icons. */
    _buildGroupHeader(group) {
        const header = new PopupMenu.PopupBaseMenuItem({
            style_class: 'orbit-notif-group',
            reactive: false,
            can_focus: false,
        });

        const stack = new IconStack({max: 3});
        stack.setIcons(group.items
            .map(n => giconFromBase64Png(n.icon_png_b64))
            .filter(g => !!g));
        header.add_child(stack);

        const label = new St.Label({
            text: group.items.length > 1
                ? `${group.name} (${group.items.length})`
                : group.name,
            style_class: 'orbit-notif-app',
            x_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });
        label.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        header.add_child(label);

        // One button that clears the whole group. Dismissing is per-key underneath, so a
        // partial failure leaves the rest of the group intact rather than lying about it.
        const clearable = group.items.filter(n => n.clearable !== false);
        if (clearable.length > 1) {
            const clearAll = new St.Button({
                style_class: 'orbit-notif-dismiss',
                can_focus: true,
                child: new St.Icon({
                    icon_name: 'edit-clear-all-symbolic',
                    style_class: 'popup-menu-icon',
                }),
            });
            clearAll.connect('clicked', () => this._dismissMany(clearable));
            header.add_child(clearAll);
        }

        return header;
    }

    _buildRow(n, groupRank) {
        const row = new PopupMenu.PopupBaseMenuItem({
            style_class: 'orbit-notif-row',
            reactive: false,
            can_focus: false,
        });
        // Demotion is presentation only. The row is complete either way.
        if (rankOf(n) >= DEMOTE_AT && groupRank >= DEMOTE_AT)
            row.add_style_class_name('orbit-notif-demoted');

        const column = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL,
            x_expand: true,
        });

        const top = new St.BoxLayout({x_expand: true});

        // Clicking the body activates the notification on the phone, which is what
        // "tap the notification" means there.
        const body = new St.Button({
            style_class: 'orbit-notif-body',
            x_expand: true,
            can_focus: true,
            child: new St.BoxLayout({
                orientation: Clutter.Orientation.VERTICAL,
                x_expand: true,
            }),
        });
        const bodyBox = body.get_child();

        const title = new St.Label({
            text: oneLine(n.title || n.app_name || 'Notification', TITLE_CHARS),
            style_class: 'orbit-notif-title',
            x_align: Clutter.ActorAlign.START,
        });
        title.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        title.clutter_text.single_line_mode = true;
        bodyBox.add_child(title);

        const bodyText = oneLine(n.text || n.sub_text || '', BODY_CHARS);
        if (bodyText) {
            const text = new St.Label({
                text: bodyText,
                style_class: 'orbit-notif-text',
                x_align: Clutter.ActorAlign.START,
            });
            text.clutter_text.ellipsize = Pango.EllipsizeMode.END;
            text.clutter_text.single_line_mode = true;
            bodyBox.add_child(text);
        }

        // Provenance line: time, plus the class the daemon assigned. Showing the class is
        // deliberate — T8 is "train first", and a label you can see is a label you can
        // notice being wrong.
        const meta = new St.Label({
            text: [
                formatRelative(n.when),
                n.class ? `class: ${n.class}` : 'unclassified',
                n.ongoing ? 'ongoing' : null,
            ].filter(Boolean).join(' · '),
            style_class: 'orbit-menu-dim',
            x_align: Clutter.ActorAlign.START,
        });
        meta.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        bodyBox.add_child(meta);

        body.connect('clicked', () => this._act(n.key, 'activate', ''));
        top.add_child(body);

        // Dismiss. Present for every row; `clearable:false` notifications are the phone's
        // ongoing ones, where dismissal genuinely cannot work, and saying so beats a
        // button that does nothing.
        const dismiss = new St.Button({
            style_class: 'orbit-notif-dismiss',
            can_focus: true,
            child: new St.Icon({
                icon_name: 'window-close-symbolic',
                style_class: 'popup-menu-icon',
            }),
        });
        if (n.clearable === false) {
            dismiss.reactive = false;
            dismiss.add_style_class_name('orbit-disabled');
            dismiss.accessible_name = 'Cannot be dismissed: ongoing on the phone';
        } else {
            dismiss.connect('clicked', () => this._act(n.key, 'dismiss', '', {refresh: true}));
        }
        top.add_child(dismiss);
        column.add_child(top);

        const actions = Array.isArray(n.actions) ? n.actions : [];
        const reply = actions.find(a => a?.is_reply);
        const plain = actions.filter(a => a && !a.is_reply);

        if (plain.length || reply) {
            const bar = new St.BoxLayout({style_class: 'orbit-notif-actions'});

            for (const a of plain) {
                const btn = new St.Button({
                    style_class: 'orbit-notif-action',
                    label: oneLine(a.title || `Action ${a.index}`, 18),
                    can_focus: true,
                });
                // `value` carries the action index as a string: the documented D-Bus
                // signature is (s,s,s), so the index has to travel in `value`. The daemon
                // parses it back to the `index` field PROTOCOL.md's op:"action" wants.
                btn.connect('clicked',
                    () => this._act(n.key, 'action', String(a.index ?? 0)));
                bar.add_child(btn);
            }

            if (reply) {
                const replyBtn = new St.Button({
                    style_class: 'orbit-notif-action',
                    label: 'Reply',
                    can_focus: true,
                });
                bar.add_child(replyBtn);

                const entry = new St.Entry({
                    style_class: 'orbit-notif-entry',
                    hint_text: 'Reply…',
                    can_focus: true,
                    x_expand: true,
                    visible: false,
                });
                entry.clutter_text.single_line_mode = true;
                // Enter sends. Connecting on clutter_text rather than the entry is the
                // only way to get the activate signal, and it also means the keypress
                // never reaches the menu's own key handler, which would close the popup.
                entry.clutter_text.connect('activate', () => {
                    const text = entry.get_text();
                    if (!text)
                        return;
                    entry.set_text('');
                    entry.visible = false;
                    this._act(n.key, 'reply', text);
                });

                replyBtn.connect('clicked', () => {
                    entry.visible = !entry.visible;
                    if (entry.visible) {
                        // Explicit key focus: the row is reactive:false so the menu never
                        // hands focus over on its own.
                        global.stage.set_key_focus(entry.clutter_text);
                    }
                });

                column.add_child(bar);
                column.add_child(entry);
            } else {
                column.add_child(bar);
            }
        }

        row.add_child(column);
        return row;
    }

    /**
     * `NotificationAction(s key, s action, s value) → b`.
     *
     * May not exist yet in the running daemon. A null return is reported in place rather
     * than swallowed, because a dismiss button that quietly does nothing is worse than
     * one that says the daemon cannot do it yet.
     */
    async _act(key, action, value, {refresh = false} = {}) {
        if (!key) {
            log('Orbit: notification without a key; cannot act on it');
            return;
        }
        const ok = await this._daemon?.call('NotificationAction', key, action, value ?? '');
        if (ok === null || ok === undefined) {
            this._addNote(`orbitd did not answer NotificationAction(${action}) — this ` +
                          'daemon build does not export it yet, so the phone was not told.');
            return;
        }
        if (refresh)
            this.refresh();
    }

    async _dismissMany(list) {
        // Sequential on purpose. Firing 20 D-Bus calls at once at a daemon that then
        // writes 20 lines to the phone session is how you get an out-of-order shade.
        for (const n of list)
            await this._act(n.key, 'dismiss', '');
        this.refresh();
    }
}
