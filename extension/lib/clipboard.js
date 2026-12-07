/**
 * Clipboard bridge — the ONE deliberate exception to "the extension is UI only".
 *
 * PROJECT_PLAN §1.1: `Meta.Selection` is the only reliable Wayland clipboard API and it
 * exists *only inside the gnome-shell process*. The daemon physically cannot reach it,
 * so capture has to live here and be forwarded over D-Bus. Recorded as an exception so
 * it is not mistaken for architectural drift.
 *
 * RECON confirmed the full API is present in this Mutter build: all three selection
 * types, arbitrary MIME types, and owner-change notification — so no polling.
 */
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import St from 'gi://St';

export class ClipboardBridge {
    constructor(onText, onImage) {
        this._onText = onText;
        /** Called with (bytes, mime) when an image is copied. Optional. */
        this._onImage = onImage;
        this._selection = null;
        this._ownerChangedId = 0;
        this._last = null;
        /**
         * Set by Super+C: the next clipboard change is the user's private copy and must not be
         * recorded anywhere.
         *
         * A one-shot flag with a timeout rather than a mode, because the failure directions are not
         * equal. If it expires unused the next ordinary copy is recorded, which is merely the normal
         * behaviour; if it stuck, every later copy would vanish from history and the user would have
         * no way to tell why. So it clears itself.
         */
        this._privateNext = false;
        this._privateTimeout = 0;
    }

    /** Arm the next clipboard change to be dropped. See `_privateNext`. */
    armPrivate(windowMs = 1500) {
        this._privateNext = true;
        if (this._privateTimeout)
            GLib.Source.remove(this._privateTimeout);
        this._privateTimeout = GLib.timeout_add(GLib.PRIORITY_DEFAULT, windowMs, () => {
            this._privateTimeout = 0;
            this._privateNext = false;
            return GLib.SOURCE_REMOVE;
        });
    }

    _consumePrivate() {
        if (!this._privateNext)
            return false;
        this._privateNext = false;
        if (this._privateTimeout) {
            GLib.Source.remove(this._privateTimeout);
            this._privateTimeout = 0;
        }
        return true;
    }

    enable() {
        this._selection = global.display.get_selection();
        // Owner-change is the whole reason to use Meta.Selection rather than polling
        // St.Clipboard on a timer: we get told, at zero idle cost.
        this._ownerChangedId = this._selection.connect(
            'owner-changed', (_sel, type) => {
                if (type === Meta.SelectionType.SELECTION_CLIPBOARD)
                    this._read();
            });
    }

    disable() {
        if (this._selection && this._ownerChangedId) {
            this._selection.disconnect(this._ownerChangedId);
            this._ownerChangedId = 0;
        }
        this._selection = null;
        this._last = null;
        if (this._privateTimeout) {
            GLib.Source.remove(this._privateTimeout);
            this._privateTimeout = 0;
        }
        this._privateNext = false;
    }

    /**
     * Read the clipboard as text.
     *
     * Uses St.Clipboard, which is the Shell's own wrapper over Meta.Selection — it
     * handles the async transfer and MIME negotiation that doing this by hand would
     * require. Images and rich types come later; text is what Phase 3 needs first.
     */
    _read() {
        // A private copy is dropped before anything reads it: the content still reaches the system
        // clipboard (the app has already put it there — this is only the *recording* path), so it
        // pastes normally and for as long as the session lasts, and simply leaves no trace here.
        if (this._consumePrivate()) {
            log('Orbit: clipboard change skipped — private copy');
            return;
        }

        // Images first, because an image copy usually *also* offers a text flavour — a filename or a
        // URL — and taking the text would silently record the wrong thing.
        const mime = this._imageMime();
        if (mime) {
            this._readImage(mime);
            return;
        }

        St.Clipboard.get_default().get_text(
            St.ClipboardType.CLIPBOARD,
            (_cb, text) => {
                if (!text || text === this._last)
                    return;   // ignore no-ops and our own echo
                this._last = text;
                this._onText?.(text);
            });
    }

    /**
     * The best image type the clipboard is offering, or null.
     *
     * PNG first: it is lossless, it is what screenshot tools put on the clipboard, and it is the one
     * every consumer understands.
     */
    _imageMime() {
        let types = [];
        try {
            types = this._selection?.get_mimetypes(Meta.SelectionType.SELECTION_CLIPBOARD) ?? [];
        } catch (e) {
            return null;
        }
        for (const want of ['image/png', 'image/jpeg', 'image/webp', 'image/gif'])
            if (types.includes(want))
                return want;
        return null;
    }

    /**
     * Pull the image bytes off the clipboard.
     *
     * `St.Clipboard.get_content` rather than `get_text`, which is all this bridge could do until
     * 2026-09-10 — so a copied screenshot was silently ignored while the daemon's whole
     * image-in-history path (`ingest_image`, `ImageInfo`) sat unused behind it.
     */
    _readImage(mime) {
        St.Clipboard.get_default().get_content(
            St.ClipboardType.CLIPBOARD, mime,
            (_cb, bytes) => {
                const size = bytes?.get_size?.() ?? 0;
                if (!size)
                    return;
                // Deduped on size, not content: hashing megabytes on the Shell's own thread to catch
                // a repeat copy would cost more than the repeat does.
                const tag = `${mime}:${size}`;
                if (tag === this._last)
                    return;
                this._last = tag;
                this._onImage?.(bytes, mime);
            });
    }

    /** Put text on the clipboard, e.g. arriving from the phone. */
    setText(text) {
        this._last = text;   // pre-set so our own write is not re-reported
        St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, text);
    }
}
