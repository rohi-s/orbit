/**
 * Clipboard history UI — task T4, Shell side.
 *
 * Strictly a view. The history itself lives in the daemon
 * (`daemon/src/plugin/clipboard.rs`), which is also where dedup, the sensitive-value
 * filter and forwarding to the phone happen. This file reads `ClipboardHistory()`, draws
 * it, and writes a chosen entry back to the local clipboard. That split is §1.1: the one
 * thing the Shell is allowed to own is *touching the selection*, because `Meta.Selection`
 * exists nowhere else.
 *
 * The daemon's `Entry` shape, read from clipboard.rs so this cannot drift:
 *   { text: String, at: u64 (Unix SECONDS), source: String, pinned: bool }
 * `at` being seconds and not milliseconds is the one field worth double-checking against
 * PROTOCOL.md, which specifies milliseconds for everything on the *wire*. This is not the
 * wire, and `formatRelative` accepts either.
 */
import Clutter from 'gi://Clutter';
import Pango from 'gi://Pango';
import St from 'gi://St';

import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

import {formatRelative, oneLine} from './components.js';

/** Longest text we ever hand to Pango for one row. See oneLine()'s comment for why. */
const ROW_CHARS = 90;

export class ClipboardMenu {
    /**
     * @param {object} opts
     * @param {object} opts.daemon         the Daemon proxy wrapper
     * @param {Function} opts.setClipboard called with the chosen text; the extension
     *        routes this through ClipboardBridge when capture is on, so our own write is
     *        not immediately re-captured and pushed back to the daemon as a new entry.
     * @param {Function} opts.getLimit     max rows to render, from GSettings
     */
    constructor({daemon, setClipboard, getLimit}) {
        this._daemon = daemon;
        this._setClipboard = setClipboard;
        this._getLimit = getLimit ?? (() => 10);
        this._entries = [];
        this._busy = false;

        this.item = new PopupMenu.PopupSubMenuMenuItem('Clipboard');

        // Only fetch when the submenu is actually opened. The daemon holds up to 200
        // entries; pulling and re-laying-out that list every poll for a menu nobody is
        // looking at is exactly the waste §1.9 calls out about two extensions polling the
        // same ESP8266.
        this._openId = this.item.menu.connect('open-state-changed', (_m, open) => {
            if (open)
                this.refresh();
        });
    }

    destroy() {
        if (this._openId) {
            this.item.menu.disconnect(this._openId);
            this._openId = 0;
        }
        // The item is owned by the parent menu, which destroys it. Dropping references
        // here is what stops this object keeping the actors alive after disable().
        this.item = null;
        this._daemon = null;
        this._setClipboard = null;
        this._entries = [];
    }

    /** Never throws, never rejects: called from a menu signal and from the poll loop. */
    async refresh() {
        if (!this.item || this._busy)
            return;
        this._busy = true;
        try {
            const list = await this._daemon?.callJson('ClipboardHistory');
            this._entries = Array.isArray(list) ? list : [];
            this._rebuild(list === null);
        } catch (e) {
            logError(e, 'Orbit: clipboard history refresh failed');
        } finally {
            this._busy = false;
        }
    }

    _rebuild(unreachable) {
        const menu = this.item.menu;
        menu.removeAll();

        const total = this._entries.length;
        this.item.label.text = total ? `Clipboard (${total})` : 'Clipboard';

        if (unreachable) {
            // §3.2: never a blank list. Say which call failed, because that is the
            // sentence that tells the user (or us) where to look.
            this._addNote('orbitd did not answer ClipboardHistory() — is the daemon ' +
                          'running? systemctl --user status orbit-daemon');
            return;
        }

        if (total === 0) {
            this._addNote('No entries yet. History fills from either device; capturing ' +
                          'this laptop\'s clipboard also needs "Forward clipboard to the ' +
                          'daemon" switched on in Orbit preferences.');
            return;
        }

        const limit = Math.max(1, this._getLimit());
        // Pinned first, then newest. The daemon already returns newest-first, so a stable
        // partition by `pinned` is all that is needed — and stability matters, because the
        // index we send back to ClipboardSetPinned is the daemon's index, not ours.
        const indexed = this._entries.map((e, i) => ({entry: e, index: i}));
        const ordered = [
            ...indexed.filter(x => x.entry.pinned),
            ...indexed.filter(x => !x.entry.pinned),
        ].slice(0, limit);

        for (const {entry, index} of ordered)
            menu.addMenuItem(this._buildRow(entry, index));

        if (total > ordered.length) {
            this._addNote(`${total - ordered.length} older entries not shown — raise the ` +
                          'limit in Orbit preferences.');
        }

        menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());

        const clear = new PopupMenu.PopupMenuItem('Clear history (keeps pinned)');
        clear.connect('activate', () => this._clear());
        menu.addMenuItem(clear);
    }

    _addNote(text) {
        const note = new PopupMenu.PopupMenuItem(text, {reactive: false});
        note.label.clutter_text.line_wrap = true;
        note.label.add_style_class_name('orbit-menu-dim');
        this.item.menu.addMenuItem(note);
    }

    _buildRow(entry, index) {
        // reactive:false on the row, reactive children inside. A reactive row would
        // "activate" — and therefore close the whole menu — the moment the pin button is
        // clicked, which makes pinning feel like a misclick.
        const row = new PopupMenu.PopupBaseMenuItem({
            style_class: 'orbit-clip-row',
            reactive: false,
            can_focus: false,
        });

        const paste = new St.Button({
            style_class: 'orbit-clip-paste',
            x_expand: true,
            can_focus: true,
            child: new St.BoxLayout({
                orientation: Clutter.Orientation.VERTICAL,
                x_expand: true,
            }),
        });
        const box = paste.get_child();

        const text = new St.Label({
            text: oneLine(entry.text, ROW_CHARS),
            style_class: 'orbit-clip-text',
            x_align: Clutter.ActorAlign.START,
        });
        // Belt and braces: oneLine() already cut the string, and ELLIPSIZE_END keeps a
        // wide-but-short entry from stretching the menu past the screen edge.
        text.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        text.clutter_text.single_line_mode = true;

        const source = entry.source && entry.source !== 'local'
            ? entry.source
            : 'this laptop';
        const meta = new St.Label({
            text: `${source} · ${formatRelative(entry.at)}`,
            style_class: 'orbit-menu-dim',
            x_align: Clutter.ActorAlign.START,
        });
        meta.clutter_text.ellipsize = Pango.EllipsizeMode.END;

        box.add_child(text);
        box.add_child(meta);

        paste.connect('clicked', () => {
            this._setClipboard?.(entry.text);
            // Close the *top* menu, not just this submenu: PopupMenuBase.itemActivated
            // walks up to the top menu, which is what makes a paste dismiss the whole
            // popup rather than leaving it hanging open over the desktop.
            this.item.menu.itemActivated();
        });

        const pin = new St.Button({
            style_class: entry.pinned
                ? 'orbit-clip-pin orbit-clip-pinned'
                : 'orbit-clip-pin',
            can_focus: true,
            child: new St.Icon({
                icon_name: entry.pinned ? 'starred-symbolic' : 'non-starred-symbolic',
                style_class: 'popup-menu-icon',
            }),
        });
        pin.connect('clicked', () => this._togglePin(index, !entry.pinned));

        row.add_child(paste);
        row.add_child(pin);
        return row;
    }

    /**
     * `ClipboardSetPinned(u index, b pinned) → b`.
     *
     * This method may not exist yet in the running daemon: `clipboard.rs` has
     * `set_pinned()` but main.rs had not exported it when this was written. `call()`
     * resolves null for an unknown method rather than throwing, so the failure mode is a
     * pin that does not stick — and a stated reason, rather than a silently ignored click.
     */
    async _togglePin(index, pinned) {
        const ok = await this._daemon?.call('ClipboardSetPinned', index, pinned);
        if (ok === null || ok === undefined) {
            this._addNote('Pinning needs ClipboardSetPinned(u index, b pinned) in orbitd, ' +
                          'which this daemon build does not export yet. Everything else ' +
                          'in this list still works.');
            return;
        }
        if (ok === false) {
            this._addNote('orbitd refused the pin — the entry was probably evicted from ' +
                          'history between drawing this list and clicking.');
            return;
        }
        this.refresh();
    }

    async _clear() {
        const gone = await this._daemon?.call('ClipboardClear');
        if (gone === null || gone === undefined)
            log('Orbit: ClipboardClear did not answer; leaving the list as it was');
        this.refresh();
    }
}
