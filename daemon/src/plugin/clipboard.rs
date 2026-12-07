//! Clipboard sync and history.
//!
//! Split of responsibility (§1.1): *capture* happens in the Shell extension, because
//! `Meta.Selection` exists only inside gnome-shell. Everything else — history, dedup,
//! sensitive-value filtering, forwarding to the phone — happens here, where it belongs.
//!
//! The extension pushes text in over D-Bus; the phone pushes text in over the session.
//! Both land in `ingest`, so there is exactly one code path and one history.

use std::collections::VecDeque;
use std::path::Path;

use sha2::{Digest, Sha256};
use std::sync::{Arc, RwLock};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// Bounded so a runaway producer cannot grow memory on a laptop already swapping
/// (RECON RISK 7). Oldest entries fall off the back.
const MAX_HISTORY: usize = 200;
/// Anything longer than this is almost certainly a file paste, not something you want
/// in a scrollback list.
const MAX_ENTRY_BYTES: usize = 64 * 1024;
/// Ceiling on the HTML flavour.
///
/// Larger than the plain-text limit because markup is verbose — a paragraph of styled text from a browser
/// is routinely several KB of spans — but still bounded, since a whole web page pasted as HTML is not
/// something to carry over a phone link.
const MAX_HTML_BYTES: usize = 256 * 1024;

/// An image that came through the clipboard.
///
/// The bytes live in a file rather than in the history, because a clipboard image is routinely a
/// multi-megabyte screenshot and holding two hundred of those in memory is not a design. The history
/// keeps the path.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImageInfo {
    pub path: String,
    pub mime: String,
    pub bytes: u64,
    /// Absent when the format is one whose dimensions we cannot read cheaply.
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    /// For an image this is a human-readable label, so anything that only knows how to show text
    /// still shows something sensible instead of an empty row.
    pub text: String,
    /// Unix seconds.
    pub at: u64,
    /// Which device it came from, so the UI can show provenance and we never echo a
    /// value straight back to its origin.
    pub source: String,
    pub pinned: bool,
    /// Set when this entry is an image. `#[serde(default)]` so history written by an older build
    /// still deserialises.
    #[serde(default)]
    pub image: Option<ImageInfo>,
    /// The `text/html` flavour, when the source offered one.
    ///
    /// Kept alongside the plain text rather than instead of it: a paste target that wants plain text must
    /// still get sensible plain text, and a history list has to show something readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
}

pub struct ClipboardPlugin {
    history: RwLock<VecDeque<Entry>>,
    /// Needed to forward. Held here rather than in the D-Bus layer so that local capture
    /// and phone-originated text take the *same* path: an earlier version forwarded only
    /// from the D-Bus method, so text arriving from one peer was never relayed to another.
    peers: Arc<Sessions>,
    /// Whether the Shell extension is present at all.
    ///
    /// Deliberately NOT read from the capability manifest: that is a snapshot taken at
    /// startup, and the extension can come and go independently (a Shell reload, or the
    /// user toggling it). A stale reason is worse than none, because it sends people
    /// looking in the wrong place.
    bridge: std::sync::atomic::AtomicBool,
    /// Whether the user has switched local capture ON. Separate from `bridge`, because
    /// "no extension" and "extension present but capture disabled" need different
    /// explanations and different fixes.
    capture_enabled: std::sync::atomic::AtomicBool,
    /// What the phone said about its own capture limits, verbatim, from `op:"limits"`.
    ///
    /// The phone's words and not ours: the constraint is a function of its Android version and
    /// of which entry points that build of the app actually has, and a sentence composed here
    /// would be a guess at both. Held as one value rather than per-device because the failure
    /// this exists to explain — a history full of `[laptop]` entries and nothing from the phone
    /// — is the same sentence whichever phone is connected.
    phone_note: RwLock<Option<String>>,
    /// The one long-lived clipboard holder process, spawned on first use.
    ///
    /// One rather than one-per-copy, and that is the whole point: a fresh holder per copy is what
    /// made the screen flicker. See `HolderProc`.
    ///
    /// A `tokio::sync::Mutex` because the protocol is one reply per request on a pipe, so two
    /// concurrent callers would read each other's answers — and because it is held across awaits,
    /// which a `std` mutex may not be.
    holder: tokio::sync::Mutex<Option<HolderProc>>,
}


// ── Surviving a reboot ────────────────────────────────────────────────────────────────────────────
//
// The history was in-memory only, so every reboot — and every daemon restart, which happens on any
// upgrade — emptied it silently. Asked for 2026-09-10: "i want clipboard to stay intact on reboots".
// The Super+V menu reads this same list, so persisting it here is all the menu needs.
//
// **What is written.** Everything the history holds, which since 2026-09-10 is everything copied —
// the secret-guessing heuristics are gone (see `looks_sensitive`). That is a deliberate change in
// exposure and worth stating rather than burying: a password copied from a manager now lands on disk
// and stays until it ages out of the cap.
//
// What replaces the guessing is the user saying so: **Super+C copies without recording**, so the
// content reaches the clipboard and never reaches this file. A decision beats a prediction, and it
// fails in the safe direction — forgetting to use it loses privacy, whereas the old heuristic could
// silently drop a six-digit order number and never say why.
//
// The file is 0600, which is the remaining mitigation and not a large one.
const STORE_CAP_BYTES: usize = 512 * 1024;

fn store_path() -> std::path::PathBuf {
    crate::protocol::state_dir().join("clipboard-history.json")
}

/// Read the saved history back.
///
/// Entries whose image file has gone are dropped: `ImageInfo` holds a *path*, not pixels, so a
/// restored entry pointing at a file that no longer exists would be a row that looks fine and does
/// nothing when clicked. A missing row is better than a lying one.
fn load_history() -> VecDeque<Entry> {
    let Ok(body) = std::fs::read_to_string(store_path()) else {
        return VecDeque::new();
    };
    let all: Vec<Entry> = serde_json::from_str(&body).unwrap_or_default();
    all.into_iter()
        .filter(|e| match &e.image {
            Some(i) => std::path::Path::new(&i.path).exists(),
            None => true,
        })
        .collect()
}

/// Write the history out, newest first, oldest dropped to fit `STORE_CAP_BYTES`.
///
/// The cap is on *bytes*, not entries, because `MAX_HISTORY` is 200 and an entry may carry 64 KB of
/// text plus 256 KB of HTML — a naive write could be a dozen megabytes on every copy. Pinned entries
/// are kept regardless of the budget: a pin is the user saying "this one matters".
fn save_history(h: &VecDeque<Entry>) {
    let mut keep: Vec<Entry> = Vec::new();
    let mut used = 0usize;
    for e in h.iter() {
        let cost = e.text.len() + e.html.as_ref().map_or(0, |s| s.len()) + 128;
        if !e.pinned && used + cost > STORE_CAP_BYTES {
            continue;
        }
        used += cost;
        keep.push(e.clone());
    }

    let p = store_path();
    if let Some(d) = p.parent() {
        if std::fs::create_dir_all(d).is_err() {
            return;
        }
    }
    let Ok(body) = serde_json::to_string(&keep) else { return };

    // Temp-then-rename, as every other store here does: a history truncated by a crash mid-write
    // would lose the whole record rather than one entry.
    let tmp = p.with_extension("json.tmp");
    let Ok(mut f) = std::fs::File::create(&tmp) else { return };

    // 0600 before anything is written. The voice history next door relies on umask; this file holds
    // whatever the user last copied, so it states the mode rather than inheriting one.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    }

    use std::io::Write as _;
    if f.write_all(body.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

impl ClipboardPlugin {
    pub fn new(peers: Arc<Sessions>) -> Self {
        // Restored from disk, so a reboot or an upgrade no longer empties the menu.
        Self::with_history(peers, load_history())
    }

    /// The same plugin with a history handed in rather than read from disk.
    ///
    /// Exists for tests. `new()` loading the real `clipboard-history.json` made every test that
    /// counts entries pass only on a machine that had never copied anything: the echo test asserted
    /// `history.len() == 1` and saw 91 on a desktop in daily use. The test was already careful never
    /// to *touch* the clipboard; the state it did not think about was the one on disk.
    fn with_history(peers: Arc<Sessions>, history: VecDeque<Entry>) -> Self {
        Self {
            history: RwLock::new(history),
            peers,
            bridge: std::sync::atomic::AtomicBool::new(false),
            capture_enabled: std::sync::atomic::AtomicBool::new(false),
            phone_note: RwLock::new(None),
            holder: tokio::sync::Mutex::new(None),
        }
    }
}

/// Is this rich content just a copy made on this laptop coming back from the phone?
///
/// True when the newest thing in the history is the same text, captured here. That is a stronger
/// statement than it looks: the front of the history being a local copy of exactly this text means
/// nothing else has been copied since, so the desktop clipboard still holds it — and rewriting the
/// clipboard with what it already contains is pure cost. It was also visible cost, since every rewrite
/// creates a new clipboard owner.
///
/// Images are excluded because an image entry's `text` is a human-readable label, not content, and two
/// screenshots can share a label.
///
/// The deliberate trade: if the user copies some text here and then separately copies the *same* text on
/// the phone with formatting and sends it over, the HTML is stored in the history but not put on this
/// clipboard. What they would paste is identical text, without the formatting. A silent screen is worth
/// more than that.
fn is_local_echo(front: Option<&Entry>, text: &str) -> bool {
    front.is_some_and(|e| e.source == "laptop" && e.image.is_none() && e.text == text)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The only thing refused outright: nothing at all.
///
/// **The secret-guessing heuristics were removed 2026-09-10, at the user's request.** They used to
/// refuse anything 6-8 digits (a one-time code) or starting `sk-` / `ghp_` / `AKIA` / `-----BEGIN`.
/// Two reasons they were the wrong shape, and the user named the better one:
///
///  1. They guessed, and guessing cuts both ways. A six-digit order number was silently dropped,
///     while an ordinary password out of a password manager matched nothing and was kept. Neither
///     the user nor the code could tell you which had just happened.
///  2. The user, not a regex, knows which copy is secret. So there is now an explicit way to say so
///     — **Super+C copies without recording** — which is a decision rather than a prediction.
///
/// What remains is a check for emptiness, which is not a secrecy judgement: an empty entry is a row
/// that shows nothing and pastes nothing.
fn looks_sensitive(text: &str) -> Option<&'static str> {
    if text.trim().is_empty() {
        return Some("empty");
    }
    None
}

impl ClipboardPlugin {
    /// Single entry point for clipboard text from any source.
    ///
    /// Returns true if it was stored. Dedup is against the most recent entry only:
    /// re-copying the same thing is common and should not fill the list, but the same
    /// value returning later is legitimately a new event.
    pub fn ingest(&self, text: &str, source: &str) -> bool {
        if text.len() > MAX_ENTRY_BYTES {
            tracing::debug!(bytes = text.len(), "clipboard entry too large; not stored");
            return false;
        }
        if let Some(why) = looks_sensitive(text) {
            tracing::info!(%source, "clipboard entry not stored: {why}");
            return false;
        }
        let mut h = match self.history.write() {
            Ok(h) => h,
            Err(_) => return false,
        };
        if h.front().is_some_and(|e| e.text == text) {
            return false;
        }
        h.push_front(Entry {
            text: text.to_string(),
            at: now(),
            source: source.to_string(),
            pinned: false,
            image: None,
            html: None,
        });
        // Never evict a pinned entry; drop the oldest unpinned one instead.
        while h.len() > MAX_HISTORY {
            if let Some(pos) = h.iter().rposition(|e| !e.pinned) {
                h.remove(pos);
            } else {
                break;
            }
        }
        tracing::info!(%source, chars = text.chars().count(), "clipboard stored");
        drop(h);   // release before touching the disk; see `persist`
        self.persist();
        true
    }

    /// Store rich content and put it on the local clipboard, offering both flavours.
    ///
    /// Separate from `ingest` because the clipboard write is different: `wl-copy` can only offer one MIME
    /// type per invocation, so both flavours together need a live clipboard owner —
    /// `tools/orbit-clip-rich.py`, which this keeps alive as one holder rather than starting a new one
    /// per copy. See its header for why that distinction is the difference between a silent clipboard
    /// and a flickering screen.
    pub async fn ingest_rich(&self, text: &str, html: &str, source: &str) -> bool {
        if text.len() > MAX_ENTRY_BYTES || html.len() > MAX_HTML_BYTES {
            tracing::debug!(
                text = text.len(),
                html = html.len(),
                "rich clipboard entry too large; storing the plain text only"
            );
            return self.ingest(text, source);
        }
        if let Some(why) = looks_sensitive(text) {
            tracing::info!(%why, "not storing a sensitive clipboard value");
            return false;
        }

        // The phone handing our own copy straight back to us.
        //
        // This is the common case, not an edge case, and it used to be the flicker: copy on the laptop,
        // the extension captures it, we forward it, the phone puts it on *its* clipboard, the phone's
        // own watcher reports it back — now with an HTML flavour attached, so the plain dedup above did
        // not catch it — and we dutifully rewrote this laptop's clipboard with the text it already held.
        // Every rewrite is a fresh clipboard owner, and on Wayland that used to mean a window being
        // mapped and focus churning. Nothing is gained by it: the text is already there, that is where
        // it was read from.
        //
        // The HTML is still worth keeping, so it is attached to the entry that is already at the front
        // instead of pushing a duplicate.
        if is_local_echo(
            self.history.read().unwrap_or_else(|e| e.into_inner()).front(),
            text,
        ) {
            let mut h = self.history.write().unwrap_or_else(|e| e.into_inner());
            if let Some(front) = h.front_mut() {
                if front.html.is_none() {
                    front.html = Some(html.to_string());
                }
            }
            tracing::info!(
                %source,
                chars = text.chars().count(),
                "rich echo of a copy made here: html kept, the desktop clipboard left alone"
            );
            return false;
        }

        {
            let mut h = self.history.write().unwrap_or_else(|e| e.into_inner());
            if h.front().is_some_and(|e| e.text == text && e.html.as_deref() == Some(html)) {
                return false;
            }
            h.push_front(Entry {
                text: text.to_string(),
                at: now(),
                source: source.to_string(),
                pinned: false,
                image: None,
                html: Some(html.to_string()),
            });
            while h.len() > MAX_HISTORY {
                if let Some(pos) = h.iter().rposition(|e| !e.pinned) {
                    h.remove(pos);
                } else {
                    break;
                }
            }
        }

        // Rich write, then verified where verification means anything, then fallen back on.
        //
        // Which check applies depends on how the holder took the clipboard, and the difference is not a
        // detail:
        //
        // * On the **X11 backend** — an XWayland client, which is what the holder normally is — the X
        //   server grants selection ownership outright to a client with a window, mapped or not, focused
        //   or not. `set_content` succeeding *is* the answer, and Mutter republishes it to Wayland
        //   clients with both flavours intact. Verified by reading it back with `wl-paste` while
        //   developing this; not re-verified per copy, because reading it back costs a focus transition
        //   and that is the bug.
        // * On the **Wayland fallback** the holder cannot be trusted: GTK's `set_content` returns true
        //   and `is_local` reads true even when Mutter refuses the offer, because Mutter ignores a
        //   `set_selection` whose serial is not newer than the current owner's. Measured. So that path is
        //   checked by reading the clipboard back, and when it did not take the plain text goes on
        //   instead, so the user gets *something* rather than silently keeping whatever was there.
        let verified = match self.put_rich_on_clipboard(text, html).await {
            Ok(backend) if backend == "x11" => true,
            Ok(_) => self.html_via_wl_paste().await.as_deref() == Some(html),
            Err(e) => {
                tracing::debug!("the rich clipboard holder failed: {e}");
                false
            }
        };
        if verified {
            tracing::debug!("rich clipboard write taken");
        } else {
            tracing::info!(
                "rich content is in the history, but the desktop clipboard has the plain text only \
                 — no XWayland holder was available, and a plain Wayland client may only own the \
                 selection while it is focused"
            );
            if let Err(e) = self.put_plain_on_clipboard(text).await {
                tracing::warn!("could not set the clipboard at all: {e}");
            }
        }
        tracing::info!(%source, chars = text.chars().count(), html = html.len(), "rich clipboard stored");
        self.persist();
        true
    }

    /// Hand both flavours to the clipboard holder. Returns which backend took it.
    async fn put_rich_on_clipboard(&self, text: &str, html: &str) -> Result<String, String> {
        let dir = dirs_cache().join("clipboard");
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let html_path = dir.join("rich.html");
        let text_path = dir.join("rich.txt");
        tokio::fs::write(&html_path, html)
            .await
            .map_err(|e| format!("cannot write the html flavour: {e}"))?;
        tokio::fs::write(&text_path, text)
            .await
            .map_err(|e| format!("cannot write the text flavour: {e}"))?;

        // The payload goes through files rather than the pipe on purpose: an HTML flavour is routinely
        // several KB and the protocol stays one short line per message, which keeps framing trivial and
        // keeps a large paste from ever half-filling a pipe.
        let v = self
            .holder_request(
                serde_json::json!({
                    "op": "offer",
                    "text": text_path.to_string_lossy(),
                    "html": html_path.to_string_lossy(),
                }),
                "offer",
            )
            .await?;
        if v["ok"].as_bool().unwrap_or(false) {
            Ok(v["backend"].as_str().unwrap_or("unknown").to_string())
        } else {
            Err(v["error"]
                .as_str()
                .unwrap_or("the holder could not take the clipboard")
                .to_string())
        }
    }

    /// Send one request to the holder and wait for its reply, starting or restarting it as needed.
    ///
    /// Serialised by the mutex, because the holder answers one line per request and two callers sharing
    /// a pipe would read each other's answers. Held across the await deliberately: the lock *is* the
    /// framing.
    async fn holder_request(
        &self,
        req: serde_json::Value,
        want: &str,
    ) -> Result<serde_json::Value, String> {
        let mut guard = self.holder.lock().await;
        // Twice, and no more: once for the holder that is already there, once for a replacement if that
        // one turned out to be dead. A holder that fails twice in a row is a real failure and the caller
        // has a `wl-paste`/`wl-copy` fallback for exactly that.
        let mut last = String::new();
        for attempt in 0..2 {
            if guard.is_none() {
                match HolderProc::spawn().await {
                    Ok(h) => {
                        tracing::info!(backend = %h.backend, "clipboard holder started");
                        *guard = Some(h);
                    }
                    Err(e) => return Err(e),
                }
            }
            let holder = guard.as_mut().expect("just filled");
            match holder.request(&req, want).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    // Whatever went wrong, this holder is no longer trustworthy — a half-read reply
                    // would desynchronise every later request. Dropping it kills the process and closes
                    // its stdin, which is also how it knows to exit.
                    *guard = None;
                    if attempt == 0 {
                        tracing::info!("the clipboard holder stopped answering ({e}); starting another");
                    }
                    last = e;
                }
            }
        }
        Err(last)
    }

    /// Put plain text on the clipboard through the holder, falling back to `wl-copy`.
    ///
    /// The same offer op with no HTML path. Worth routing here rather than shelling out: `wl-copy` costs
    /// two focus transitions per call — measured — and this path runs for every piece of text arriving
    /// from the phone.
    async fn put_plain_on_clipboard(&self, text: &str) -> Result<(), String> {
        let dir = dirs_cache().join("clipboard");
        let via_holder = async {
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            let text_path = dir.join("plain.txt");
            tokio::fs::write(&text_path, text)
                .await
                .map_err(|e| format!("cannot write the text flavour: {e}"))?;
            let v = self
                .holder_request(
                    serde_json::json!({"op": "offer", "text": text_path.to_string_lossy()}),
                    "offer",
                )
                .await?;
            // Only the X11 backend is trusted unverified, for the reason given in `ingest_rich`: on
            // Wayland a `true` here means only that GTK believes it.
            if v["ok"].as_bool().unwrap_or(false) && v["backend"].as_str() == Some("x11") {
                Ok(())
            } else {
                Err(v["error"]
                    .as_str()
                    .unwrap_or("the holder could not take the clipboard")
                    .to_string())
            }
        };
        match via_holder.await {
            Ok(()) => Ok(()),
            Err(e) => {
                tracing::debug!("the holder could not take the plain text ({e}); using wl-copy");
                put_plain_with_wl_copy(text).await
            }
        }
    }

    /// The `text/html` flavour on the local clipboard, if there is one.
    ///
    /// Asked of the long-lived holder first, and this is where most of the flicker went. This runs on
    /// *every* copy made on this laptop, to find out whether there is an HTML flavour worth forwarding —
    /// and the `wl-paste` implementation below costs one focus transition per invocation, of which it
    /// makes two. Measured with a window watching its own `is-active`: two blips per copy, every copy,
    /// which is exactly what the user described as the components of their editor blinking. An X11 client
    /// reads the selection without focus and without a surface, so through the holder it costs none.
    pub async fn local_html(&self) -> Option<String> {
        match self
            .holder_request(serde_json::json!({"op": "read"}), "read")
            .await
        {
            Ok(v) => {
                let html = v["html"].as_str().unwrap_or_default().to_string();
                return (!html.trim().is_empty() && html.len() <= MAX_HTML_BYTES).then_some(html);
            }
            Err(e) => {
                // Falling through to `wl-paste` rather than giving up: one flicker is better than
                // silently forwarding plain text when there was formatting to carry.
                tracing::debug!("reading the clipboard through the holder failed ({e}); using wl-paste");
            }
        }
        self.html_via_wl_paste().await
    }

    /// `local_html`'s fallback, for a session with no holder: two `wl-paste` calls, two focus blips.
    async fn html_via_wl_paste(&self) -> Option<String> {
        let types = tokio::process::Command::new("wl-paste")
            .arg("--list-types")
            .output()
            .await
            .ok()?;
        if !String::from_utf8_lossy(&types.stdout)
            .lines()
            .any(|l| l.trim() == "text/html")
        {
            return None;
        }
        let out = tokio::process::Command::new("wl-paste")
            .args(["--type", "text/html"])
            .output()
            .await
            .ok()?;
        let html = String::from_utf8_lossy(&out.stdout).to_string();
        (!html.trim().is_empty() && html.len() <= MAX_HTML_BYTES).then_some(html)
    }

    /// Take the image currently on the local clipboard and write it to a file.
    ///
    /// Returns the path and its mime type, or an explanation. Images are handled on demand rather
    /// than watched like text: a clipboard image is routinely several megabytes, and copying a
    /// screenshot should not silently push a few MB at the phone. Text is small enough to sync
    /// automatically; images are not, so they are asked for.
    pub async fn image_from_local_clipboard(&self) -> Result<(std::path::PathBuf, String), String> {
        let types = tokio::process::Command::new("wl-paste")
            .arg("--list-types")
            .output()
            .await
            .map_err(|e| format!("cannot run wl-paste (is wl-clipboard installed?): {e}"))?;
        let listed = String::from_utf8_lossy(&types.stdout);
        // Prefer PNG: it is lossless and what nearly everything offers. Otherwise take the first
        // image type on offer rather than insisting.
        let mime = listed
            .lines()
            .map(str::trim)
            .find(|l| *l == "image/png")
            .or_else(|| listed.lines().map(str::trim).find(|l| l.starts_with("image/")))
            .ok_or_else(|| {
                let have: Vec<&str> = listed.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
                if have.is_empty() {
                    "the clipboard is empty".to_string()
                } else {
                    format!("the clipboard holds no image — it offers: {}", have.join(", "))
                }
            })?
            .to_string();

        let out = tokio::process::Command::new("wl-paste")
            .arg("--type")
            .arg(&mime)
            .output()
            .await
            .map_err(|e| format!("cannot read the clipboard: {e}"))?;
        if out.stdout.is_empty() {
            return Err(format!("the clipboard offered {mime} but produced no data"));
        }

        let dir = dirs_cache().join("clipboard");
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let ext = mime.rsplit('/').next().unwrap_or("png");
        // Named by content hash, so copying the same image twice does not accumulate files and a
        // resend reuses the identical path.
        let mut h = Sha256::new();
        h.update(&out.stdout);
        let digest = h.finalize();
        let path = dir.join(format!("{}.{ext}", hex8(&digest)));
        tokio::fs::write(&path, &out.stdout)
            .await
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok((path, mime))
    }

    /// Record an image that arrived on the clipboard, and put it on the local clipboard.
    ///
    /// Images do not go through `ingest`: that path is built around comparing and de-duplicating
    /// text, applies a 64 KB ceiling that every screenshot exceeds, and runs the sensitive-value
    /// check, which is meaningless for pixels.
    pub async fn ingest_image(&self, path: &Path, mime: &str, source: &str) -> Result<(), String> {
        let meta = tokio::fs::metadata(path)
            .await
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let bytes = meta.len();
        let (width, height) = probe_dimensions(path).await;

        // Put it on the actual clipboard. `wl-copy` has to outlive this call — a Wayland clipboard
        // owner must stay alive to serve the data when something pastes — so it is deliberately
        // spawned and not awaited. `--foreground` would block us; without it wl-copy forks and
        // holds the selection itself, which is exactly the behaviour wanted here.
        let data = tokio::fs::read(path)
            .await
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let mut child = tokio::process::Command::new("wl-copy")
            .arg("--type")
            .arg(mime)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot run wl-copy: {e}"))?;
        if let Some(mut si) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            si.write_all(&data)
                .await
                .map_err(|e| format!("cannot hand the image to wl-copy: {e}"))?;
            si.shutdown().await.ok();
        }

        let label = match (width, height) {
            (Some(w), Some(h)) => format!("[image {w}x{h} {}, {} KB]", short_mime(mime), bytes / 1024),
            _ => format!("[image {}, {} KB]", short_mime(mime), bytes / 1024),
        };
        {
            let mut h = self.history.write().unwrap_or_else(|e| e.into_inner());
            h.push_front(Entry {
                text: label.clone(),
                at: now(),
                source: source.to_string(),
                pinned: false,
                html: None,
                image: Some(ImageInfo {
                    path: path.display().to_string(),
                    mime: mime.to_string(),
                    bytes,
                    width,
                    height,
                }),
            });
            while h.len() > MAX_HISTORY {
                if let Some(pos) = h.iter().rposition(|e| !e.pinned) {
                    h.remove(pos);
                } else {
                    break;
                }
            }
        }
        tracing::info!(%source, %label, "clipboard image stored and put on the clipboard");
        self.persist();
        Ok(())
    }

    /// `source` is `"laptop"` for locally captured text and a device id for text off the
    /// wire. Excluding the source is what stops a two-peer setup ping-ponging the same
    /// value forever — receiver-side dedup hides the symptom but not the traffic, and
    /// traffic is exactly what §4 is trying to account for.
    pub async fn ingest_and_forward(&self, text: &str, source: &str) -> bool {
        let stored = self.ingest(text, source);
        if !stored {
            return false;
        }
        // Text from a peer has to be put on this desktop's clipboard, or it never arrives anywhere the
        // user can paste from.
        //
        // This was missing, and the symptom was a very specific kind of confusing: "Send to laptop" on
        // the phone filled Orbit's history but Ctrl-V still pasted whatever was there before, and
        // clicking the item in Orbit's own history dropdown *did* work — because that path calls the
        // clipboard writer and this one did not. So the feature looked half-connected rather than broken,
        // which is why it read as a mystery instead of a bug.
        //
        // `ingest_rich` already wrote to the clipboard on its side; only the plain path did not, and the
        // plain path is the one the phone uses, since it sends no HTML flavour.
        //
        // Not done when the text came from here: it is already on the clipboard, that is where it was
        // read from, and rewriting it would be a write for nothing.
        //
        // This cannot loop back to the phone. The local clipboard watcher will see this write and call
        // `ingest` with source "laptop", but `ingest` refuses text that already sits at the front of the
        // history — which this text now does — so it returns false and nothing is forwarded.
        if source != "laptop" {
            if let Err(e) = self.put_plain_on_clipboard(text).await {
                // Reported at info, not debug: the history entry will exist either way, so a silent
                // failure here is exactly the state that was so hard to diagnose.
                tracing::info!(%source, "could not put the peer's text on the clipboard: {e}");
            } else {
                tracing::debug!(%source, chars = text.chars().count(), "peer text placed on the clipboard");
            }
        }
        // Carry the rich flavour when the *local* clipboard has one and this text came from here. Not for
        // text arriving from a peer: that peer already sent whatever flavours it had, and re-reading the
        // local clipboard would attach HTML belonging to whatever was copied before.
        let html = if source == "laptop" {
            self.local_html().await
        } else {
            None
        };
        let mut body = serde_json::json!({
            "op": "text",
            "text": text,
            "at": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        });
        if let Some(h) = html {
            body["html"] = serde_json::json!(h);
        }
        let pkt = Packet::Plugin { plugin: "clipboard".into(), body };
        let n = if source == "laptop" {
            self.peers.broadcast(pkt).await
        } else {
            self.peers.broadcast_except(source, pkt).await
        };
        tracing::debug!(peers = n, %source, "clipboard forwarded");
        true
    }

    pub fn set_bridge(&self, present: bool, capture_enabled: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        self.bridge.store(present, Relaxed);
        self.capture_enabled.store(capture_enabled, Relaxed);
    }

    pub fn bridge_connected(&self) -> bool {
        self.bridge.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn capture_enabled(&self) -> bool {
        self.capture_enabled.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// What the phone said about its own capture limits, if it has said anything.
    ///
    /// `None` from a phone too old to send `op:"limits"`, and also from one running Android 9 or
    /// earlier, where a background clipboard read genuinely worked and there is nothing to
    /// explain.
    /// Why capturing *this* laptop's clipboard is not working, if it is not.
    ///
    /// **Separate from [`Self::phone_note`], and the separation is what made a real problem invisible.**
    /// Both reasons were already collected — but only by `probe`, so they surfaced in
    /// `orbitctl plugins` and not in `orbitctl clipboard`, which is where anyone debugging the
    /// clipboard actually looks. Someone doing that saw the Android note explaining the
    /// *phone → laptop* restriction, reasonably concluded that laptop → phone should work, and had no
    /// way to discover that local capture was switched off.
    ///
    /// That happened, on 2026-09-07: `clipboard-sync` had been off since Clipboard Indicator was
    /// installed — and Clipboard Indicator has since been uninstalled, so the guard outlived its
    /// cause by weeks with nothing pointing at it.
    pub fn local_note(&self) -> Option<String> {
        if !self.bridge_connected() {
            return Some(
                "copying on this laptop is not being captured: the Orbit Shell extension has not \
                 registered. Check `gnome-extensions info orbit@rohit.local`."
                    .to_string(),
            );
        }
        if !self.capture_enabled() {
            return Some(
                "copying on this laptop is not being captured: clipboard sync is switched off in \
                 Orbit's settings. Turn it on with `gsettings --schemadir \
                 ~/.local/share/gnome-shell/extensions/orbit@rohit.local/schemas set \
                 org.gnome.shell.extensions.orbit clipboard-sync true`, or in Barycentre under \
                 This desktop. It defaults off only because a second clipboard manager would feed \
                 it in a loop."
                    .to_string(),
            );
        }
        None
    }

    pub fn phone_note(&self) -> Option<String> {
        self.phone_note.read().ok().and_then(|n| n.clone())
    }

    pub fn history(&self) -> Vec<Entry> {
        self.history.read().map(|h| h.iter().cloned().collect()).unwrap_or_default()
    }

    pub fn latest(&self) -> Option<Entry> {
        self.history.read().ok().and_then(|h| h.front().cloned())
    }

    /// Write the history to disk.
    ///
    /// Takes the read lock itself and is called *after* a mutation has released the write lock, so
    /// disk I/O never happens while a writer is held — a copy landing mid-write would otherwise wait
    /// on the filesystem.
    fn persist(&self) {
        if let Ok(h) = self.history.read() {
            save_history(&h);
        }
    }

    pub fn set_pinned(&self, index: usize, pinned: bool) -> bool {
        let changed = {
            let Ok(mut h) = self.history.write() else { return false };
            match h.get_mut(index) {
                Some(e) => {
                    e.pinned = pinned;
                    true
                }
                None => false,
            }
        };
        // Only on a real change: an out-of-range index should not rewrite the file.
        if changed {
            self.persist();
        }
        changed
    }

    pub fn clear(&self) -> usize {
        let removed = {
            let Ok(mut h) = self.history.write() else { return 0 };
            let before = h.len();
            h.retain(|e| e.pinned);   // clearing keeps pins, which is what people expect
            before - h.len()
        };
        // Always, even when nothing was removed: "clear" must leave the file matching the list, or a
        // reboot would resurrect what the user just cleared.
        self.persist();
        removed
    }
}

#[async_trait::async_trait]
impl Plugin for ClipboardPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "clipboard",
            display_name: "Clipboard",
            description: "Clipboard history and sync. Capture happens in the Shell \
                          extension because Meta.Selection lives only there (§1.1).",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &["GNOME Shell extension connected, for capture"],
        }
    }

    async fn cost(&self) -> PluginCost {
        // A clipboard event is one small packet. Idle cost is genuinely zero: capture is
        // driven by Meta.Selection's owner-changed signal, not a poll (§1.1).
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 4_096,
            laptop_rss_bytes: (MAX_HISTORY * 512) as u64, // rough upper bound of the ring
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Collected rather than returned from the first failing check. These are two independent
        // limitations pointing in opposite directions — the extension is about capturing *this*
        // laptop's clipboard, the phone note is about the phone→laptop direction — and returning
        // only the first meant the phone's constraint was never reported at all. Worse, both of
        // the old reasons opened by asserting "phone→laptop sync and history work", which was
        // measured false on 2026-08-21: the phone's capture ran from `onResume`, before its window
        // had input focus, so Android refused every read and nothing was ever sent.
        let mut reasons: Vec<String> = Vec::new();
        if !self.bridge_connected() {
            reasons.push(
                "capturing *this* laptop's clipboard needs the Orbit Shell extension, which \
                 has not registered — check `gnome-extensions info orbit@rohit.local`"
                    .to_string(),
            );
        } else if !self.capture_enabled() {
            reasons.push(
                "local capture is switched off in Orbit settings, because Clipboard Indicator \
                 is installed and two clipboard owners feed each other in a loop. Disable that \
                 extension, then enable clipboard sync in Orbit preferences."
                    .to_string(),
            );
        }
        if let Some(note) = self.phone_note() {
            reasons.push(note);
        }
        if reasons.is_empty() {
            PluginState::Ready
        } else {
            PluginState::Degraded { reason: reasons.join(" Also: ") }
        }
    }

    async fn snapshot(&self) -> serde_json::Value {
        let h = self.history();
        serde_json::json!({
            "count": h.len(),
            "latest": h.first(),
            // Cap what crosses D-Bus; the full list is a separate call.
            "recent": h.iter().take(10).collect::<Vec<_>>(),
            // Null until a phone connects and says. Alongside the history on purpose: a snapshot
            // showing entries only ever sourced "laptop" is the exact thing this explains.
            "phone_capture_note": self.phone_note(),
        })
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        // `op` is absent in the shape the first implementation shipped, and phones in the
        // wild still send that. Treating a bare `text` as `op:"text"` is documented in
        // docs/PROTOCOL.md rather than left as an accident.
        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("text");
        // The phone telling us why its side of this is one tap rather than automatic. Stored
        // rather than logged and dropped, because the place it needs to appear is `orbitctl clip`
        // — the exact command someone runs when they notice the history only fills from one end.
        if op == "limits" {
            if let Some(note) = body.get("note").and_then(|v| v.as_str()) {
                let sdk = body.get("sdk").and_then(|v| v.as_u64()).unwrap_or(0);
                tracing::info!(%device_id, sdk, "phone reported its clipboard capture limits");
                if let Ok(mut n) = self.phone_note.write() {
                    *n = Some(note.to_string());
                }
            }
            return;
        }
        if op != "text" {
            tracing::debug!(%op, "clipboard: unknown op");
            return;
        }
        if let Some(text) = body.get("text").and_then(|v| v.as_str()) {
            // `html` is additive and optional, so a phone that does not send it behaves exactly as before.
            match body.get("html").and_then(|v| v.as_str()) {
                Some(html) if !html.trim().is_empty() => {
                    self.ingest_rich(text, html, device_id).await;
                }
                _ => {
                    self.ingest_and_forward(text, device_id).await;
                }
            }
        }
    }
}

/// Where the holder script lives.
///
/// `ORBIT_CLIP_HELPER` overrides it, which is how the tests reach a stub without a display and how a
/// checkout in another directory can be pointed at its own copy.
fn helper_script() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("ORBIT_CLIP_HELPER") {
        return std::path::PathBuf::from(p);
    }
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join("Documents/Arduino/HomeAutoMay-20260603T132205Z-3-001/HomeAutoMay/tools/orbit-clip-rich.py")
}

/// How long the holder gets to answer one request.
///
/// Generous, because the first request also pays for python and GTK starting up, and mean about a
/// clipboard read, which has to round-trip to whichever application currently owns the selection.
const HOLDER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(6);

/// Chatter the holder may emit unasked before the reply — a `changed` notice per selection change.
/// Bounded so a holder stuck announcing changes cannot spin here for ever.
const HOLDER_MAX_SKIPPED: usize = 32;

/// The long-lived clipboard holder: one process, for the life of the daemon.
///
/// **Why one, and why it lives.** A clipboard owner has to be a live client, because the compositor asks
/// the owner for the data at paste time rather than storing a copy. The obvious reading of that is "start
/// an owner per copy", which is what this did, and it is what made the screen flicker: each new owner had
/// to map a window and be given focus before Mutter would grant it the selection, so the focused
/// application repainted as unfocused and then repainted again. One holder that re-offers instead is
/// silent — but only because it runs as an XWayland client, where selection ownership needs no surface
/// and no focus at all. See `tools/orbit-clip-rich.py` for the measurements.
///
/// **Why it cannot leak.** The holder exits when its stdin closes, and its stdin is this pipe, so it
/// cannot outlive the daemon; `kill_on_drop` covers the case where it stops reading. That matters because
/// the previous design left one ~100 MB python process behind for every copy that failed to take the
/// clipboard.
struct HolderProc {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    out: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    /// `"x11"` or `"wayland"` — which decides whether an offer can be trusted without reading it back.
    backend: String,
}

impl HolderProc {
    async fn spawn() -> Result<Self, String> {
        let script = helper_script();
        let mut child = tokio::process::Command::new("python3")
            .arg(&script)
            .arg("--serve")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            // Silenced rather than logged: GTK and PyGObject warn about things this has no say over, and
            // every real failure arrives as a JSON reply on stdout instead.
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start the clipboard holder {}: {e}", script.display()))?;
        // `lines()` on the child's stdout comes from this trait.
        use tokio::io::AsyncBufReadExt;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "the clipboard holder has no stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "the clipboard holder has no stdout".to_string())?;
        let mut holder = HolderProc {
            child,
            stdin,
            out: tokio::io::BufReader::new(stdout).lines(),
            backend: "unknown".into(),
        };
        // It greets before anything else, which doubles as the check that python, GTK and a display are
        // all actually there — the previous design could only discover that per copy.
        let hello = holder.reply("hello").await?;
        if !hello["ok"].as_bool().unwrap_or(false) {
            return Err(hello["error"]
                .as_str()
                .unwrap_or("the clipboard holder could not reach a display")
                .to_string());
        }
        holder.backend = hello["backend"].as_str().unwrap_or("unknown").to_string();
        Ok(holder)
    }

    async fn request(
        &mut self,
        req: &serde_json::Value,
        want: &str,
    ) -> Result<serde_json::Value, String> {
        use tokio::io::AsyncWriteExt;
        let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("cannot write to the clipboard holder: {e}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| format!("cannot flush to the clipboard holder: {e}"))?;
        self.reply(want).await
    }

    /// The next reply of the expected kind, skipping the unsolicited notices in between.
    async fn reply(&mut self, want: &str) -> Result<serde_json::Value, String> {
        for _ in 0..HOLDER_MAX_SKIPPED {
            let line = match tokio::time::timeout(HOLDER_TIMEOUT, self.out.next_line()).await {
                Ok(Ok(Some(l))) => l,
                Ok(Ok(None)) => return Err("the clipboard holder exited".into()),
                Ok(Err(e)) => return Err(format!("cannot read the clipboard holder: {e}")),
                Err(_) => {
                    return Err(format!(
                        "the clipboard holder did not answer within {}s",
                        HOLDER_TIMEOUT.as_secs()
                    ))
                }
            };
            match classify_reply(&line, want) {
                ReplyKind::Wanted(v) => return Ok(v),
                ReplyKind::Skip => continue,
                ReplyKind::Gone(why) => return Err(why),
            }
        }
        Err("the clipboard holder talked past its reply".into())
    }

    /// Only for the tests: whether the process is still there.
    #[cfg(test)]
    fn try_wait(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().ok().flatten()
    }
}

/// What one line from the holder means.
///
/// Split out as a pure function because it is the only part of the protocol with any judgement in it —
/// the holder narrates selection changes whenever they happen, so a reply may not be the next line, and
/// a `bye` means no reply is ever coming.
#[derive(Debug)]
enum ReplyKind {
    Wanted(serde_json::Value),
    Skip,
    Gone(String),
}

fn classify_reply(line: &str, want: &str) -> ReplyKind {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return ReplyKind::Skip;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        // Not fatal on its own: a GTK warning on the wrong stream would look like this, and the reply
        // may still be on its way.
        return ReplyKind::Skip;
    };
    match v["op"].as_str() {
        Some(op) if op == want => ReplyKind::Wanted(v),
        Some("bye") => ReplyKind::Gone(format!(
            "the clipboard holder is exiting: {}",
            v["reason"].as_str().unwrap_or("no reason given")
        )),
        _ => ReplyKind::Skip,
    }
}

/// Put plain text on the clipboard with `wl-copy`.
///
/// The fallback when the holder cannot be reached at all — no python, no GTK, no XWayland. `wl-copy`
/// manages it where a plain Wayland GTK client cannot, because creating a surface and holding the offer
/// is precisely what wl-clipboard exists to do. It is the fallback rather than the default because that
/// surface is not free: two focus transitions per call, measured, which is a visible flicker in the
/// focused window's chrome.
async fn put_plain_with_wl_copy(text: &str) -> Result<(), String> {
    let mut child = tokio::process::Command::new("wl-copy")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run wl-copy: {e}"))?;
    if let Some(mut si) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        si.write_all(text.as_bytes())
            .await
            .map_err(|e| format!("cannot write to wl-copy: {e}"))?;
        si.shutdown().await.ok();
    }
    Ok(())
}

fn short_mime(mime: &str) -> &str {
    mime.rsplit('/').next().unwrap_or(mime)
}

/// Read an image's dimensions from its header.
///
/// Hand-rolled rather than pulling in an image crate, because the only thing needed is a label like
/// "1280x720" and only two formats matter in practice for a clipboard. Returns `(None, None)` for
/// anything it does not recognise, which is a label without a size rather than a failure.
async fn probe_dimensions(path: &Path) -> (Option<u32>, Option<u32>) {
    use tokio::io::AsyncReadExt;
    let Ok(mut f) = tokio::fs::File::open(path).await else {
        return (None, None);
    };
    // Enough for a PNG header and for the early segments of a typical JPEG.
    let mut head = vec![0u8; 64 * 1024];
    let Ok(n) = f.read(&mut head).await else {
        return (None, None);
    };
    head.truncate(n);

    // PNG: an 8-byte signature, then an IHDR chunk whose width and height are big-endian u32 at
    // offsets 16 and 20.
    const PNG_SIG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if head.starts_with(PNG_SIG) && head.len() >= 24 {
        let w = u32::from_be_bytes([head[16], head[17], head[18], head[19]]);
        let h = u32::from_be_bytes([head[20], head[21], head[22], head[23]]);
        return (Some(w), Some(h));
    }

    // JPEG: walk the segment chain to a start-of-frame marker, which carries the dimensions.
    if head.len() > 4 && head[0] == 0xFF && head[1] == 0xD8 {
        let mut i = 2usize;
        while i + 9 < head.len() {
            if head[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = head[i + 1];
            // Standalone markers carry no length field.
            if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
                i += 2;
                continue;
            }
            let len = u16::from_be_bytes([head[i + 2], head[i + 3]]) as usize;
            // SOF0/1/2/3, 5-7, 9-11, 13-15 all carry height then width after one byte of precision.
            let is_sof = matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF);
            if is_sof && i + 9 < head.len() {
                let h = u16::from_be_bytes([head[i + 5], head[i + 6]]) as u32;
                let w = u16::from_be_bytes([head[i + 7], head[i + 8]]) as u32;
                return (Some(w), Some(h));
            }
            if len < 2 {
                break;
            }
            i += 2 + len;
        }
    }
    (None, None)
}

#[cfg(test)]
mod holder_tests {
    use super::*;

    #[test]
    fn a_reply_of_the_expected_kind_is_the_answer() {
        let r = classify_reply(r#"{"op":"offer","ok":true,"backend":"x11"}"#, "offer");
        match r {
            ReplyKind::Wanted(v) => assert_eq!(v["backend"], "x11"),
            other => panic!("expected the reply, got {other:?}"),
        }
    }

    #[test]
    fn the_holder_narrating_a_selection_change_is_not_a_reply() {
        // The whole reason `classify_reply` exists: the holder says `changed` whenever the selection
        // moves, which can land between a request and its answer.
        assert!(matches!(
            classify_reply(r#"{"op":"changed","is_local":false}"#, "offer"),
            ReplyKind::Skip
        ));
    }

    #[test]
    fn noise_on_the_line_is_skipped_rather_than_fatal() {
        // A stray warning is not a protocol failure, and the reply may still be coming.
        assert!(matches!(classify_reply("Gtk-WARNING: something", "read"), ReplyKind::Skip));
        assert!(matches!(classify_reply("   ", "read"), ReplyKind::Skip));
    }

    #[test]
    fn a_goodbye_ends_the_wait_instead_of_timing_out() {
        match classify_reply(r#"{"op":"bye","reason":"stdin closed"}"#, "offer") {
            ReplyKind::Gone(why) => assert!(why.contains("stdin closed"), "{why}"),
            other => panic!("expected the holder to be gone, got {other:?}"),
        }
    }

    /// A stub holder, so the lifecycle can be tested without a display — and without this test taking
    /// over the developer's own clipboard, which a real holder would.
    fn stub(body: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "orbit-clip-stub-{}-{:?}.py",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, body).unwrap();
        path
    }

    const CHATTY_STUB: &str = r#"
import json, sys
print(json.dumps({"op": "hello", "ok": True, "backend": "x11"}), flush=True)
for line in sys.stdin:
    msg = json.loads(line)
    # A notice first, deliberately, so the reader has to skip past it.
    print(json.dumps({"op": "changed", "is_local": False}), flush=True)
    print(json.dumps({"op": msg["op"], "ok": True, "backend": "x11", "echo": msg}), flush=True)
"#;

    #[tokio::test]
    async fn the_holder_is_started_once_and_answers_past_its_own_chatter() {
        let script = stub(CHATTY_STUB);
        std::env::set_var("ORBIT_CLIP_HELPER", &script);
        let Ok(mut holder) = HolderProc::spawn().await else {
            // No python3 here; the feature cannot work either way and there is nothing to assert.
            std::fs::remove_file(&script).ok();
            return;
        };
        assert_eq!(holder.backend, "x11");
        let v = holder
            .request(&serde_json::json!({"op": "offer", "text": "/tmp/x"}), "offer")
            .await
            .expect("the stub answers");
        assert_eq!(v["op"], "offer");
        assert_eq!(v["echo"]["text"], "/tmp/x");
        // Twice, because a holder is reused and a second request must not read the first one's notice.
        let v2 = holder
            .request(&serde_json::json!({"op": "read"}), "read")
            .await
            .expect("the stub answers again");
        assert_eq!(v2["op"], "read");
        std::env::remove_var("ORBIT_CLIP_HELPER");
        std::fs::remove_file(&script).ok();
    }

    #[tokio::test]
    async fn dropping_the_holder_kills_the_process() {
        // The old design leaked a ~100 MB python process per failed copy. A long-lived holder is only
        // acceptable if it reliably goes away, so this is the load-bearing test of that claim.
        let script = stub(CHATTY_STUB);
        std::env::set_var("ORBIT_CLIP_HELPER", &script);
        let Ok(mut holder) = HolderProc::spawn().await else {
            std::fs::remove_file(&script).ok();
            return;
        };
        let pid = holder.child.id().expect("a running child has a pid");
        assert!(holder.try_wait().is_none(), "the stub should still be running");
        drop(holder);
        // `kill_on_drop` reaps asynchronously; a moment of grace, then it must be gone.
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                break;
            }
        }
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "the holder outlived the daemon's handle to it"
        );
        std::env::remove_var("ORBIT_CLIP_HELPER");
        std::fs::remove_file(&script).ok();
    }

    #[tokio::test]
    async fn a_holder_that_cannot_reach_a_display_is_a_failure_not_a_hang() {
        let script = stub(
            "import json\nprint(json.dumps({'op': 'hello', 'ok': False, 'error': 'no display'}))\n",
        );
        std::env::set_var("ORBIT_CLIP_HELPER", &script);
        let e = HolderProc::spawn().await.err();
        if let Some(e) = e {
            assert!(e.contains("no display") || e.contains("cannot start"), "{e}");
        }
        std::env::remove_var("ORBIT_CLIP_HELPER");
        std::fs::remove_file(&script).ok();
    }
}

#[cfg(test)]
mod echo_tests {
    use super::*;

    fn laptop_entry(text: &str) -> Entry {
        Entry {
            text: text.into(),
            at: now(),
            source: "laptop".into(),
            pinned: false,
            image: None,
            html: None,
        }
    }

    #[test]
    fn our_own_copy_returning_from_the_phone_is_an_echo() {
        let e = laptop_entry("hello");
        assert!(is_local_echo(Some(&e), "hello"));
    }

    #[test]
    fn a_different_value_from_the_phone_is_not_an_echo() {
        let e = laptop_entry("hello");
        assert!(!is_local_echo(Some(&e), "something else"));
    }

    #[test]
    fn text_the_phone_originated_is_not_an_echo() {
        let mut e = laptop_entry("hello");
        e.source = "some-phone".into();
        assert!(!is_local_echo(Some(&e), "hello"));
    }

    #[test]
    fn an_image_label_is_never_an_echo() {
        // An image entry's `text` is a label, not content, and two screenshots share labels.
        let mut e = laptop_entry("Screenshot 1280x720");
        e.image = Some(ImageInfo {
            path: "/tmp/x.png".into(),
            mime: "image/png".into(),
            bytes: 1,
            width: None,
            height: None,
        });
        assert!(!is_local_echo(Some(&e), "Screenshot 1280x720"));
    }

    #[test]
    fn an_empty_history_is_not_an_echo() {
        assert!(!is_local_echo(None, "hello"));
    }

    #[tokio::test]
    async fn an_echo_enriches_the_entry_and_never_touches_the_clipboard() {
        // Reaching the clipboard at all would be the bug: this must return before any holder is
        // started, which is also what makes the test safe to run on a real desktop.
        let c = ClipboardPlugin::with_history(Arc::new(Sessions::default()), VecDeque::new());
        assert!(c.ingest("copied here", "laptop"));
        let stored = c.ingest_rich("copied here", "<b>copied here</b>", "some-phone").await;
        assert!(!stored, "an echo is not a new entry");
        let h = c.history();
        assert_eq!(h.len(), 1, "the echo must not add a second entry");
        assert_eq!(h[0].source, "laptop", "provenance stays with the laptop");
        assert_eq!(h[0].html.as_deref(), Some("<b>copied here</b>"), "the html is kept");
    }

}

#[cfg(test)]
mod image_tests {
    use super::*;

    #[tokio::test]
    async fn reads_png_dimensions() {
        // A 3x2 PNG header is enough — probe_dimensions never looks at the pixel data.
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&3u32.to_be_bytes());
        png.extend_from_slice(&2u32.to_be_bytes());
        let dir = std::env::temp_dir().join(format!("orbit-png-{}", std::process::id()));
        tokio::fs::write(&dir, &png).await.unwrap();
        assert_eq!(probe_dimensions(&dir).await, (Some(3), Some(2)));
        tokio::fs::remove_file(&dir).await.ok();
    }

    #[tokio::test]
    async fn unknown_format_is_a_missing_size_not_an_error() {
        let p = std::env::temp_dir().join(format!("orbit-blob-{}", std::process::id()));
        tokio::fs::write(&p, b"not an image at all").await.unwrap();
        assert_eq!(probe_dimensions(&p).await, (None, None));
        tokio::fs::remove_file(&p).await.ok();
    }
}

fn dirs_cache() -> std::path::PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")
        })
        .join("orbit")
}

/// First eight bytes of a digest, hex — enough to name a cache file without being unwieldy.
fn hex8(d: &[u8]) -> String {
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}
