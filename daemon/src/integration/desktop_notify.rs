//! Posting phone notifications as **real desktop notifications**.
//!
//! ## Why this lives in the daemon and not the Shell extension
//!
//! GSConnect posts notifications using gnome-shell's *internal* `MessageTray` API. That gets
//! inline reply, which the freedesktop spec cannot do — but it costs a lot:
//!
//! * **The internal API churns.** `MessageTray.Source` and `Notification` changed shape across
//!   GNOME 45, 46 and 47; on 50 the `Notification` properties are not even statically declared
//!   where they can be read. Code written against it needs revisiting every release.
//! * **Iterating on extension JS costs a logout.** `disable && enable` does not re-import a
//!   changed module (see `docs/GOTCHAS.md`), so every attempt at getting the API right would mean
//!   logging out and back in.
//! * **It stops working when the extension is off.** Notifications are the one feature that
//!   should not depend on an indicator being enabled.
//!
//! `org.freedesktop.Notifications` is a stable, documented spec that gnome-shell implements
//! (it reports itself as `gnome-shell / GNOME / 50.4 / spec 1.2`). Posting through it means the
//! notification behaves like every other notification on the system: it appears in the tray, it
//! persists there, it honours Do Not Disturb, and it groups under the originating app's name.
//! This also matches §1.1 — substantive work belongs in the daemon.
//!
//! ## What is deliberately *not* here
//!
//! GNOME 50.4 advertises `actions`, `body`, `body-markup`, `icon-static`, `persistence` and
//! `sound`. It does **not** advertise `inline-reply`. So a typed reply cannot happen in the
//! notification bubble, and pretending otherwise would mean a Reply button that does nothing
//! useful. Instead the bubble carries the phone's own action buttons, and typed replies live in
//! Orbit's menu where a text field actually exists. The bubble says so.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::RwLock;
use zbus::zvariant::Value;

const DEST: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const IFACE: &str = "org.freedesktop.Notifications";

/// Where downscaled app icons are cached as PNG files.
///
/// Files rather than the `image-data` hint: that hint wants raw pixels
/// (`(iiibiiay)`), which would mean decoding PNG in the daemon and taking an image
/// dependency to do it. The phone already sends one icon per *package*, so the number of files
/// is bounded by the number of apps that have ever notified — a handful of KB, written once.
fn icon_dir() -> std::path::PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")
        })
        .join("orbit/icons")
}

/// One posted notification, so later updates and removals can find it.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Posted {
    /// The id the notification server gave us. Passing it back as `replaces_id` updates the
    /// bubble in place instead of stacking a new one — which matters because a phone updates a
    /// notification constantly (message counts, download progress).
    server_id: u32,
    /// The phone's key, so a server-side action can be routed back.
    key: String,
    /// Hash of what was actually shown.
    ///
    /// The phone re-sends its entire shade on every reconnect — deliberately, because our view is
    /// stale after a gap. Without a record of *content*, every one of those is posted again: the
    /// bubbles are set never to expire, so they were still sitting in the tray, and the user gets
    /// their whole notification history re-announced each time the link comes back. Comparing the
    /// hash turns a resync into a no-op for anything that has not changed.
    #[serde(default)]
    hash: u64,
    /// Unix seconds, for pruning records of notifications long gone.
    #[serde(default)]
    last_seen: u64,
}

/// What the notification history is saved to.
///
/// A cache, not configuration: losing it costs one round of duplicate notifications, nothing more.
fn shown_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")
        });
    base.join("orbit/shown.json")
}

/// Records older than this are dropped on load.
const SHOWN_TTL_SECS: u64 = 7 * 24 * 3600;

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct ShownFile {
    /// The unique bus name that owned `org.freedesktop.Notifications` when these ids were issued.
    ///
    /// Server ids are only meaningful to the server that issued them. When gnome-shell restarts it
    /// takes a new unique name and every stored id becomes meaningless — and its tray is empty, so
    /// skipping a re-post would lose the notification entirely rather than merely duplicate it.
    /// Comparing the owner name distinguishes "already shown, leave it alone" from "shown to a
    /// notification server that no longer exists".
    #[serde(default)]
    server_owner: String,
    #[serde(default)]
    entries: HashMap<String, Posted>,
}

/// Identity of what was shown, for deciding whether a resync needs to re-post.
///
/// `stamp` is the phone's own `when` for the notification, and it is in here for a specific reason:
/// without it, two identical messages in a row — "ok" then "ok", which happens constantly in chat —
/// hash the same, and the second one would be silently skipped as "already shown". The timestamp is what
/// distinguishes a genuinely new notification from the same one being re-sent.
fn content_hash(
    app_name: &str,
    title: &str,
    body: &str,
    class: &str,
    actions: usize,
    stamp: i64,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    app_name.hash(&mut h);
    title.hash(&mut h);
    body.hash(&mut h);
    class.hash(&mut h);
    actions.hash(&mut h);
    stamp.hash(&mut h);
    h.finish()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub struct DesktopNotifier {
    conn: zbus::Connection,
    /// phone key -> what we posted for it.
    posted: RwLock<HashMap<String, Posted>>,
    /// Whether the on-disk record has been read yet. Loaded lazily so construction stays cheap and
    /// does not depend on the bus being answerable.
    ///
    /// A `OnceCell` and not an `AtomicBool`: the load is `async`, so a flag set *before* awaiting let
    /// a second caller see "loaded" and read an empty map — re-announcing every notification a resync
    /// touched. `get_or_init` makes the second caller wait for the first one's load instead.
    shown_loaded: tokio::sync::OnceCell<()>,
    /// The notification server's bus name as of this run.
    shown_owner: RwLock<String>,
    /// key -> server id, for notifications this machine raised itself. Kept apart from `posted`
    /// because those are keyed by *phone* notification key and are dismissed when the phone dismisses
    /// them; a local one has no phone side to answer to.
    local_posted: RwLock<HashMap<String, u32>>,
    /// server id -> phone key, for routing `ActionInvoked` and `NotificationClosed` back.
    by_server_id: RwLock<HashMap<u32, String>>,
    enabled: std::sync::atomic::AtomicBool,
    /// Server id -> the local action a body-click means, for notifications we posted ourselves.
    local_defaults: RwLock<HashMap<u32, String>>,
    /// Keys we closed ourselves, so the resulting `NotificationClosed` is not mistaken for the
    /// user dismissing it and echoed back to the phone as a dismissal.
    closing: RwLock<std::collections::HashSet<u32>>,
}

/// What the user did to a desktop notification, to be applied on the phone.
#[derive(Debug, Clone)]
pub enum UserAction {
    /// One of *our own* notifications' buttons, not the phone's. Carries the action name.
    Local { name: String },
    /// Clicked the body: open it on the phone.
    Activate { key: String },
    /// Pressed one of the phone's action buttons.
    Action { key: String, index: u32 },
    /// Dismissed the bubble. Should clear it on the phone too.
    Dismiss { key: String },
}

impl DesktopNotifier {
    pub fn new(conn: zbus::Connection) -> Arc<Self> {
        Arc::new(Self {
            conn,
            posted: RwLock::new(HashMap::new()),
            shown_loaded: tokio::sync::OnceCell::new(),
            shown_owner: RwLock::new(String::new()),
            local_posted: RwLock::new(HashMap::new()),
            local_defaults: RwLock::new(HashMap::new()),
            by_server_id: RwLock::new(HashMap::new()),
            // On by default, unlike virtual input and proximity lock. Showing a notification is
            // the expected behaviour of a notification-sync feature, and it takes no control of
            // the machine — the reason those two default to off does not apply.
            enabled: std::sync::atomic::AtomicBool::new(true),
            closing: RwLock::new(Default::default()),
        })
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The cache filename for a package, or `None` if the name cannot be made into one.
    ///
    /// A package name comes off the wire, so it is a peer-controlled string used as a filename. The
    /// write path always sanitised it; the *read* path did not, and `Path::join` discards its base when
    /// given an absolute path — so a peer sending `package: "/home/me/.ssh/id_ed25519"` got that file
    /// handed to the notification server as `image-path`, and a `desktop-entry` of its choosing let it
    /// pose as any installed application. Both paths go through here now.
    fn icon_file(package: &str, key: &str) -> Option<std::path::PathBuf> {
        if package.is_empty() {
            return None;
        }
        let safe: String = package
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' { c } else { '_' })
            .take(120)
            .collect();
        // A name of only separators collapses to dots and underscores; `..` would still escape.
        if safe.chars().all(|c| c == '.' || c == '_') {
            return None;
        }
        // Keyed by *conversation*, not just by app — and that distinction was the bug.
        //
        // The phone sends a conversation's own avatar once per conversation. The laptop cached it as
        // `{package}.png` and `cache_icon` returns early when the file exists, so the first image that
        // ever arrived for an app was reused for every conversation in it and never replaced. For WhatsApp
        // that meant every chat wore whichever picture landed first — or the WhatsApp logo, if the first
        // notification happened to have no avatar. The cached file was two days old and would have stayed
        // that way.
        //
        // The notification key identifies the conversation, so it is hashed into the filename: short
        // enough to keep the name sane, and a hash rather than the raw key because a key contains
        // characters that have no business in a path.
        let mut h = <sha2::Sha256 as sha2::Digest>::new();
        sha2::Digest::update(&mut h, key.as_bytes());
        let digest = sha2::Digest::finalize(h);
        let short = hex::encode(&digest[..6]);
        Some(icon_dir().join(format!("{safe}-{short}.png")))
    }

    /// Cache an app icon and return the path to pass as `image-path`.
    async fn cache_icon(&self, package: &str, key: &str, png_b64: &str) -> Option<String> {
        use base64::Engine as _;
        let path = Self::icon_file(package, key)?;
        let dir = icon_dir();
        if tokio::fs::create_dir_all(&dir).await.is_err() {
            return None;
        }
        if path.exists() {
            return Some(path.display().to_string());
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(png_b64).ok()?;
        // Sanity bound: an app icon is a few KB. Anything larger is not an icon.
        if bytes.is_empty() || bytes.len() > 512 * 1024 {
            return None;
        }
        tokio::fs::write(&path, &bytes).await.ok()?;
        Some(path.display().to_string())
    }

    /// Post or update a notification. Returns the server id.
    ///
    /// `class` is Orbit's own classification and only affects urgency, which decides whether
    /// GNOME shows a banner or files it quietly in the tray. It never suppresses anything —
    /// §6's rule is demote only, never hide, and `urgency: Low` is a demotion.
    /// Whether posting this would actually put a **new** bubble on screen.
    ///
    /// Exists for the notification flash, and the reason it is a separate question is that [`post`]'s
    /// return value cannot answer it: it hands back a server id either way, because a caller that
    /// wants to address the bubble needs the id whether or not this call is what created it.
    ///
    /// Two failures this prevents, both found by testing rather than reasoning:
    ///
    /// * **The resync burst.** The phone resends its whole shade on every reconnect — 28 notifications
    ///   in one second, measured. A flash gated on "have I seen this key in memory" fires for all 28
    ///   after any daemon restart, which is a strobe, not a signal. This reads the *persisted* record,
    ///   which is the same one that already stops those 28 re-announcing themselves.
    /// * **The silent conversation.** Android reuses one key for a whole message thread, so a gate on
    ///   "is this key new" flashes for the first message of a conversation and then never again. The
    ///   content hash is what makes the second message a new event, which it is.
    ///
    /// Must be called *before* [`post`], which updates the record it reads.
    pub async fn would_announce(
        &self,
        key: &str,
        app_name: &str,
        title: &str,
        body: &str,
        class: &str,
        actions_len: usize,
        stamp: i64,
    ) -> bool {
        if !self.is_enabled() {
            return false;
        }
        self.load_shown().await;
        let hash = content_hash(app_name, title, body, class, actions_len, stamp);
        self.posted.read().await.get(key).map(|p| p.hash != hash).unwrap_or(true)
    }

    pub async fn post(
        &self,
        key: &str,
        app_name: &str,
        package: &str,
        title: &str,
        body: &str,
        class: &str,
        icon_png_b64: Option<&str>,
        actions: &[(u32, String, bool)],
        // The phone's `when` for this notification, or 0 when it did not say.
        stamp: i64,
    ) -> Option<u32> {
        if !self.is_enabled() {
            return None;
        }

        self.load_shown().await;
        let hash = content_hash(app_name, title, body, class, actions.len(), stamp);

        // Already showing exactly this? Then showing it again is the bug, not the feature.
        //
        // The phone resends its whole shade on every reconnect, by design — our view is stale after a
        // gap, so a full resync is the only way to be correct. But these bubbles are posted with no
        // expiry, so anything unchanged is still sitting in the tray, and re-posting it re-announces
        // notifications the user dealt with hours ago. Reported from real use: "every time a connection
        // is made it shows all the notifications again".
        let existing = self.posted.read().await.get(key).cloned();
        if let Some(prev) = &existing {
            if prev.hash == hash {
                // Touch the record so it is not pruned while the phone still shows it.
                if let Some(p) = self.posted.write().await.get_mut(key) {
                    p.last_seen = now_secs();
                }
                tracing::debug!(%key, "unchanged since it was shown; not re-announcing");
                return Some(prev.server_id);
            }
        }
        let replaces_id = existing.map(|p| p.server_id).unwrap_or(0);

        // Action list is a flat [id, label, id, label, ...]. "default" is special-cased by the
        // spec: it is what the server invokes when the body itself is clicked.
        let mut action_list: Vec<String> = vec!["default".into(), "Open on phone".into()];
        for (index, label, is_reply) in actions {
            if *is_reply {
                // A typed reply is impossible here — GNOME does not advertise `inline-reply`.
                // Offering a "Reply" button that cannot take text would be worse than not
                // offering it, so it is labelled for what it actually does.
                action_list.push(format!("reply:{index}"));
                action_list.push("Reply in Orbit".into());
            } else {
                action_list.push(format!("act:{index}"));
                action_list.push(label.clone());
            }
        }

        let urgency: u8 = match class {
            // Critical stays on screen until acted on, which is right for a ringing phone.
            "call" | "alarm" => 2,
            "message" | "error" | "reminder" | "other-high" => 1,
            // Everything else is filed quietly rather than banner-ed.
            _ => 0,
        };

        let mut hints: HashMap<&str, Value> = HashMap::new();
        hints.insert("urgency", Value::U8(urgency));
        // Groups the bubble under the phone app rather than under "Orbit", so a WhatsApp
        // notification looks like WhatsApp.
        // Only when it looks like an Android package name. This hint decides which application GNOME
        // attributes the bubble to, and an arbitrary string let a peer present itself as, say,
        // `org.gnome.Settings` — a notification that appears to come from the system.
        if !package.is_empty()
            && package.len() <= 120
            && package
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
        {
            hints.insert("desktop-entry", Value::Str(package.into()));
        }
        // Tells GNOME this came from elsewhere; it uses this for the "from your phone" style
        // treatment where it has one.
        hints.insert("category", Value::Str("im.received".into()));
        let icon_path = match icon_png_b64 {
            Some(b64) => self.cache_icon(package, key, b64).await,
            None => Self::icon_file(package, key)
                .filter(|p| p.exists())
                .map(|p| p.display().to_string()),
        };
        if let Some(p) = &icon_path {
            hints.insert("image-path", Value::Str(p.as_str().into()));
        }

        let proxy = zbus::Proxy::new(&self.conn, DEST, PATH, IFACE).await.ok()?;
        // `app_name` is the *phone* app, not "Orbit" — the notification is from WhatsApp, and
        // saying otherwise would make every notification look like it came from one program.
        // Body markup is escaped: GNOME advertises `body-markup`, so an unescaped `<` in a
        // message silently truncates the rest of it.
        let server_id: u32 = proxy
            .call(
                "Notify",
                &(
                    app_name,
                    replaces_id,
                    icon_path.as_deref().unwrap_or(""),
                    escape_markup(title),
                    escape_markup(body),
                    action_list,
                    hints,
                    // Never expire. `persistence` is advertised, and a phone notification should
                    // stay until it is dealt with on one device or the other — not vanish on a
                    // timer while the phone still shows it.
                    0i32,
                ),
            )
            .await
            .ok()?;

        self.posted.write().await.insert(
            key.to_string(),
            Posted {
                server_id,
                key: key.to_string(),
                hash,
                last_seen: now_secs(),
            },
        );
        self.by_server_id.write().await.insert(server_id, key.to_string());
        self.save_shown().await;
        Some(server_id)
    }

    /// Who currently owns the notification service on the bus.
    ///
    /// Used to tell "gnome-shell still has the bubble I posted" from "gnome-shell restarted and my
    /// stored ids mean nothing".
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
            .call::<_, _, String>("GetNameOwner", &(DEST,))
            .await
            .unwrap_or_default()
    }

    /// Load the record of what has already been shown.
    ///
    /// Called once, lazily, on the first post. Entries are discarded wholesale when the notification
    /// server has changed since they were written, and individually once they are older than
    /// [`SHOWN_TTL_SECS`].
    async fn load_shown(&self) {
        // Runs at most once; concurrent callers block here until it has finished.
        self.shown_loaded.get_or_init(|| self.load_shown_inner()).await;
    }

    async fn load_shown_inner(&self) {
        let owner = self.server_owner().await;
        let Ok(text) = tokio::fs::read_to_string(shown_path()).await else {
            *self.shown_owner.write().await = owner;
            return;
        };
        let file: ShownFile = match serde_json::from_str(&text) {
            Ok(f) => f,
            Err(e) => {
                tracing::debug!("could not read the shown-notification record: {e}");
                *self.shown_owner.write().await = owner;
                return;
            }
        };
        if file.server_owner != owner {
            tracing::info!(
                was = %file.server_owner,
                now = %owner,
                "the notification server has restarted since these were posted; they will be shown again once"
            );
            *self.shown_owner.write().await = owner;
            return;
        }
        let cutoff = now_secs().saturating_sub(SHOWN_TTL_SECS);
        let kept: HashMap<String, Posted> = file
            .entries
            .into_iter()
            .filter(|(_, p)| p.last_seen >= cutoff)
            .collect();
        tracing::info!(
            count = kept.len(),
            "restored the record of already-shown notifications, so a resync will not re-announce them"
        );
        {
            let mut by_id = self.by_server_id.write().await;
            for (k, p) in &kept {
                by_id.insert(p.server_id, k.clone());
            }
        }
        *self.posted.write().await = kept;
        *self.shown_owner.write().await = owner;
    }

    /// Persist the record. Small enough to rewrite whole; correctness beats cleverness here.
    async fn save_shown(&self) {
        let entries = self.posted.read().await.clone();
        let file = ShownFile {
            server_owner: self.shown_owner.read().await.clone(),
            entries,
        };
        let path = shown_path();
        if let Some(dir) = path.parent() {
            let _ = tokio::fs::create_dir_all(dir).await;
        }
        if let Ok(text) = serde_json::to_string(&file) {
            // Written via a temporary file and renamed, so a kill mid-write cannot leave a truncated
            // record that then fails to parse and re-announces everything.
            let tmp = path.with_extension("json.tmp");
            if tokio::fs::write(&tmp, text).await.is_ok() {
                let _ = tokio::fs::rename(&tmp, &path).await;
            }
        }
    }

    /// Post a notification that originated **here**, not on the phone.
    ///
    /// Separate from `post` because the bookkeeping differs: there is no phone key to route actions
    /// back to and nothing to dismiss remotely, so this deliberately does not enter the `posted`
    /// map. A file arriving is a fact about this machine.
    /// A local notification that *replaces* the previous one posted under the same key.
    ///
    /// For progress that has a natural identity — "scanning a document", which grows a page at a
    /// time. Photographing ten pages should update one notification, not stack ten of them, and the
    /// specification's `replaces_id` is exactly this mechanism.
    ///
    /// The key is namespaced separately from phone notification keys so a document can never collide
    /// with a notification the phone owns and be dismissed by a phone-side removal.
    pub async fn post_local_keyed(
        &self,
        key: &str,
        title: &str,
        body: &str,
        kind: &str,
    ) -> Option<u32> {
        let full = format!("local::{key}");
        let replaces = self
            .local_posted
            .read()
            .await
            .get(&full)
            .copied()
            .unwrap_or(0);
        let id = self.post_local_inner(title, body, kind, None, replaces).await?;
        self.local_posted.write().await.insert(full, id);
        Some(id)
    }

    /// A local notification with one action button.
    ///
    /// Needed for find-my-laptop: the laptop is the device being looked for, so the way to silence it
    /// has to be *on the laptop*. Stopping only from the phone would make it useless in the case it
    /// exists for — you have found the laptop and want it to stop.
    ///
    /// The action id is namespaced `local:<name>` so `parse_action` cannot confuse it with a phone
    /// notification's action index.
    pub async fn post_local_action(
        &self,
        key: &str,
        title: &str,
        body: &str,
        kind: &str,
        action: (&str, &str),
    ) -> Option<u32> {
        // Urgency 2 and a no-expire timeout: this form is used for the ring, where a notification that
        // outlives its own stop button is the bug.
        self.post_local_actions(key, title, body, kind, &[action], 2, 0).await
    }

    /// The general form: any number of actions, chosen urgency, chosen timeout.
    ///
    /// `timeout_ms` of 0 means "until acted on", which is right for a ring and wrong for a photo — a
    /// notification about a screenshot should behave like any other and time out.
    pub async fn post_local_actions(
        &self,
        key: &str,
        title: &str,
        body: &str,
        kind: &str,
        actions_in: &[(&str, &str)],
        urgency: u8,
        timeout_ms: i32,
    ) -> Option<u32> {
        if !self.is_enabled() {
            return None;
        }
        let full = format!("local::{key}");
        let replaces = self.local_posted.read().await.get(&full).copied().unwrap_or(0);
        let mut hints: HashMap<&str, Value> = HashMap::new();
        hints.insert("urgency", Value::U8(urgency));
        let proxy = zbus::Proxy::new(&self.conn, DEST, PATH, IFACE).await.ok()?;
        // Flattened id/label pairs, which is the wire shape the spec asks for. `local:` marks it as ours
        // so the dispatcher can tell it from a phone notification's action.
        let mut actions: Vec<String> = Vec::with_capacity(actions_in.len() * 2);
        for (id, label) in actions_in {
            // ── One id is not ours to prefix ──────────────────────────────────────
            //
            // `default` is reserved by the spec: it is the action the server invokes when the *body* is
            // clicked, and it only works under that exact name. Prefixing it would produce an ordinary
            // button called "default" and leave the body doing nothing but dismiss — which is precisely
            // the complaint this exists to answer, for the photo-saved notification: *"all i want is the
            // notification of teh photo saved to laptop… to not dismiss the moment is click on it… or
            // open the folder."*
            //
            // Callers pass `("default", "…")` alongside their ordinary actions, and the dispatcher
            // resolves it through `local_default_for` rather than by guessing from the key.
            if *id == "default" {
                actions.push("default".to_string());
            } else {
                actions.push(format!("local:{id}"));
            }
            actions.push((*label).to_string());
        }
        // What `default` means for *this* notification, remembered by server id. Recorded before the
        // call so it is in place before any click can arrive.
        let default_action = actions_in
            .iter()
            .find(|(id, _)| *id == "default")
            .and_then(|_| actions_in.iter().find(|(id, _)| *id != "default"))
            .map(|(id, _)| (*id).to_string());
        let icon = match kind {
            "ring" => "audio-volume-high-symbolic",
            "photo" => "image-x-generic-symbolic",
            _ => "dialog-information-symbolic",
        };
        let id: u32 = proxy
            .call(
                "Notify",
                &(
                    "Orbit",
                    replaces,
                    icon,
                    escape_markup(title),
                    escape_markup(body),
                    actions,
                    hints,
                    timeout_ms,
                ),
            )
            .await
            .ok()?;
        self.local_posted.write().await.insert(full, id);
        if let Some(act) = default_action {
            self.local_defaults.write().await.insert(id, act);
        }
        Some(id)
    }

    /// What a body-click on one of our own notifications should do.
    ///
    /// Keyed by server id because that is all the `ActionInvoked` signal carries alongside the literal
    /// string `default`. Consumed rather than peeked: the notification is closing, and a stale entry for
    /// a reused server id would fire the wrong action later.
    /// A feed of *our own* notifications' button presses, with the `local:` marker stripped.
    ///
    /// The main dispatcher in `main.rs` already reads `ActionInvoked` and knows the names it was
    /// written to know; this is for a plugin that owns a button of its own and would rather handle
    /// it beside the code that posted it. Two subscribers to one broadcast signal is fine — the bus
    /// delivers it to both — and the alternative is a plugin's button being dispatched three
    /// thousand lines away from the plugin.
    ///
    /// **Names must not collide with the dispatcher's.** A name it recognises is handled there as
    /// well, so both would fire; a name it does not recognise is logged at debug and ignored, which
    /// is what makes this safe. See `plugin::call`'s `ringer-mute` for the worked example.
    ///
    /// Everything is created inside the spawned task rather than borrowed from here, so the
    /// subscription lives exactly as long as the receiver is being read.
    pub fn watch_local_actions(&self) -> tokio::sync::mpsc::UnboundedReceiver<String> {
        let conn = self.conn.clone();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let proxy = match zbus::Proxy::new(&conn, DEST, PATH, IFACE).await {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("could not watch our own notification buttons: {e}");
                    return;
                }
            };
            let mut invoked = match proxy.receive_signal("ActionInvoked").await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("could not subscribe to ActionInvoked: {e}");
                    return;
                }
            };
            while let Some(msg) = futures_util::StreamExt::next(&mut invoked).await {
                let Ok((_id, action)) = msg.body().deserialize::<(u32, String)>() else { continue };
                let Some(name) = action.strip_prefix("local:") else { continue };
                // A closed receiver means the plugin is gone; stop the task with it rather than
                // holding a match rule on the bus for the rest of the process's life.
                if tx.send(name.to_string()).is_err() {
                    return;
                }
            }
        });
        rx
    }

    pub async fn local_default_for(&self, server_id: u32) -> Option<String> {
        self.local_defaults.write().await.remove(&server_id)
    }

    /// Close a local notification posted by [`post_local_action`] or [`post_local_keyed`].
    pub async fn close_local(&self, key: &str) {
        let full = format!("local::{key}");
        let Some(id) = self.local_posted.write().await.remove(&full) else { return };
        if let Ok(proxy) = zbus::Proxy::new(&self.conn, DEST, PATH, IFACE).await {
            let _ = proxy.call::<_, _, ()>("CloseNotification", &(id,)).await;
        }
    }

    pub async fn post_local(
        &self,
        title: &str,
        body: &str,
        kind: &str,
        icon: Option<&str>,
    ) -> Option<u32> {
        self.post_local_inner(title, body, kind, icon, 0).await
    }

    async fn post_local_inner(
        &self,
        title: &str,
        body: &str,
        kind: &str,
        icon: Option<&str>,
        replaces: u32,
    ) -> Option<u32> {
        if !self.is_enabled() {
            return None;
        }
        let mut hints: HashMap<&str, Value> = HashMap::new();
        // Normal urgency: worth seeing, not worth interrupting for.
        hints.insert("urgency", Value::U8(1));
        hints.insert("category", Value::Str("transfer.complete".into()));
        let proxy = zbus::Proxy::new(&self.conn, DEST, PATH, IFACE).await.ok()?;
        let icon_name = icon.unwrap_or(match kind {
            "scan" => "scanner-symbolic",
            "file" => "folder-download-symbolic",
            _ => "dialog-information-symbolic",
        });
        let actions: Vec<String> = Vec::new();
        let id: u32 = proxy
            .call(
                "Notify",
                &(
                    "Orbit",
                    replaces,
                    icon_name,
                    escape_markup(title),
                    escape_markup(body),
                    actions,
                    hints,
                    // Expires normally, unlike a phone notification. This is a completion notice,
                    // not something outstanding that needs dealing with on another device.
                    8000i32,
                ),
            )
            .await
            .ok()?;
        Some(id)
    }

    /// Close the desktop bubble for a phone key, because the phone removed it.
    pub async fn close(&self, key: &str) {
        let Some(p) = self.posted.write().await.remove(key) else { return };
        self.by_server_id.write().await.remove(&p.server_id);
        // Recorded before closing so the resulting NotificationClosed signal is recognised as
        // ours. Without this, clearing a notification on the phone would come straight back as
        // "the user dismissed it here", and be echoed to the phone again.
        self.closing.write().await.insert(p.server_id);
        if let Ok(proxy) = zbus::Proxy::new(&self.conn, DEST, PATH, IFACE).await {
            let _ = proxy.call::<_, _, ()>("CloseNotification", &(p.server_id,)).await;
        }
        // The record goes too. Otherwise a notification dismissed on the phone and later posted
        // again — same key, same text, which is exactly what a repeated reminder looks like — would
        // be recognised as "already shown" and silently never appear.
        self.save_shown().await;
    }

    /// Was this close ours? Consumes the record.
    pub async fn was_ours(&self, server_id: u32) -> bool {
        self.closing.write().await.remove(&server_id)
    }

    pub async fn key_for(&self, server_id: u32) -> Option<String> {
        // Loaded here as well as in `post`. A dismissal is often the *first* thing that happens after a
        // daemon restart — the notifications are already on screen from the previous run — and without
        // this the map was empty, the caller skipped the event, and the phone never learned the user had
        // dismissed it. Worse, the on-disk record still said "shown", so it was not re-announced either:
        // the notification was stuck, unclearable, for as long as the record lived.
        self.load_shown().await;
        self.by_server_id.read().await.get(&server_id).cloned()
    }

    pub async fn forget(&self, server_id: u32) {
        let removed = self.by_server_id.write().await.remove(&server_id);
        if let Some(key) = removed {
            self.posted.write().await.remove(&key);
            // Persisted, because forgetting only in memory meant the entry came back on the next start
            // and suppressed a notification the user had already dealt with.
            self.save_shown().await;
        }
    }

    /// Translate a server action id back into something to do on the phone.
    pub fn parse_action(key: &str, action_id: &str) -> Option<UserAction> {
        if action_id == "default" {
            return Some(UserAction::Activate { key: key.to_string() });
        }
        if let Some(i) = action_id.strip_prefix("act:") {
            return i.parse().ok().map(|index| UserAction::Action {
                key: key.to_string(),
                index,
            });
        }
        // Checked before the phone's namespaces: an action we posted ourselves has no phone key to
        // route back to, and treating it as one would send a stray action to the phone.
        if let Some(name) = action_id.strip_prefix("local:") {
            return Some(UserAction::Local { name: name.to_string() });
        }
        if action_id.starts_with("reply:") {
            // Nothing to send: the reply itself has to be typed, and there is nowhere to type it
            // in a bubble. The caller surfaces Orbit's menu instead.
            return None;
        }
        None
    }

    pub async fn status(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.is_enabled(),
            "posted": self.posted.read().await.len(),
            "icon_cache": icon_dir().display().to_string(),
            "inline_reply": false,
            "note": "posted through org.freedesktop.Notifications, so they appear in GNOME's \
                     tray, persist there and honour Do Not Disturb. GNOME 50 does not advertise \
                     inline-reply, so typed replies happen in Orbit's menu rather than in the \
                     bubble.",
        })
    }
}

/// Escape the three characters Pango markup treats specially.
///
/// GNOME advertises `body-markup`, which means an unescaped `<` in a message body does not show
/// up — it silently swallows everything after it, and message bodies contain `<` more often than
/// you would hope.
fn escape_markup(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_name_cannot_name_a_file_outside_the_cache() {
        let dir = icon_dir();
        // Every one of these used to reach the notification server as `image-path` on the read path,
        // because `Path::join` throws its base away when handed an absolute path.
        for hostile in [
            "/home/me/.ssh/id_ed25519",
            "../../../../etc/shadow",
            "/etc/passwd",
            "..",
            ".",
            "",
        ] {
            match DesktopNotifier::icon_file(hostile, "0|pkg|1|conv|10") {
                None => {}
                Some(p) => {
                    assert_eq!(p.parent(), Some(dir.as_path()), "{hostile} escaped to {p:?}");
                    // No `..` *component*: a literal `..` inside a filename is harmless once the
                    // separators are gone, but a ParentDir component would walk out of the cache.
                    assert!(
                        !p.components()
                            .any(|c| matches!(c, std::path::Component::ParentDir)),
                        "{hostile} kept a traversal component: {p:?}"
                    );
                }
            }
        }
        // An ordinary package still resolves to the file it always did, so existing caches are not lost.
        // Two conversations in the same app must not share a file. This is the regression that made
        // every WhatsApp chat wear the same picture.
        let a = DesktopNotifier::icon_file("com.whatsapp", "0|com.whatsapp|1|alice|10").unwrap();
        let b = DesktopNotifier::icon_file("com.whatsapp", "0|com.whatsapp|1|bob|10").unwrap();
        assert_ne!(a, b, "two conversations collided on one cache file");
        assert_eq!(a.parent(), Some(dir.as_path()));
        assert!(a.file_name().unwrap().to_str().unwrap().starts_with("com.whatsapp-"));
        // The same conversation must resolve to the same file, or an icon is re-fetched for ever.
        assert_eq!(
            a,
            DesktopNotifier::icon_file("com.whatsapp", "0|com.whatsapp|1|alice|10").unwrap()
        );
    }

    #[test]
    fn markup_is_escaped_so_bodies_are_not_truncated() {
        assert_eq!(escape_markup("a < b & c > d"), "a &lt; b &amp; c &gt; d");
        assert_eq!(escape_markup("<b>bold</b>"), "&lt;b&gt;bold&lt;/b&gt;");
    }

    #[test]
    fn action_ids_round_trip() {
        assert!(matches!(
            DesktopNotifier::parse_action("k", "default"),
            Some(UserAction::Activate { .. })
        ));
        assert!(matches!(
            DesktopNotifier::parse_action("k", "act:2"),
            Some(UserAction::Action { index: 2, .. })
        ));
        // A reply cannot be satisfied from a bubble, so it deliberately yields nothing.
        assert!(DesktopNotifier::parse_action("k", "reply:0").is_none());
    }
}
