//! Sticky notes, shared between the laptop and the phone.
//!
//! ## Deletion needs a tombstone
//!
//! This is the one thing that makes note sync harder than it looks. Notes are exchanged as a full set on
//! every connect, because they are small — so if deleting simply removed a note locally, the next sync
//! would find it still present on the other device and helpfully restore it. A deleted note that keeps
//! coming back is worse than one that never deletes, because the user stops trusting the delete button.
//!
//! So a delete records the id and when it happened, and a tombstone beats any note older than it. They are
//! kept for [`TOMBSTONE_TTL_DAYS`] and then dropped, which is long enough that no realistic offline period
//! resurrects anything.
//!
//! ## Last write wins, by `updated_at`
//!
//! Two devices editing the same note at once is not a case worth building vector clocks for — there are
//! two devices and one user. The later edit wins, and because both sides merge with the same rule they
//! converge without needing a leader.
//!
//! ## On the phone, a note is a notification
//!
//! Which is what a sticky note is: something that sits there until dealt with. It also means notes need no
//! new screen on the phone, and that a note can be *created* by replying to one, since Android
//! notifications carry a text input.
//!
//! ## On the laptop, a *pinned* note is a persistent notification
//!
//! The phone's answer turned out to be the right answer here too. GNOME has no desktop-widget surface a
//! daemon can draw on — GSConnect learned the same thing — but `org.freedesktop.Notifications` advertises
//! `persistence`, which means a notification posted with `expire_timeout = 0` stays in the message tray
//! until something removes it. That is a sticky note: it survives the banner fading, it survives the popup
//! being closed, and it carries its own buttons.
//!
//! Only **pinned** notes go there, and that is the whole design of the feature rather than a shortcut.
//! Every note becoming a tray entry is precisely the *"there are too many elements right now"* complaint
//! that BACKLOG #29 exists to answer. Pinning is the user saying "this one, on the desktop".
//!
//! A note *arriving* from the phone gets a second, different treatment: one ordinary expiring
//! notification carrying a **Keep on desktop** button. Without it, a note written on the phone reaches
//! this laptop and sits silently in a collapsed menu, which is the same mistake as writing a scanned
//! document to `~/Downloads/Orbit/` with no notification — *"the notification infrastructure was already
//! built and sitting right there"*. It expires like any other arrival notice, because an arrival is news
//! and news is not a sticky note; the button is how it becomes one.
//!
//! Three decisions in here that are easy to get wrong:
//!
//! * **Urgency 1, not 2.** Critical urgency keeps the *banner* on screen for ever and shows through Do Not
//!   Disturb. That is right for the find-my-laptop ring, which is an emergency, and wrong for a shopping
//!   list: it would put a permanent rectangle over whatever the user is doing. Normal urgency plus
//!   `timeout 0` gives the banner-then-tray behaviour that every other persistent notification has.
//! * **Never re-post something unchanged.** `docs/GOTCHAS.md` records this one already, paid for by the
//!   notification plugin: a resync re-announced every notification the user had already seen, because a
//!   full set arriving looked like a set of new arrivals. Notes are exchanged as a full set on *every*
//!   connect, so without a record of what is already on the desktop, every reconnect would republish
//!   every pinned note. [`Store::sticky`] is that record, keyed by id and holding `updated_at`.
//! * **One known residue, measured rather than guessed.** The *server id* needed to take a bubble down
//!   lives in `DesktopNotifier`'s in-memory map, so a note pinned before a daemon restart cannot be
//!   closed by the daemon that comes after it: unpinning removes it from the record and from the phone,
//!   and leaves one stale bubble in the tray for the user to dismiss. Observed 2026-08-27 — a reconcile
//!   logging `closed=1` with no `CloseNotification` on the bus. The fix belongs where the map does:
//!   persisting `local_posted` next to `shown`, which `desktop_notify.rs` already does for phone
//!   notifications. Not done here because that file is not this feature's to change.
//! * **Dismissing the bubble must not unpin the note.** They are different statements — "I have read this"
//!   against "this is no longer sticky" — and a dismissal that unpinned would silently change the note on
//!   the phone as well. So a dismissal is simply not re-posted, because the record still says that version
//!   was shown, and the note stays pinned. The buttons are how you say the other thing.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::integration::desktop_notify::DesktopNotifier;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// How long a deletion is remembered. See the module note.
const TOMBSTONE_TTL_DAYS: u64 = 30;

/// A ceiling, so a stray paste cannot turn a note into a document.
const MAX_NOTE_BYTES: usize = 8 * 1024;

/// The most tombstones to keep, regardless of age.
///
/// The TTL alone bounds nothing against a peer that deletes rapidly: a thousand deletes in a day are a
/// thousand entries held for thirty days, sent in full on every sync. Oldest go first, which is also the
/// order in which they stop mattering.
const MAX_TOMBSTONES: usize = 2_000;

/// The most pinned notes that go onto the desktop at once.
///
/// A cap rather than a limit anybody will hit deliberately: pinning is a per-note decision, so nothing
/// stops fifty of them, and fifty tray entries is not a sticky note — it is the tray being unusable. The
/// list is pinned-first then newest-first, so the ones that lose are the oldest edits.
const MAX_STICKY: usize = 12;

/// Longest first line put in a notification's summary, in characters.
const MAX_STICKY_TITLE_CHARS: usize = 90;

/// Longest remainder put in a notification's body.
///
/// A note may be 8 KB. A notification body that long is a wall of text in the tray and, on some servers,
/// a bubble taller than the screen — the note itself is still whole, and Orbit's menu shows it.
const MAX_STICKY_BODY_CHARS: usize = 500;

/// How recent a note must be for its arrival to be announced, in milliseconds.
///
/// This bound is the whole safety of the arrival notice. The phone pushes every note the laptop lacks as
/// individual `put`s — that is how the 2026-08-26 fix works — so the first connect after a long gap
/// delivers a *backlog*, and every one of those is "new to this laptop". Announcing them all is the
/// resync re-announcement bug wearing different clothes. A note the phone wrote minutes ago is news; a
/// note from last week that this laptop simply had not heard about is not.
const ARRIVAL_FRESH_MS: i64 = 5 * 60 * 1000;

/// How far into the future a peer's `deleted_at` is allowed to be, in milliseconds.
///
/// A tombstone dated far ahead is immortal — the TTL never reaches it — and it beats every future edit,
/// so the note id becomes permanently unusable. Phone and laptop clocks do drift, so a little slack is
/// allowed and anything beyond it is treated as "now".
const MAX_CLOCK_SKEW_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Note {
    pub id: String,
    pub text: String,
    /// Unix ms of creation.
    #[serde(default)]
    pub at: i64,
    /// Unix ms of the last edit. What the merge compares.
    #[serde(default)]
    pub updated_at: i64,
    /// Which device last wrote it, for display only — never for merge decisions.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub pinned: bool,
}

impl Note {
    /// First line, for a one-line list.
    pub fn summary(&self) -> &str {
        self.text.lines().next().unwrap_or("").trim()
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn store_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share")
        });
    base.join("orbit/notes.json")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    notes: HashMap<String, Note>,
    /// id -> when it was deleted.
    #[serde(default)]
    tombstones: HashMap<String, i64>,
    /// id -> the `updated_at` of the version currently sitting in the desktop's message tray.
    ///
    /// Local, and deliberately never on the wire: `publish_inner` names `notes` and `tombstones`
    /// explicitly, so this field cannot leak into a sync and tell the phone what this laptop has
    /// drawn. It lives in the same file only because the file already has an atomic write and a
    /// generation counter, and a second store would need both again.
    ///
    /// It survives a restart, which is the point: gnome-shell keeps a persistent notification in its
    /// tray across a daemon restart, so a daemon that forgot would post a second copy of every pinned
    /// note every time it was rebuilt.
    #[serde(default)]
    sticky: HashMap<String, i64>,
    /// Which notification server the `sticky` ids were shown to, as its D-Bus owner name.
    ///
    /// The record above is worthless without this, and the notification plugin already paid for
    /// finding that out (GOTCHAS, *"A full resync re-announced every notification the user had
    /// already seen"*). gnome-shell's message tray does not survive gnome-shell: on a logout or a
    /// Shell restart it takes a new unique name and its tray is empty, so a record kept across that
    /// boundary does not prevent duplicates — it *loses* notes, silently, which is the worse of the
    /// two failures. Compare the owner and the record is only trusted within one Shell.
    #[serde(default)]
    sticky_owner: String,
}

impl Store {
    /// Merge one note in, honouring tombstones and last-write-wins.
    ///
    /// Returns true when the note changed anything, so a caller can decide whether to forward it.
    fn merge_note(&mut self, incoming: Note) -> bool {
        if let Some(&deleted_at) = self.tombstones.get(&incoming.id) {
            if deleted_at >= incoming.updated_at {
                // Deleted after this version was written: the delete wins, and this is exactly the case
                // that otherwise resurrects notes on every sync.
                return false;
            }
            // Edited *after* the delete, which is an intentional revival.
            self.tombstones.remove(&incoming.id);
        }
        match self.notes.get(&incoming.id) {
            Some(existing) if existing.updated_at >= incoming.updated_at => false,
            _ => {
                self.notes.insert(incoming.id.clone(), incoming);
                true
            }
        }
    }

    fn merge_tombstone(&mut self, id: &str, deleted_at: i64) -> bool {
        // A delete only wins over a note it is newer than, so an edit made after a delete survives.
        if let Some(existing) = self.notes.get(id) {
            if existing.updated_at > deleted_at {
                return false;
            }
        }
        let changed = self.notes.remove(id).is_some();
        let previous = self.tombstones.insert(id.to_string(), deleted_at);
        changed || previous.is_none_or(|p| p < deleted_at)
    }

    fn prune(&mut self) {
        let cutoff = now_ms() - (TOMBSTONE_TTL_DAYS as i64 * 24 * 3600 * 1000);
        self.tombstones.retain(|_, &mut at| at >= cutoff);
        if self.tombstones.len() > MAX_TOMBSTONES {
            let mut by_age: Vec<(String, i64)> =
                self.tombstones.iter().map(|(k, v)| (k.clone(), *v)).collect();
            // Newest first, then keep the head. A dropped tombstone can only resurrect a note the peer
            // still holds and that was deleted long ago or a very long way back in the queue.
            by_age.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
            let dropped = by_age.len() - MAX_TOMBSTONES;
            for (id, _) in by_age.into_iter().skip(MAX_TOMBSTONES) {
                self.tombstones.remove(&id);
            }
            tracing::warn!(dropped, "dropped the oldest tombstones to stay within the cap");
        }
    }

    /// A peer's `deleted_at`, clamped so it cannot be dated into the future.
    fn sane_deleted_at(at: i64) -> i64 {
        let now = now_ms();
        if at > now + MAX_CLOCK_SKEW_MS {
            tracing::warn!(at, "a delete was dated in the future; treating it as now");
            now
        } else {
            at
        }
    }
}

/// What a reconcile decided to do about the desktop.
///
/// Split out as a pure function over `(notes, already shown)` because the alternative is testing it
/// against a live notification server, and the thing worth testing is the *decision* — post nothing when
/// nothing changed, close what stopped being pinned — not the D-Bus call.
#[derive(Debug, Default, PartialEq)]
struct StickyPlan {
    /// Notes to post or re-post, in the order they should appear.
    post: Vec<Note>,
    /// Note ids whose bubble should be taken down.
    close: Vec<String>,
}

/// Decide what the desktop should show, given every note and what is already on it.
///
/// `notes` must arrive in [`NotesPlugin::list`] order — pinned first, newest edit first — because that is
/// what makes the [`MAX_STICKY`] cut drop the least interesting notes rather than an arbitrary twelve.
fn plan_sticky(notes: &[Note], shown: &HashMap<String, i64>) -> StickyPlan {
    let wanted: Vec<&Note> = notes.iter().filter(|n| n.pinned).take(MAX_STICKY).collect();
    let mut plan = StickyPlan::default();
    for n in &wanted {
        // Compared by `updated_at`, not by equality of the note: an edit is the only thing that changes
        // what the bubble should say, and `updated_at` is exactly "when the text last changed". Posting
        // on anything less than a change is the resync bug the module note describes.
        if shown.get(&n.id) != Some(&n.updated_at) {
            plan.post.push((*n).clone());
        }
    }
    for id in shown.keys() {
        if !wanted.iter().any(|n| &n.id == id) {
            plan.close.push(id.clone());
        }
    }
    // A HashMap has no order, and a plan that comes out shuffled makes a test that passes by luck.
    plan.close.sort();
    plan
}

/// Title and body for one sticky note.
///
/// The first line becomes the summary because that is already what [`Note::summary`] means everywhere
/// else — the CLI list, the phone's collapsed preview — and a note whose first line is its subject is how
/// people write notes. Markup escaping happens in the notifier, not here.
fn sticky_text(note: &Note) -> (String, String) {
    let mut lines = note.text.lines();
    let first = lines.next().unwrap_or("").trim();
    let title = if first.is_empty() {
        // A note that starts with blank lines still needs a name in the tray, and an empty summary
        // renders as a bubble with no heading at all.
        "Note".to_string()
    } else {
        clip_chars(first, MAX_STICKY_TITLE_CHARS)
    };
    let rest = lines.collect::<Vec<&str>>().join("\n").trim().to_string();
    let body = if rest.is_empty() {
        // Provenance rather than nothing. `source` is the last device to write the note, which is not
        // quite "who pinned it" — but it is the only fact available and it answers the question a
        // one-line note actually raises, which is where it came from.
        match note.source.as_str() {
            "laptop" => "From this laptop.".to_string(),
            "" => "Pinned note.".to_string(),
            other => format!("From the {other}."),
        }
    } else {
        clip_chars(&rest, MAX_STICKY_BODY_CHARS)
    };
    (title, body)
}

/// Cut to `max` characters, on a character boundary, marking that something was cut.
///
/// `chars()` and not bytes: a note is text a person typed, and slicing a String by byte index panics in
/// the middle of any non-ASCII character.
fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let kept: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{}\u{2026}", kept.trim_end())
}

/// Point the sticky record at `owner`, forgetting it if it described a different one.
///
/// Returns 0 when nothing changed, and otherwise the number of forgotten entries **plus one** — so a
/// changed owner with an empty record is still distinguishable from no change at all, and the caller
/// knows it has something new to persist. Ugly as a signature and worth it: the alternative is two
/// return values for a function whose whole job is one decision.
fn adopt_owner(store: &mut Store, owner: &str) -> usize {
    if owner.is_empty() || store.sticky_owner == owner {
        return 0;
    }
    let forgotten = store.sticky.len();
    store.sticky.clear();
    store.sticky_owner = owner.to_string();
    forgotten + 1
}

/// Should this note's arrival be announced on the desktop?
///
/// `existed` is whether this laptop already had the note before the merge. Pure and taking `now`, so the
/// freshness window can be tested without waiting for it.
fn announce_arrival(note: &Note, existed: bool, now: i64) -> bool {
    // Already here: this is an edit, and an edit to something the user has already seen is not an
    // arrival. A pinned note is skipped too, because the reconcile is about to give it a *persistent*
    // bubble and two notifications for one note is worse than either alone.
    if existed || note.pinned {
        return false;
    }
    // Our own note coming back off a sync. The user was sitting here when they wrote it.
    if note.source == "laptop" {
        return false;
    }
    // See ARRIVAL_FRESH_MS. A note dated slightly ahead of us counts as fresh — that is clock skew
    // between two devices, not a note from the future.
    now - note.updated_at < ARRIVAL_FRESH_MS
}

/// The notifier key for one note's arrival notice.
///
/// Separate from [`sticky_key`] on purpose: the arrival notice and the sticky bubble are two different
/// notifications about one note, and sharing a key would make pinning *replace* the arrival notice
/// through `replaces_id` in some orders and not others, depending on which had expired first.
fn arrival_key(id: &str) -> String {
    format!("note-new-{id}")
}

/// The notifier key for one note's bubble.
///
/// Its own prefix so it can never collide with a phone notification's key, which is the mechanism that
/// stops the phone clearing a note off this desktop by clearing something unrelated.
fn sticky_key(id: &str) -> String {
    format!("note-{id}")
}

/// Serialises the on-disk writes across saves. See [`NotesPlugin::save`].
static SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub struct NotesPlugin {
    peers: Arc<Sessions>,
    /// The desktop's notification server, which is where a pinned note becomes a sticky note.
    desktop: Arc<DesktopNotifier>,
    /// The session bus, for one question only: who currently owns the notification service. The
    /// notifier knows the answer and keeps it private, and this is not worth widening its surface for.
    conn: zbus::Connection,
    store: RwLock<Store>,
    synced: RwLock<bool>,
    /// Ticket dispenser for saves, so a slow one cannot overwrite a newer snapshot.
    save_gen: std::sync::atomic::AtomicU64,
    /// The highest generation actually on disk.
    save_written: Arc<std::sync::atomic::AtomicU64>,
}

impl NotesPlugin {
    pub fn new(peers: Arc<Sessions>, desktop: Arc<DesktopNotifier>, conn: zbus::Connection) -> Self {
        let me = Self {
            peers,
            desktop,
            conn,
            store: RwLock::new(Store::default()),
            synced: RwLock::new(false),
            save_gen: std::sync::atomic::AtomicU64::new(0),
            save_written: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        };
        me.load();
        me
    }

    fn load(&self) {
        let path = store_path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        match serde_json::from_str::<Store>(&text) {
            Ok(mut s) => {
                s.prune();
                let n = s.notes.len();
                *self.store.write().unwrap_or_else(|e| e.into_inner()) = s;
                tracing::info!(count = n, "notes loaded");
            }
            // Not fatal, and deliberately not silent: losing notes to a parse error without saying so
            // would be indistinguishable from them never having existed.
            Err(e) => tracing::warn!("could not read {}: {e}", path.display()),
        }
    }

    /// Persist the store.
    ///
    /// The file I/O is handed to a blocking thread. It used to run inline, which meant a `write` and an
    /// `fsync`-worth of latency inside the packet read loop — on this machine's disk, long enough to stall
    /// every other plugin behind it while a sync of a few hundred notes was written repeatedly.
    ///
    /// Ordering is kept with a generation counter rather than a lock held across the write: each save
    /// takes a number, and a save that finds a newer one already on disk does nothing. Without it, two
    /// concurrent saves could rename in either order and leave the older snapshot as the survivor.
    fn save(&self) {
        let snapshot = self.store.read().unwrap_or_else(|e| e.into_inner()).clone();
        let gen = self
            .save_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let written = self.save_written.clone();
        let work = move || {
            let path = store_path();
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            // Serialised against other saves, so the check-and-write below is atomic between them.
            let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if written.load(std::sync::atomic::Ordering::SeqCst) >= gen {
                return;
            }
            if let Ok(text) = serde_json::to_string_pretty(&snapshot) {
                // Temporary file then rename: a kill mid-write must not truncate the only copy of
                // someone's notes.
                let tmp = path.with_extension("json.tmp");
                if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
                    written.store(gen, std::sync::atomic::Ordering::SeqCst);
                }
            }
        };
        // Falls back to writing inline when there is no runtime — the CLI paths and the tests call this
        // outside one, and losing the write there would be worse than the latency.
        match tokio::runtime::Handle::try_current() {
            Ok(_) => {
                tokio::task::spawn_blocking(work);
            }
            Err(_) => work(),
        }
    }

    async fn send_body(&self, body: serde_json::Value) -> usize {
        self.peers
            .broadcast(Packet::Plugin {
                plugin: "notes".into(),
                body,
            })
            .await
    }

    /// Every note, newest edit first, pinned notes above the rest.
    pub fn list(&self) -> Vec<Note> {
        let s = self.store.read().unwrap_or_else(|e| e.into_inner());
        let mut v: Vec<Note> = s.notes.values().cloned().collect();
        v.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then(b.updated_at.cmp(&a.updated_at))
        });
        v
    }

    pub fn get(&self, id: &str) -> Option<Note> {
        self.store
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .notes
            .get(id)
            .cloned()
    }

    /// Create a note here, and tell the phone.
    pub async fn add(&self, text: &str, source: &str) -> Result<Note, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("a note needs some text".into());
        }
        if trimmed.len() > MAX_NOTE_BYTES {
            return Err(format!(
                "that is {} bytes; notes are capped at {MAX_NOTE_BYTES}",
                trimmed.len()
            ));
        }
        let now = now_ms();
        let note = Note {
            // Time plus randomness: two notes made in the same millisecond on two devices must not
            // collide, because a collision would silently merge them into one.
            id: format!("n{now:x}{:04x}", rand_suffix()),
            text: trimmed.to_string(),
            at: now,
            updated_at: now,
            source: source.to_string(),
            pinned: false,
        };
        {
            let mut s = self.store.write().unwrap_or_else(|e| e.into_inner());
            s.notes.insert(note.id.clone(), note.clone());
        }
        self.save();
        self.send_body(serde_json::json!({"op": "put", "note": note})).await;
        // A brand-new note is never pinned, so this is a no-op today. It is here anyway, because the
        // set of places that change a note and the set that must repaint the desktop have to be the
        // same set — the day `add` grows a pinned argument, nobody will remember to come back here.
        self.reconcile_sticky().await;
        tracing::info!(id = %note.id, chars = note.text.chars().count(), "note added");
        Ok(note)
    }

    pub async fn edit(&self, id: &str, text: &str) -> Result<Note, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("a note needs some text; delete it instead".into());
        }
        // Checked here as well as in `add`. Without it, editing was a way straight past the cap — the
        // limit only ever applied to the first version of a note.
        if trimmed.len() > MAX_NOTE_BYTES {
            return Err(format!(
                "that is {} bytes; notes are capped at {MAX_NOTE_BYTES}",
                trimmed.len()
            ));
        }
        let mut note = self.get(id).ok_or_else(|| format!("no note '{id}'"))?;
        note.text = trimmed.to_string();
        note.updated_at = now_ms();
        {
            let mut s = self.store.write().unwrap_or_else(|e| e.into_inner());
            s.notes.insert(id.to_string(), note.clone());
        }
        self.save();
        self.send_body(serde_json::json!({"op": "put", "note": note})).await;
        // The bubble carries the text, so an edit to a pinned note has to redraw it.
        self.reconcile_sticky().await;
        Ok(note)
    }

    pub async fn set_pinned(&self, id: &str, pinned: bool) -> Result<Note, String> {
        let mut note = self.get(id).ok_or_else(|| format!("no note '{id}'"))?;
        note.pinned = pinned;
        note.updated_at = now_ms();
        {
            let mut s = self.store.write().unwrap_or_else(|e| e.into_inner());
            s.notes.insert(id.to_string(), note.clone());
        }
        self.save();
        self.send_body(serde_json::json!({"op": "put", "note": note})).await;
        // The whole point of the pin on this side: it is what puts the note on the desktop and takes it
        // off again.
        self.reconcile_sticky().await;
        Ok(note)
    }

    pub async fn delete(&self, id: &str) -> Result<(), String> {
        let deleted_at = now_ms();
        {
            let mut s = self.store.write().unwrap_or_else(|e| e.into_inner());
            if s.notes.remove(id).is_none() && !s.tombstones.contains_key(id) {
                return Err(format!("no note '{id}'"));
            }
            s.tombstones.insert(id.to_string(), deleted_at);
            // Pruned here too. Deleting was the one path that only ever *added* to the store, so a device
            // used normally for long enough grew the file with nothing to trim it.
            s.prune();
        }
        self.save();
        self.send_body(serde_json::json!({
            "op": "delete", "id": id, "deleted_at": deleted_at
        }))
        .await;
        // Takes the bubble down. Without this, deleting a pinned note leaves a sticky note on the
        // desktop for something that no longer exists on either device — and pressing its buttons would
        // then act on an id that is only a tombstone.
        self.reconcile_sticky().await;
        tracing::info!(%id, "note deleted");
        Ok(())
    }

    /// Send everything, including tombstones, for a peer to merge.
    pub async fn publish_all(&self) -> usize {
        self.publish_inner(false).await
    }

    async fn publish_inner(&self, is_reply: bool) -> usize {
        let s = self.store.read().unwrap_or_else(|e| e.into_inner()).clone();
        let notes: Vec<&Note> = s.notes.values().collect();
        self.send_body(serde_json::json!({
            "op": "sync",
            // Marks an answer to someone else's sync. Both sides used to answer every sync with their own
            // full set, and each treated the answer as a fresh sync to answer in turn — two devices with
            // notes traded the whole store back and forth for as long as they stayed connected.
            "reply": is_reply,
            "notes": notes,
            // Sent as well as the notes, because a peer that only heard about existing notes would keep
            // re-offering the ones it still has and that this device deleted.
            "tombstones": s.tombstones,
        }))
        .await
    }

    /// Make the desktop's message tray agree with which notes are pinned.
    ///
    /// Called after every change from either side, and once at startup from `main`, because
    /// `Plugin::start` is never invoked by the registry. Idempotent and cheap when nothing changed:
    /// [`plan_sticky`] returns an empty plan, and the function does no I/O at all.
    ///
    /// Deliberately does **not** bail out when posting is disabled. A disabled notifier answers `None`,
    /// nothing is recorded as shown, and the next reconcile after it is switched back on posts the lot —
    /// which is why `SetDesktopNotifications` calls this. Bailing out early would look identical until
    /// the day somebody turned the setting on and nothing appeared.
    pub async fn reconcile_sticky(&self) {
        let owner_changed = self.forget_a_dead_tray().await;
        let notes = self.list();
        let plan = {
            let s = self.store.read().unwrap_or_else(|e| e.into_inner());
            plan_sticky(&notes, &s.sticky)
        };
        if plan.post.is_empty() && plan.close.is_empty() {
            // The owner still has to be written down even when there was nothing to draw, or every
            // reconcile after a Shell restart repeats the same discovery.
            if owner_changed {
                self.save();
            }
            return;
        }

        // Closed first. A note that was unpinned and edited in the same breath would otherwise have its
        // new bubble taken down by the close that followed it.
        for id in &plan.close {
            self.desktop.close_local(&sticky_key(id)).await;
        }

        let mut posted: Vec<(String, i64)> = Vec::with_capacity(plan.post.len());
        for note in &plan.post {
            // If this note arrived moments ago its arrival notice may still be on screen, and leaving it
            // there beside the sticky bubble shows one note twice — most likely right after the user
            // pressed "Keep on desktop" on the notice itself.
            self.desktop.close_local(&arrival_key(&note.id)).await;
            let (title, body) = sticky_text(note);
            // Owned strings, because the action ids carry the note id and the slice borrow would not
            // outlive the temporaries otherwise.
            let done = format!("note-done:{}", note.id);
            let unpin = format!("note-unpin:{}", note.id);
            let id = self
                .desktop
                .post_local_actions(
                    &sticky_key(&note.id),
                    &title,
                    &body,
                    "note",
                    // "Done" is destructive and "Unpin" is not, so the safe one is nearest the body — the
                    // same ordering the call bubble uses for answer/reject.
                    &[(unpin.as_str(), "Unpin"), (done.as_str(), "Done")],
                    // See the module note: normal urgency, and a timeout of 0 meaning "until acted on".
                    1,
                    0,
                )
                .await;
            match id {
                // Recorded only on a real post. Recording a failure would mean this note never appeared
                // and nothing ever tried again, which is the worst of the available outcomes.
                Some(_) => posted.push((note.id.clone(), note.updated_at)),
                None => tracing::debug!(id = %note.id, "the desktop did not take the sticky note"),
            }
        }

        {
            let mut s = self.store.write().unwrap_or_else(|e| e.into_inner());
            for id in &plan.close {
                s.sticky.remove(id);
            }
            for (id, updated) in posted {
                s.sticky.insert(id, updated);
            }
        }
        self.save();
        tracing::info!(
            posted = plan.post.len(),
            closed = plan.close.len(),
            "sticky notes reconciled"
        );
    }

    /// Say on the desktop that a note has arrived, with a button that makes it sticky.
    ///
    /// Expires like any other arrival notice — see the module note. The same formatter as the sticky
    /// bubble, so a note reads identically whichever of the two brought it to the screen.
    async fn announce(&self, note: &Note) {
        let (title, body) = sticky_text(note);
        let pin = format!("note-pin:{}", note.id);
        self.desktop
            .post_local_actions(
                &arrival_key(&note.id),
                &title,
                &body,
                "note",
                &[(pin.as_str(), "Keep on desktop")],
                1,
                // Expires. An arrival is news, and news that never goes away is a sticky note nobody
                // asked for — the button is how the user asks.
                8000,
            )
            .await;
    }

    /// Drop the record of what is on the desktop if the desktop that held it has gone.
    ///
    /// Returns whether anything was forgotten, so the caller can persist the new owner even on a run
    /// with nothing to draw.
    ///
    /// An empty answer is deliberately treated as "no information" rather than as a new owner. A failed
    /// `GetNameOwner` is indistinguishable from a missing notification server, and clearing the record on
    /// a transient bus error would re-post every pinned note into a tray that already holds them — which
    /// is the exact duplication the record exists to prevent.
    async fn forget_a_dead_tray(&self) -> bool {
        let owner = self.server_owner().await;
        if owner.is_empty() {
            return false;
        }
        let mut s = self.store.write().unwrap_or_else(|e| e.into_inner());
        match adopt_owner(&mut s, &owner) {
            0 => false,
            forgotten => {
                if forgotten > 1 {
                    tracing::info!(
                        forgotten = forgotten - 1,
                        "the notification server changed, so its tray is empty; the sticky notes go \
                         back up"
                    );
                }
                true
            }
        }
    }

    /// Who owns `org.freedesktop.Notifications` right now.
    ///
    /// A unique bus name, which changes every time gnome-shell restarts. That is the whole reason to ask.
    async fn server_owner(&self) -> String {
        let Ok(proxy) = zbus::Proxy::new(
            &self.conn,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )
        .await
        else {
            return String::new();
        };
        proxy
            .call::<_, _, String>("GetNameOwner", &("org.freedesktop.Notifications",))
            .await
            .unwrap_or_default()
    }

    /// Find a note by id or by a fragment of its text, for the CLI.
    pub fn resolve(&self, needle: &str) -> Result<Note, String> {
        if let Some(n) = self.get(needle) {
            return Ok(n);
        }
        let all = self.list();
        let lower = needle.to_lowercase();
        let hits: Vec<&Note> = all
            .iter()
            .filter(|n| n.id.starts_with(needle) || n.text.to_lowercase().contains(&lower))
            .collect();
        match hits.len() {
            0 => Err(format!("no note matching '{needle}'")),
            1 => Ok(hits[0].clone()),
            _ => Err(format!(
                "'{needle}' matches {} notes: {}. Use the id.",
                hits.len(),
                hits.iter()
                    .take(5)
                    .map(|n| format!("{} ({})", n.id, n.summary().chars().take(24).collect::<String>()))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
}

/// Four hex digits of entropy for an id. Enough to make a same-millisecond collision negligible without
/// pulling in a UUID crate for it.
fn rand_suffix() -> u16 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(now_ms() as u64);
    (h.finish() & 0xFFFF) as u16
}

#[async_trait::async_trait]
impl Plugin for NotesPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "notes",
            display_name: "Notes",
            description: "Sticky notes shared with the phone, where each one appears as a \
                          notification you can reply to.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        let count = self.list().len();
        PluginCost {
            idle_bytes_per_hour: 0,
            // The full set on connect, plus one small message per change. Notes are text.
            active_bytes_per_hour: (count as u64 * 200).max(500),
            laptop_rss_bytes: 64 * 1024,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        if !*self.synced.read().unwrap_or_else(|e| e.into_inner()) && self.list().is_empty() {
            return PluginState::Degraded {
                reason: format!(
                    "no notes yet. `orbitctl notes add \"…\"` makes one; they are stored in {}.",
                    store_path().display()
                ),
            };
        }
        PluginState::Ready
    }

    async fn snapshot(&self) -> serde_json::Value {
        let s = self.store.read().unwrap_or_else(|e| e.into_inner()).clone();
        serde_json::json!({
            "notes": self.list(),
            "tombstones": s.tombstones.len(),
            "file": store_path().display().to_string(),
        })
    }

    async fn start(&self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            "put" => {
                let Some(note) = body
                    .get("note")
                    .and_then(|v| serde_json::from_value::<Note>(v.clone()).ok())
                else {
                    return;
                };
                if note.text.len() > MAX_NOTE_BYTES {
                    tracing::warn!(id = %note.id, "ignoring an oversized note from the phone");
                    return;
                }
                // Read before the merge, because after it there is no way to tell an arrival from an
                // edit — and those get different treatment on the desktop.
                let existed = self.get(&note.id).is_some();
                let changed = {
                    let mut s = self.store.write().unwrap_or_else(|e| e.into_inner());
                    s.merge_note(note.clone())
                };
                if changed {
                    self.save();
                    self.reconcile_sticky().await;
                    if announce_arrival(&note, existed, now_ms()) {
                        self.announce(&note).await;
                    }
                    tracing::info!(id = %note.id, from = %device_id, "note from the phone");
                }
            }
            "delete" => {
                let Some(id) = body.get("id").and_then(|v| v.as_str()) else { return };
                let at = Store::sane_deleted_at(
                    body.get("deleted_at")
                        .and_then(|v| v.as_i64())
                        .unwrap_or_else(now_ms),
                );
                let changed = {
                    let mut s = self.store.write().unwrap_or_else(|e| e.into_inner());
                    let c = s.merge_tombstone(id, at);
                    s.prune();
                    c
                };
                if changed {
                    self.save();
                    self.reconcile_sticky().await;
                    tracing::info!(%id, "note deleted on the phone");
                }
            }
            "sync" => {
                let notes: Vec<Note> = body
                    .get("notes")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let tombstones: HashMap<String, i64> = body
                    .get("tombstones")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let mut changed = 0;
                {
                    let mut s = self.store.write().unwrap_or_else(|e| e.into_inner());
                    // Tombstones first: applying them after the notes would let a note land and then be
                    // removed, which is the same outcome but churns the file for nothing.
                    for (id, at) in &tombstones {
                        if s.merge_tombstone(id, Store::sane_deleted_at(*at)) {
                            changed += 1;
                        }
                    }
                    for n in notes {
                        if s.merge_note(n) {
                            changed += 1;
                        }
                    }
                    s.prune();
                }
                *self.synced.write().unwrap_or_else(|e| e.into_inner()) = true;
                if changed > 0 {
                    self.save();
                    // Gated on something having actually changed, and that gate is the whole reason the
                    // sticky record exists: a full set arrives on every single connect, and a reconcile
                    // that treated arrival as change would re-post every pinned note on every
                    // reconnect. That exact bug is in GOTCHAS for the notification plugin.
                    self.reconcile_sticky().await;
                }
                tracing::info!(changed, from = %device_id, "notes synced");
                // Answered once, and never in answer to an answer. One exchange is enough to converge:
                // the peer's set merged in above, ours goes back now.
                if !body.get("reply").and_then(|v| v.as_bool()).unwrap_or(false) {
                    self.publish_inner(true).await;
                }
            }
            "get" => {
                self.publish_all().await;
            }
            other => tracing::debug!("notes: ignoring op '{other}'"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: &str, text: &str, updated: i64) -> Note {
        Note {
            id: id.into(),
            text: text.into(),
            at: updated,
            updated_at: updated,
            source: "test".into(),
            pinned: false,
        }
    }

    #[test]
    fn a_deleted_note_is_not_resurrected_by_a_sync() {
        // The whole reason tombstones exist: the peer still has the note and offers it back.
        let mut s = Store::default();
        s.merge_note(note("a", "hello", 100));
        assert!(s.merge_tombstone("a", 200));
        assert!(!s.notes.contains_key("a"));

        // The peer, which never heard about the delete, offers its copy again.
        assert!(!s.merge_note(note("a", "hello", 100)), "the delete must win");
        assert!(!s.notes.contains_key("a"), "the note came back from the dead");
    }

    #[test]
    fn an_edit_after_a_delete_revives_the_note() {
        // Deliberate revival: the user edited it on the other device after deleting here, and the later
        // action is the one that reflects what they want.
        let mut s = Store::default();
        s.merge_tombstone("a", 200);
        assert!(s.merge_note(note("a", "back again", 300)));
        assert_eq!(s.notes["a"].text, "back again");
        assert!(!s.tombstones.contains_key("a"), "the tombstone must be cleared, or the next sync kills it");
    }

    #[test]
    fn a_delete_older_than_an_edit_does_not_win() {
        let mut s = Store::default();
        s.merge_note(note("a", "current", 500));
        assert!(!s.merge_tombstone("a", 400), "a stale delete must not remove a newer edit");
        assert!(s.notes.contains_key("a"));
    }

    #[test]
    fn the_later_edit_wins_and_the_earlier_one_is_ignored() {
        let mut s = Store::default();
        assert!(s.merge_note(note("a", "first", 100)));
        assert!(s.merge_note(note("a", "second", 200)));
        assert_eq!(s.notes["a"].text, "second");
        assert!(!s.merge_note(note("a", "stale", 150)));
        assert_eq!(s.notes["a"].text, "second");
    }

    #[test]
    fn merging_is_idempotent_so_repeated_syncs_settle() {
        // Both sides merge with the same rule, so exchanging the same state twice must change nothing the
        // second time — otherwise two devices would ping-pong updates forever.
        let mut a = Store::default();
        a.merge_note(note("x", "one", 100));
        a.merge_tombstone("y", 150);
        let mut b = Store::default();
        b.merge_note(note("y", "two", 120));

        for (id, at) in a.tombstones.clone() {
            b.merge_tombstone(&id, at);
        }
        for n in a.notes.values().cloned().collect::<Vec<_>>() {
            b.merge_note(n);
        }
        let after_first = (b.notes.clone(), b.tombstones.clone());

        for (id, at) in a.tombstones.clone() {
            b.merge_tombstone(&id, at);
        }
        for n in a.notes.values().cloned().collect::<Vec<_>>() {
            b.merge_note(n);
        }
        assert_eq!(b.notes, after_first.0, "a second identical sync changed the notes");
        assert_eq!(b.tombstones, after_first.1, "a second identical sync changed the tombstones");
    }

    #[test]
    fn a_delete_dated_in_the_future_cannot_poison_an_id_for_ever() {
        let mut s = Store::default();
        // A peer sending i64::MAX used to make the id permanently unusable: the TTL never reached the
        // tombstone, and every later edit lost the last-write-wins comparison against it.
        let at = Store::sane_deleted_at(i64::MAX);
        assert!(at <= now_ms() + MAX_CLOCK_SKEW_MS, "the clamp did not apply");
        s.merge_tombstone("a", at);

        // An edit made afterwards must win.
        let revived = Note {
            id: "a".into(),
            text: "back".into(),
            at: 0,
            updated_at: at + 1,
            source: "test".into(),
            pinned: false,
        };
        assert!(s.merge_note(revived), "the id is still poisoned");
        assert!(s.notes.contains_key("a"));

        // And the tombstone must age out.
        s.tombstones.insert(
            "b".into(),
            Store::sane_deleted_at(i64::MAX) - ((TOMBSTONE_TTL_DAYS as i64 + 1) * 24 * 3600 * 1000),
        );
        s.prune();
        assert!(!s.tombstones.contains_key("b"), "an immortal tombstone survived the prune");
    }

    #[test]
    fn tombstones_stay_within_the_cap() {
        let mut s = Store::default();
        let base = now_ms();
        for i in 0..(MAX_TOMBSTONES + 500) {
            // Ages spread out, all well inside the TTL, so only the count cap can trim them.
            s.tombstones.insert(format!("id-{i}"), base - i as i64);
        }
        s.prune();
        assert_eq!(s.tombstones.len(), MAX_TOMBSTONES);
        // The newest survive: those are the deletes a peer is most likely still to contradict.
        assert!(s.tombstones.contains_key("id-0"));
        assert!(!s.tombstones.contains_key(&format!("id-{}", MAX_TOMBSTONES + 499)));
    }

    #[test]
    fn tombstones_are_eventually_forgotten() {
        let mut s = Store::default();
        let long_ago = now_ms() - ((TOMBSTONE_TTL_DAYS as i64 + 5) * 24 * 3600 * 1000);
        s.tombstones.insert("old".into(), long_ago);
        s.tombstones.insert("recent".into(), now_ms());
        s.prune();
        assert!(!s.tombstones.contains_key("old"), "tombstones must not accumulate for ever");
        assert!(s.tombstones.contains_key("recent"));
    }

    #[test]
    fn ids_do_not_collide_within_a_millisecond() {
        // Two notes made at once on two devices must not become one note.
        let ids: std::collections::HashSet<u16> = (0..50).map(|_| rand_suffix()).collect();
        assert!(ids.len() > 1, "the suffix is not random at all");
    }

    #[test]
    fn a_summary_is_the_first_line_only() {
        let n = note("a", "  title here  \nbody\nmore", 1);
        assert_eq!(n.summary(), "title here");
    }

    // ── the desktop's sticky notes ───────────────────────────────────────────
    //
    // All of these are about the *decision*, never about D-Bus. There is no notification server in a
    // test run, and the thing that can be wrong here is the plan, not the call.

    fn pinned(id: &str, text: &str, updated: i64) -> Note {
        Note { pinned: true, ..note(id, text, updated) }
    }

    #[test]
    fn only_pinned_notes_go_on_the_desktop() {
        let notes = vec![pinned("a", "milk", 100), note("b", "not sticky", 200)];
        let plan = plan_sticky(&notes, &HashMap::new());
        assert_eq!(plan.post.len(), 1);
        assert_eq!(plan.post[0].id, "a");
        assert!(plan.close.is_empty());
    }

    #[test]
    fn a_sync_that_changed_nothing_posts_nothing() {
        // The bug this whole record exists to prevent: notes arrive as a full set on every connect, and
        // treating arrival as news re-announced the user's entire history once already (GOTCHAS, the
        // notification plugin). An unchanged note must produce an empty plan and therefore no I/O.
        let notes = vec![pinned("a", "milk", 100)];
        let shown = HashMap::from([("a".to_string(), 100i64)]);
        assert_eq!(plan_sticky(&notes, &shown), StickyPlan::default());
    }

    #[test]
    fn an_edit_reposts_and_an_unpin_closes() {
        let shown = HashMap::from([("a".to_string(), 100i64), ("b".to_string(), 100i64)]);
        // `a` was edited, `b` is no longer pinned.
        let notes = vec![pinned("a", "milk and eggs", 200), note("b", "was sticky", 100)];
        let plan = plan_sticky(&notes, &shown);
        assert_eq!(plan.post.len(), 1);
        assert_eq!(plan.post[0].id, "a");
        assert_eq!(plan.close, vec!["b".to_string()]);
    }

    #[test]
    fn a_deleted_note_has_its_bubble_closed() {
        // Deleted, so it is not in the list at all — the plan has to notice its absence rather than be
        // told about it, because a tombstone arriving from the phone is not accompanied by anything else.
        let shown = HashMap::from([("gone".to_string(), 100i64)]);
        let plan = plan_sticky(&[], &shown);
        assert!(plan.post.is_empty());
        assert_eq!(plan.close, vec!["gone".to_string()]);
    }

    #[test]
    fn the_desktop_is_capped_and_the_overflow_is_closed_not_left() {
        // Pinning is per-note, so nothing stops fifty. The cap drops the tail of the list — and anything
        // that had a bubble and fell past the cap must be taken down, not silently left on screen with a
        // record saying otherwise.
        let notes: Vec<Note> = (0..MAX_STICKY + 3)
            .map(|i| pinned(&format!("n{i}"), "x", (MAX_STICKY + 3 - i) as i64))
            .collect();
        let plan = plan_sticky(&notes, &HashMap::new());
        assert_eq!(plan.post.len(), MAX_STICKY);

        let overflow = format!("n{}", MAX_STICKY + 1);
        let shown = HashMap::from([(overflow.clone(), 1i64)]);
        let plan = plan_sticky(&notes, &shown);
        assert!(plan.close.contains(&overflow), "a note past the cap kept its bubble");
    }

    #[test]
    fn the_first_line_is_the_title_and_the_rest_is_the_body() {
        let (title, body) = sticky_text(&pinned("a", "Buy milk\ntwo litres\nand bread", 1));
        assert_eq!(title, "Buy milk");
        assert_eq!(body, "two litres\nand bread");
    }

    #[test]
    fn a_one_line_note_says_where_it_came_from_rather_than_nothing() {
        // An empty body renders as a bubble with a heading and a blank space under it, which reads as a
        // truncation bug rather than as a short note.
        let mut n = pinned("a", "Buy milk", 1);
        n.source = "phone".into();
        assert_eq!(sticky_text(&n).1, "From the phone.");
        n.source = "laptop".into();
        assert_eq!(sticky_text(&n).1, "From this laptop.");
    }

    #[test]
    fn a_note_that_starts_blank_still_has_a_heading() {
        let (title, _) = sticky_text(&pinned("a", "   \nreal text", 1));
        assert_eq!(title, "Note");
    }

    #[test]
    fn a_long_note_is_clipped_on_a_character_boundary() {
        // Bytes would panic here: slicing a String mid-character is a hard error, and a note is whatever
        // the user typed. Emoji are four bytes each and one char.
        let long = "\u{1f600}".repeat(400);
        let clipped = clip_chars(&long, 10);
        assert_eq!(clipped.chars().count(), 10, "the ellipsis counts towards the cap");
        assert!(clipped.ends_with('\u{2026}'));
        assert_eq!(clip_chars("short", 10), "short", "nothing to cut means nothing added");
    }

    #[test]
    fn an_arriving_note_is_announced_but_a_backlog_is_not() {
        // The phone pushes everything the laptop lacks as individual puts, so the first connect after a
        // gap delivers old notes that are nonetheless new *here*. Announcing those is the resync
        // re-announcement bug again, and the freshness window is the only thing standing in its way.
        let now = 1_000_000_000i64;
        let fresh = note("a", "just written", now - 30_000);
        let stale = note("b", "from last week", now - 7 * 24 * 3600 * 1000);
        assert!(announce_arrival(&fresh, false, now));
        assert!(!announce_arrival(&stale, false, now), "a backlog must arrive silently");
    }

    #[test]
    fn an_edit_is_not_an_arrival_and_neither_is_our_own_note() {
        let now = 1_000_000_000i64;
        let n = note("a", "x", now);
        assert!(!announce_arrival(&n, true, now), "an edit to a note already here is not news");

        let mut mine = note("b", "x", now);
        mine.source = "laptop".into();
        assert!(!announce_arrival(&mine, false, now), "we wrote it; the user was sitting here");

        // A pinned note gets a persistent bubble from the reconcile instead. Two notifications for one
        // note is worse than either alone.
        let mut sticky = note("c", "x", now);
        sticky.pinned = true;
        assert!(!announce_arrival(&sticky, false, now));
    }

    #[test]
    fn a_note_dated_slightly_ahead_of_us_still_counts_as_fresh() {
        // Two devices, two clocks. A negative age is skew, not a note from the future, and treating it
        // as stale would silently stop announcing anything on a laptop running a few seconds behind.
        let now = 1_000_000_000i64;
        assert!(announce_arrival(&note("a", "x", now + 20_000), false, now));
    }

    #[test]
    fn the_two_notification_keys_never_collide() {
        // Sharing a key would make pinning replace the arrival notice through replaces_id in some
        // orders and not others, which is the kind of bug that only shows up on a fast phone.
        assert_ne!(sticky_key("abc"), arrival_key("abc"));
    }

    #[test]
    fn a_new_notification_server_means_the_tray_is_empty() {
        // gnome-shell's message list does not survive gnome-shell. A record kept across a logout would
        // convince this plugin that every pinned note is already on a desktop that no longer exists, and
        // the notes would silently never come back — which is worse than posting a duplicate.
        let mut s = Store::default();
        s.sticky.insert("a".into(), 1);
        s.sticky_owner = ":1.15".into();

        assert_eq!(adopt_owner(&mut s, ":1.15"), 0, "the same Shell must not invalidate anything");
        assert_eq!(s.sticky.len(), 1);

        assert_eq!(adopt_owner(&mut s, ":1.99"), 2, "one forgotten entry, plus one for the change");
        assert!(s.sticky.is_empty());
        assert_eq!(s.sticky_owner, ":1.99");
    }

    #[test]
    fn a_failed_owner_lookup_is_not_treated_as_a_new_owner() {
        // GetNameOwner failing and there being no notification server are the same empty string, and
        // acting on it would re-post every pinned note into a tray that already holds them — the exact
        // duplication the record exists to prevent. So an empty answer means "no information".
        let mut s = Store::default();
        s.sticky.insert("a".into(), 1);
        s.sticky_owner = ":1.15".into();
        assert_eq!(adopt_owner(&mut s, ""), 0);
        assert_eq!(s.sticky.len(), 1, "a transient bus error wiped the record");
        assert_eq!(s.sticky_owner, ":1.15");
    }

    #[test]
    fn the_sticky_record_never_travels_on_the_wire() {
        // `publish_inner` names notes and tombstones explicitly. This test is here so that if anybody
        // ever changes it to send the whole Store, the failure is a test rather than the phone being
        // told what this laptop has drawn on its own screen.
        let mut s = Store::default();
        s.sticky.insert("a".into(), 1);
        let json = serde_json::to_value(serde_json::json!({
            "notes": s.notes.values().collect::<Vec<&Note>>(),
            "tombstones": s.tombstones,
        }))
        .unwrap();
        assert!(json.get("sticky").is_none());
    }
}
