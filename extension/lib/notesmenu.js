/**
 * Sticky notes — BACKLOG #31, Shell side.
 *
 * The sync was never the missing half. `daemon/src/plugin/notes.rs` has merged correctly since it was
 * written, and the phone was fixed on 2026-08-26 (CHANGELOG, *"Notes: the phone was deleting what it
 * promised to keep"*). What did not exist was any way to *see* a note on the laptop without typing
 * `orbitctl notes list`, or to write one without typing `orbitctl notes add`. This file is that surface.
 *
 * Daemon interface used — every one of these must appear in lib/daemon.js's introspection XML, or the
 * call fails as `NotesRemote is not a function`, which reads like an extension bug:
 *
 *   Notes()                     → s   JSON {notes: [...], tombstones: n, file: "…"}
 *   NoteAdd(s text)             → s   JSON {ok, note} | {ok: false, error}
 *   NotePin(s id, b pinned)     → s   same shape
 *   NoteDelete(s id)            → s   JSON {ok, id} | {ok: false, error}
 *
 * A note, as `notes.rs` defines it:
 *   { id, text, at (Unix ms), updated_at (Unix ms), source, pinned }
 *
 * ## Why a submenu and not a section
 *
 * The popup is already tall enough that the Deck was rewritten to shrink it, and notes are read
 * deliberately rather than glanced at — unlike the media card, which is the thing you opened the menu
 * for. So this costs one row when closed, carries the count on that row, and fetches nothing until it is
 * opened. Same shape and the same reasons as the clipboard submenu next to it.
 *
 * ## The entry is built once, and that is not an optimisation
 *
 * The list rows live in their own `PopupMenuSection` and only that section is emptied on a refresh. The
 * add-a-note entry is created in the constructor and never rebuilt, because the poll loop refreshes this
 * menu every few seconds while it is open: rebuilding the row would destroy the actor holding the key
 * focus and whatever had been typed into it, mid-word. It also means a half-written note survives the
 * popup being closed, which is the behaviour you want from something called a sticky note.
 *
 * ## Pinning is not decoration here
 *
 * A pinned note is posted by the daemon as a persistent freedesktop notification and sits in the tray
 * until it is unpinned or done — see the module note in `notes.rs`. So the star in this list is the
 * control for "keep this on my desktop", and the hint says so, because a star that means two different
 * things on two devices would be worse than no star.
 */
import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import St from 'gi://St';

import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

import {formatRelative, oneLine} from './components.js';

/** Longest text handed to Pango for one row. Same reasoning as the clipboard's: see `oneLine`. */
const ROW_CHARS = 74;

/** Rows drawn at most, so a hundred notes cannot make a menu taller than the screen. */
const MAX_ROWS = 25;

/**
 * How long a primed delete stays primed, in milliseconds.
 *
 * Deleting is the one destructive thing in this menu and it travels: `notes.rs` writes a tombstone, so
 * the note goes from the phone as well and comes back from neither. Hence two clicks. The window exists
 * so a primed button cannot sit armed indefinitely and catch a click meant for something else — the same
 * reason the backlog says closing a media source is *"worth a confirm"*.
 */
const DELETE_ARM_MS = 4000;

/** The status line's default text: an affordance, not an error. */
const STATUS_IDLE = 'Enter adds it. Notes sync to the phone.';

/**
 * Longest string put in the status line.
 *
 * The line is width-pinned in CSS and wraps, but a long unbroken run still reports a wide natural width
 * and GNOME menus size themselves to their content — which is how a hover hint widened the whole popup
 * once and restarted a flicker loop. Truncating is the third guarantee after the fixed width and the
 * wrap mode.
 */
const STATUS_MAX = 96;

export class NotesMenu {
    /**
     * @param {object} opts
     * @param {object} opts.daemon         the Daemon proxy wrapper
     * @param {Function} opts.setClipboard called with a note's full text; routed through
     *        ClipboardBridge by the extension so our own write is not re-captured and pushed
     *        back to the daemon as a brand-new clipboard entry.
     * @param {Function} [opts.onHint]     the popup's shared hover-hint line.
     */
    constructor({daemon, setClipboard, onHint}) {
        this._daemon = daemon;
        this._setClipboard = setClipboard;
        this._hint = text => onHint?.(text);
        this._notes = [];
        this._unreachable = false;
        this._busy = false;
        this._signature = null;
        this._armed = null;         // id of the note whose delete button is primed
        this._armedId = 0;          // GLib timeout that un-primes it
        this._armedButton = null;

        this.item = new PopupMenu.PopupSubMenuMenuItem('Notes');

        // ── Add a note ───────────────────────────────────────────────────────
        //
        // reactive:false and can_focus:false on the row: a reactive PopupBaseMenuItem "activates" on
        // click, and activating closes the whole popup — so clicking into the field to type would
        // dismiss the menu the field lives in. The entry inside is reactive on its own account.
        const addRow = new PopupMenu.PopupBaseMenuItem({
            style_class: 'orbit-note-add',
            reactive: false,
            can_focus: false,
        });
        const column = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL,
            x_expand: true,
        });
        const line = new St.BoxLayout({style_class: 'orbit-note-addline', x_expand: true});

        this._entry = new St.Entry({
            style_class: 'orbit-note-entry',
            hint_text: 'Write a note…',
            can_focus: true,
            x_expand: true,
        });
        // Single line deliberately. A note may have many lines — the phone and `orbitctl` both write
        // them — but *editing* a multi-line note through a single-line field would silently flatten it
        // and lose everything after the first newline, so this menu only ever creates.
        this._entry.clutter_text.single_line_mode = true;
        // Enter adds. Connected on `clutter_text` rather than on the entry, which is the only place the
        // signal exists and, as lib/notifications.js records for its reply field, also means the
        // keypress never reaches the menu's own key handler — which would close the popup.
        this._entry.clutter_text.connect('activate', () => this._submit());

        const addBtn = new St.Button({
            style_class: 'orbit-note-addbtn',
            can_focus: true,
            child: new St.Icon({icon_name: 'list-add-symbolic', style_class: 'popup-menu-icon'}),
        });
        addBtn.orbitDesc = 'Add this note. It syncs to the phone as a notification you can reply to.';
        addBtn.connect('clicked', () => this._submit());
        addBtn.connect('notify::hover', () => this._hint(addBtn.hover ? addBtn.orbitDesc : null));

        line.add_child(this._entry);
        line.add_child(addBtn);
        column.add_child(line);

        // Permanently present and always the same height, for the reason the popup's hover hint is:
        // a row that appears and disappears changes the menu's geometry, and anything under the
        // pointer moves with it. Only the text changes.
        this._status = new St.Label({text: STATUS_IDLE, style_class: 'orbit-note-status'});
        this._status.clutter_text.line_wrap = true;
        this._status.clutter_text.line_wrap_mode = Pango.WrapMode.WORD_CHAR;
        this._status.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        column.add_child(this._status);

        addRow.add_child(column);
        this.item.menu.addMenuItem(addRow);
        this.item.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());

        // Everything below the separator is redrawn on refresh; nothing above it ever is.
        this._list = new PopupMenu.PopupMenuSection();
        this.item.menu.addMenuItem(this._list);

        // Only fetch when the submenu is opened, like the clipboard's. Notes are small, but a list
        // nobody is looking at is still a round trip and a re-layout every poll.
        this._openId = this.item.menu.connect('open-state-changed', (_m, open) => {
            this._disarm();
            if (open)
                this.refresh();
        });
    }

    destroy() {
        if (this._openId) {
            this.item.menu.disconnect(this._openId);
            this._openId = 0;
        }
        // Before dropping the references: a leaked GLib source outlives disable() and fires into a
        // destroyed object, which is the classic way an extension throws into the Shell's main loop
        // long after it stopped existing.
        this._disarm();
        // The items are owned by the parent menu, which destroys them. Dropping references here is what
        // stops this object keeping the actors alive after disable().
        this.item = null;
        this._list = null;
        this._entry = null;
        this._status = null;
        this._daemon = null;
        this._setClipboard = null;
        this._notes = [];
    }

    /** Never throws, never rejects: called from a menu signal and from the poll loop. */
    async refresh() {
        if (!this.item || this._busy)
            return;
        this._busy = true;
        try {
            const doc = await this._daemon?.callJson('Notes');
            if (!this.item)
                return;
            this._unreachable = doc === null;
            this._notes = Array.isArray(doc?.notes) ? doc.notes : [];
            this._paintLabel();

            // Cheap change detector, same idea as the notification list's: id, edit stamp and pin state
            // of every note. Rebuilding on every poll makes the list flicker under the pointer and
            // throws away the row the user was about to click.
            const sig = this._unreachable
                ? 'unreachable'
                : this._notes.map(n => `${n.id}@${n.updated_at}${n.pinned ? '*' : ''}`).join(',');
            if (sig !== this._signature) {
                this._signature = sig;
                this._rebuild();
            }
        } catch (e) {
            logError(e, 'Orbit: notes refresh failed');
        } finally {
            this._busy = false;
        }
    }

    /**
     * The count on the collapsed row.
     *
     * "sticky" rather than "pinned", because on this device that is what a pin does: the note is in the
     * message tray until it is dealt with.
     */
    _paintLabel() {
        const total = this._notes.length;
        const sticky = this._notes.filter(n => n.pinned).length;
        if (!total)
            this.item.label.text = 'Notes';
        else if (sticky)
            this.item.label.text = `Notes (${total}, ${sticky} sticky)`;
        else
            this.item.label.text = `Notes (${total})`;
    }

    _rebuild() {
        this._disarm();
        this._list.removeAll();

        if (this._unreachable) {
            // §3.2: never a blank list. Name the call that failed — that is the sentence that says
            // where to look.
            this._addNote('orbitd did not answer Notes() — is the daemon running? ' +
                          'systemctl --user status orbit-daemon');
            return;
        }

        if (this._notes.length === 0) {
            this._addNote('No notes yet. Write one above, or reply to Orbit\'s notification on the ' +
                          'phone — either way it appears on both devices.');
            return;
        }

        // The daemon already returns them pinned-first then newest-edit-first, and that order is worth
        // keeping rather than re-sorting: it is the same order `orbitctl notes list` prints, so the two
        // surfaces never disagree about which note is "the first one".
        const shown = this._notes.slice(0, MAX_ROWS);
        for (const note of shown)
            this._list.addMenuItem(this._buildRow(note));

        if (this._notes.length > shown.length) {
            this._addNote(`${this._notes.length - shown.length} older notes not shown — ` +
                          'orbitctl notes list shows all of them.');
        }
    }

    _addNote(text) {
        const note = new PopupMenu.PopupMenuItem(text, {reactive: false});
        note.label.clutter_text.line_wrap = true;
        note.label.add_style_class_name('orbit-menu-dim');
        this._list.addMenuItem(note);
    }

    _buildRow(note) {
        // reactive:false on the row with reactive children inside, for the reason the clipboard rows
        // carry the same comment: a reactive row activates — and therefore closes the whole popup — the
        // moment the star is clicked, which makes pinning feel like a misclick.
        const row = new PopupMenu.PopupBaseMenuItem({
            style_class: 'orbit-note-row',
            reactive: false,
            can_focus: false,
        });

        const copy = new St.Button({
            style_class: 'orbit-note-copy',
            x_expand: true,
            can_focus: true,
            child: new St.BoxLayout({
                orientation: Clutter.Orientation.VERTICAL,
                x_expand: true,
            }),
        });
        const box = copy.get_child();

        const text = new St.Label({
            text: oneLine(note.text, ROW_CHARS),
            style_class: 'orbit-note-text',
            x_align: Clutter.ActorAlign.START,
        });
        // Belt and braces: oneLine() already cut the string, and ELLIPSIZE_END keeps a wide-but-short
        // note from stretching the menu past the screen edge.
        text.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        text.clutter_text.single_line_mode = true;

        const extra = (note.text?.split('\n').length ?? 1) - 1;
        const where = note.source && note.source !== 'laptop' ? note.source : 'this laptop';
        const meta = new St.Label({
            // `updated_at` and not `at`: an edited note's useful timestamp is when it last changed,
            // which is also the field the merge compares, so this line and the sync agree.
            text: [
                where,
                formatRelative(note.updated_at || note.at),
                extra > 0 ? `+${extra} more line${extra > 1 ? 's' : ''}` : null,
            ].filter(t => t).join(' · '),
            style_class: 'orbit-menu-dim',
            x_align: Clutter.ActorAlign.START,
        });
        meta.clutter_text.ellipsize = Pango.EllipsizeMode.END;

        box.add_child(text);
        box.add_child(meta);

        copy.orbitDesc = extra > 0
            ? 'Copy the whole note — all its lines — to the clipboard.'
            : 'Copy this note to the clipboard.';
        copy.connect('notify::hover', () => this._hint(copy.hover ? copy.orbitDesc : null));
        copy.connect('clicked', () => {
            // The FULL text, not the truncated label. Same rule as the clipboard picker: the row is a
            // preview, the clipboard gets the note.
            this._setClipboard?.(note.text);
            // Close the *top* menu, not just this submenu: `itemActivated` walks up to the top menu,
            // which is what makes a copy dismiss the popup rather than leaving it open over the desktop.
            this.item.menu.itemActivated();
        });

        const pin = new St.Button({
            style_class: note.pinned ? 'orbit-note-pin orbit-note-pinned' : 'orbit-note-pin',
            can_focus: true,
            child: new St.Icon({
                icon_name: note.pinned ? 'starred-symbolic' : 'non-starred-symbolic',
                style_class: 'popup-menu-icon',
            }),
        });
        pin.orbitDesc = note.pinned
            ? 'Sticky: this note sits in the desktop\'s notification tray until it is unpinned or done. ' +
              'Click to take it off the desktop.'
            : 'Make it sticky — it goes into the desktop\'s notification tray and stays there.';
        pin.connect('notify::hover', () => this._hint(pin.hover ? pin.orbitDesc : null));
        pin.connect('clicked', () => this._togglePin(note));

        const del = new St.Button({
            style_class: 'orbit-note-del',
            can_focus: true,
            child: new St.Icon({
                icon_name: 'user-trash-symbolic',
                style_class: 'popup-menu-icon',
            }),
        });
        del.orbitDesc = 'Delete this note. It goes from the phone too, and it does not come back — ' +
                        'click twice.';
        del.connect('notify::hover', () => this._hint(del.hover ? del.orbitDesc : null));
        del.connect('clicked', () => this._delete(note, del));

        row.add_child(copy);
        row.add_child(pin);
        row.add_child(del);
        return row;
    }

    /**
     * Show a sentence in the add row's status line.
     *
     * Truncated, because the line's height is fixed by CSS and its width is pinned there: a longer
     * string than the box holds would either grow the row or widen the popup, and both move whatever the
     * pointer is over.
     */
    _say(text) {
        if (!this._status)
            return;
        const t = text ? String(text) : STATUS_IDLE;
        this._status.text = t.length > STATUS_MAX
            ? `${t.slice(0, STATUS_MAX - 1).trimEnd()}…`
            : t;
    }

    /** `NoteAdd(s text) → s`. */
    async _submit() {
        const text = this._entry?.get_text() ?? '';
        if (!text.trim()) {
            // Not an error, and not silence either: an empty Enter is a question about what the field
            // is for, so answer it.
            this._say('Type something first.');
            return;
        }
        // `?? null` is not decoration. Optional chaining on a torn-down daemon yields *undefined*,
        // not null, and `undefined.ok` below would throw into the Shell's main loop from a promise that
        // resolved after disable(). Normalised here so one branch covers every way this can fail.
        const reply = (await this._daemon?.callJson('NoteAdd', text)) ?? null;
        if (!this._entry)
            return;
        if (reply === null) {
            // Null covers every failure the proxy can have — daemon gone, method absent, unparseable
            // answer — and the text is deliberately left in the field so nothing the user typed is lost
            // to a daemon that was restarting.
            this._say('orbitd did not answer NoteAdd(); the text is still here, try again.');
            return;
        }
        if (reply.ok !== true) {
            // The daemon's own sentence, verbatim: it says things this side does not know, such as the
            // 8 KB cap and its actual size.
            this._say(reply.error ?? 'orbitd refused the note.');
            return;
        }
        this._entry.set_text('');
        this._say('Added. It is on its way to the phone.');
        // Focus stays in the field so a second note can be typed straight away — this is where a list
        // gets written, and reaching for the mouse between items is the thing that makes people stop.
        global.stage.set_key_focus(this._entry.clutter_text);
        await this.refresh();
    }

    /** `NotePin(s id, b pinned) → s`. */
    async _togglePin(note) {
        const reply = (await this._daemon?.callJson('NotePin', note.id, !note.pinned)) ?? null;
        if (!this.item)
            return;
        if (reply === null || reply.ok !== true) {
            this._say(reply?.error ??
                      'orbitd did not answer NotePin(); nothing was changed on either device.');
            return;
        }
        await this.refresh();
    }

    /**
     * `NoteDelete(s id) → s`, on the second click.
     *
     * Two clicks because this is destructive *and* it travels: `notes.rs` writes a tombstone, so the
     * note is removed from the phone as well and a later sync cannot bring it back — that is the whole
     * point of tombstones. One misplaced click would otherwise lose something the user wrote, silently,
     * on both devices.
     *
     * The priming shows in the icon and in the status line, never in the row's own text: changing a
     * label's content changes its natural width, GNOME menus size themselves to their content, and a
     * menu that resizes moves the button out from under the pointer. That is a flicker loop this
     * codebase has already paid for once.
     */
    async _delete(note, button) {
        if (this._armed !== note.id) {
            this._disarm();
            this._armed = note.id;
            this._armedButton = button;
            button.add_style_class_name('orbit-note-del-armed');
            button.child.icon_name = 'edit-delete-symbolic';
            this._say('Click again to delete it here and on the phone.');
            this._armedId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, DELETE_ARM_MS, () => {
                this._armedId = 0;
                this._disarm();
                return GLib.SOURCE_REMOVE;
            });
            return;
        }

        this._disarm();
        const reply = (await this._daemon?.callJson('NoteDelete', note.id)) ?? null;
        if (!this.item)
            return;
        if (reply === null || reply.ok !== true) {
            this._say(reply?.error ?? 'orbitd did not answer NoteDelete(); the note is still there.');
            return;
        }
        this._say('Deleted.');
        await this.refresh();
    }

    /** Un-prime a delete button, whether it timed out, was refreshed away, or we are shutting down. */
    _disarm() {
        if (this._armedId) {
            GLib.Source.remove(this._armedId);
            this._armedId = 0;
        }
        this._armed = null;
        const button = this._armedButton;
        this._armedButton = null;
        if (!button)
            return;
        // A rebuild between priming and now destroys the row, and touching a finalised actor throws
        // rather than returning null — which from inside a GLib timeout means throwing into the Shell's
        // main loop. Caught rather than tested, because there is no cheap "is this still alive" question
        // to ask a GObject from JS.
        try {
            button.remove_style_class_name('orbit-note-del-armed');
            if (button.child)
                button.child.icon_name = 'user-trash-symbolic';
        } catch (e) {
            // Nothing to do: the button being gone is exactly the outcome disarming wanted.
        }
    }
}
