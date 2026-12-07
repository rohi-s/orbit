//! Notification sync and categorisation — T7 and T8, PROJECT_PLAN §6.
//!
//! ## The rule that shapes this whole file
//!
//! **Collect and label first, demote only, never hide.**
//!
//! Categorisation of notifications is the feature most likely to make the system worse
//! than no system at all, because the failure is invisible: a classifier that quietly
//! swallows the one message you needed has broken trust in a way you cannot see and
//! cannot debug. So:
//!
//! * Every notification that arrives is **stored and shown**, always. There is no filter
//!   anywhere in this file that removes an entry from the list. Classes affect `rank`,
//!   which affects ordering and styling — nothing else.
//! * Every classification decision is **logged with its inputs** (`labels()`), so the
//!   classifier can be audited against real traffic before anyone trusts it. That is the
//!   "collect and label first" half, and it is why the observation log exists rather than
//!   just the classifier.
//! * The classifier reads facts the phone reported (`android_category`,
//!   `android_importance`, `ongoing`) rather than guessing from text. Android apps
//!   already declare this; second-guessing them with keyword matching would be a
//!   regression dressed as intelligence.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::integration::desktop_notify::DesktopNotifier;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// Bounded ring. A busy phone posts a lot; unbounded growth on a laptop that already
/// swaps (RECON RISK 7) is not acceptable, and nobody scrolls past a few hundred.
const MAX_HISTORY: usize = 300;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Action {
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub is_reply: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Notification {
    pub key: String,
    #[serde(default)]
    pub package: String,
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub sub_text: Option<String>,
    #[serde(default)]
    pub when: Option<i64>,
    #[serde(default)]
    pub ongoing: bool,
    #[serde(default)]
    pub clearable: bool,
    /// Android's own `Notification.category` — `msg`, `call`, `alarm`, `progress`, …
    #[serde(default)]
    pub android_category: Option<String>,
    /// Android's channel importance, 0 (none) to 5 (max).
    #[serde(default)]
    pub android_importance: Option<i32>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_png_b64: Option<String>,
    #[serde(default)]
    pub actions: Vec<Action>,

    // ── assigned by us, never sent by the phone ──────────────────────────────
    /// Which device it came from, so actions route back correctly.
    #[serde(default)]
    pub device_id: String,
    /// Unix seconds we received it.
    #[serde(default)]
    pub received_at: u64,
    /// Our class. Presentation only.
    #[serde(default)]
    pub class: String,
    /// Sort key: higher sorts first. Presentation only.
    #[serde(default)]
    pub rank: i32,
    /// Why this class was chosen, in words. Present so a wrong classification is
    /// debuggable from the UI instead of requiring a rebuild with logging.
    #[serde(default)]
    pub class_reason: String,
}

/// A class plus its rank and the human explanation.
struct Class(&'static str, i32, &'static str);

/// Classify from reported facts only.
///
/// Ranks are spaced by 10 so a future class can slot between two without renumbering,
/// and every path is `>= 0`: **nothing is ever ranked below the floor of the list**,
/// which is the type-level version of "demote only, never hide".
fn classify(n: &Notification) -> Class {
    let cat = n.android_category.as_deref().unwrap_or("");
    let imp = n.android_importance.unwrap_or(3);

    // A ringing phone outranks everything, and it is the one case where being late is
    // the same as being wrong.
    if cat == "call" {
        return Class("call", 100, "Android category = call");
    }
    if cat == "alarm" {
        return Class("alarm", 90, "Android category = alarm");
    }
    // Person-to-person. `msg` covers messaging apps; `social` and `email` are adjacent
    // but noisier, so they sit below.
    if cat == "msg" {
        return Class("message", 80, "Android category = msg");
    }
    if cat == "email" {
        return Class("message", 60, "Android category = email");
    }
    if cat == "social" {
        return Class("social", 50, "Android category = social");
    }
    if cat == "event" || cat == "reminder" {
        return Class("reminder", 70, "Android category = event/reminder");
    }
    // Ongoing, non-interactive: navigation, downloads, media transport. Useful to see,
    // never worth interrupting for — the classic case for demotion.
    if cat == "transport" || cat == "navigation" {
        return Class("transport", 40, "Android category = transport/navigation");
    }
    if cat == "progress" || (n.ongoing && cat.is_empty()) {
        return Class("progress", 30, "ongoing/progress notification");
    }
    if cat == "err" {
        return Class("error", 85, "Android category = err");
    }
    if cat == "sys" || cat == "status" || cat == "service" {
        return Class("system", 20, "Android category = sys/status/service");
    }
    // Marketing. The only class the phone declares that is *usually* noise — and even
    // here it is demoted to rank 10, not dropped.
    if cat == "promo" {
        return Class("promo", 10, "Android category = promo");
    }

    // No category declared. Fall back to the channel importance the app chose, which is
    // still the app's own statement rather than our guess.
    match imp {
        i if i >= 4 => Class("other-high", 65, "no category; channel importance high"),
        3 => Class("other", 35, "no category; channel importance default"),
        _ => Class("other-low", 15, "no category; channel importance low"),
    }
}

/// One row of the observation log: what the classifier saw, what it decided, how often.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Label {
    pub package: String,
    pub app_name: String,
    pub android_category: Option<String>,
    pub android_importance: Option<i32>,
    pub class: String,
    pub rank: i32,
    pub reason: String,
    pub count: u64,
    pub last_seen: u64,
}

pub struct NotificationPlugin {
    /// Live notifications, keyed by Android's own key so a repost replaces rather than
    /// duplicates — apps update a notification in place constantly (progress bars,
    /// message counts) and each update arrives as a fresh post.
    live: RwLock<HashMap<String, Notification>>,
    /// Everything seen, newest first, including dismissed ones. Separate from `live`
    /// because "what is in the shade now" and "what happened" are different questions and
    /// conflating them means a dismissed notification becomes unrecoverable.
    history: RwLock<std::collections::VecDeque<Notification>>,
    /// Icons by package. The phone sends each package's icon once; caching here is what
    /// makes that promise safe to keep.
    icons: RwLock<HashMap<String, String>>,
    /// The audit trail for T8.
    labels: RwLock<HashMap<String, Label>>,
    peers: Arc<Sessions>,
    /// Posts each notification as a real desktop notification.
    ///
    /// This is the point of the feature, not a decoration on it: a phone notification that only
    /// appears inside Orbit's own menu is something you have to go and look for, which is not what
    /// a notification is. Going through `org.freedesktop.Notifications` means it arrives in
    /// GNOME's tray like any other, live, and honours Do Not Disturb.
    desktop: Arc<DesktopNotifier>,
    /// Inspects each notification for a one-time code. Shares the instance with the D-Bus surface
    /// so there is one held code, not two.
    otp: Arc<super::otp::OtpPlugin>,
    /// Handles the one class this file must not present generically: a ringing phone.
    ///
    /// Same shape as `otp` above — the notification arrives here, and the plugin that knows what to
    /// do with it is handed the facts. It is reached from here rather than registered as a packet
    /// handler of its own because Android sends a call as a *notification*: there is no separate
    /// packet to route, and inventing one would mean a second phone-side code path that could
    /// disagree with this one.
    call: Arc<super::call::CallPlugin>,
    /// The light stack, for the notification flash.
    ///
    /// A `OnceLock` rather than a constructor argument because of ordering: this plugin is built with
    /// the rest of `Shared`, and the light stack does not exist until phase 4. Handing it over later
    /// is the smaller change — the alternative is hoisting the whole strip stack above the registry to
    /// make one optional dependency read nicer.
    ///
    /// Absent is a working state, not a broken one. A daemon with no strip still posts every
    /// notification; it simply has nothing to flash.
    light: std::sync::OnceLock<Arc<crate::integration::light::Light>>,
}

/// Whether this notification should be posted to the desktop at all.
///
/// ## Why `transport` is excluded, and why it is not merely a duplicate
///
/// Clearing the laptop's notification tray **paused the music playing on the phone**. That is not a
/// cosmetic complaint. A dismissal on the laptop is forwarded to the phone as `cancelNotification`, and
/// a MediaStyle notification *is* the player's session UI — cancelling it tells Android the session is
/// over, so the player stops. Reported 2026-08-27: *"when i clear the notification from my laptop, it
/// even dismmisses teh youtube music notification resulting in pausing of teh song playign in my
/// phone."*
///
/// Two fixes were possible and both are applied, because they cover different halves:
///
/// * **Do not forward the dismissal** for these — see `dismiss_travels`. That stops the damage even for a
///   notification that is already on screen.
/// * **Do not post them in the first place**, which is this function. A media bubble on the laptop is
///   also pure duplication: the popup already carries a media card with real transport controls and the
///   panel capsule already names the track. So the bubble was adding nothing and could pause your music.
///
/// The user's own suggestion, and it matches: *"you may not even show youtube music notification."*
///
/// ## The user list
///
/// Packages named in `~/.config/orbit/notify-excluded.json` are also dropped, as a plain JSON array of
/// package names. A real settings surface for this belongs with the other per-app choices rather than in
/// a file — `BACKLOG.md` has it — but the mechanism is here now so the file is usable today.
fn desktop_suppressed(class: &str, package: &str) -> bool {
    // Media transport. `navigation` shares this class and is arguably worth showing, but it shares the
    // hazard too: a turn-by-turn notification is also an ongoing session, and there is no field here
    // that separates the two.
    if class == "transport" {
        return true;
    }
    excluded_store()
        .read()
        .map(|g| g.contains(package))
        .unwrap_or(false)
}

/// Packages the user has excluded.
///
/// Cached rather than read per notification: this sits on the path of every notification that arrives,
/// and a file read there is a syscall per message for a list that changes about never. Behind a
/// `RwLock` rather than a `OnceLock` so [`set_excluded`] can correct it without a restart — the version
/// that needed one made the settings control look broken.
fn excluded_store() -> &'static RwLock<std::collections::HashSet<String>> {
    static EXCLUDED: std::sync::OnceLock<RwLock<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    EXCLUDED.get_or_init(|| RwLock::new(load_exclusions()))
}

fn load_exclusions() -> std::collections::HashSet<String> {
    let path = exclusions_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Default::default();
    };
    match serde_json::from_str::<Vec<String>>(&text) {
        Ok(v) => {
            tracing::info!(count = v.len(), path = %path.display(), "notification exclusions loaded");
            v.into_iter().collect()
        }
        Err(e) => {
            // Said out loud. A malformed exclusion list silently behaving as empty is how someone
            // concludes the feature does not work.
            tracing::warn!(path = %path.display(), "could not parse the exclusion list: {e}");
            Default::default()
        }
    }
}

fn exclusions_path() -> std::path::PathBuf {
    dirs_config().join("orbit/notify-excluded.json")
}

/// The excluded packages, for anything that wants to show or edit the list.
pub fn excluded_list() -> Vec<String> {
    let mut v: Vec<String> = excluded_store()
        .read()
        .map(|g| g.iter().cloned().collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Add or remove one package, and persist.
///
/// A `RwLock` rather than the `OnceLock` this started as, because a list read once at startup means an
/// edit does nothing until a restart — and a settings control that appears to work and does not is worse
/// than one that is missing. The file is still the record; this is a cache that can now be corrected.
pub fn set_excluded(package: &str, excluded: bool) -> Result<Vec<String>, String> {
    if package.trim().is_empty() {
        return Err("a package name is needed".into());
    }
    {
        let mut g = excluded_store()
            .write()
            .map_err(|_| "the exclusion list is poisoned".to_string())?;
        if excluded {
            g.insert(package.to_string());
        } else {
            g.remove(package);
        }
    }
    let list = excluded_list();
    let path = exclusions_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Written through a temp file and renamed, so a crash mid-write cannot leave a half-parsed list —
    // which `load_exclusions` would then report as empty and silently stop excluding anything.
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string(&list).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("could not replace {}: {e}", path.display()))?;
    tracing::info!(package, excluded, "notification exclusion changed");
    Ok(list)
}

fn dirs_config() -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        })
}

/// Whether dismissing this on the laptop should also clear it on the phone.
///
/// `false` for media, because cancelling a MediaStyle notification stops the player. Everything else
/// travels, which is the behaviour the two-way dismissal sync exists for and which is right: a message
/// dealt with on one device should not still be waiting on the other.
pub fn dismiss_travels(class: &str) -> bool {
    class != "transport"
}

/// What colour a notification of this class should flash, or `None` for "do not flash".
///
/// Pure, and the whole of the policy, because the interesting half is what is **excluded**. A flash is
/// an interruption aimed across the room, and the classes left out here are the ones that arrive in
/// bulk: a download's progress bar reposts constantly, and a strip that blinked for each one would be
/// a strobe rather than a signal. Same reasoning as the classifier's demote-never-hide rule, applied
/// to the one channel where "show everything" is actively harmful.
fn flash_colour(class: &str) -> Option<[u8; 3]> {
    match class {
        // A ringing phone. The one case where being missed is the same as being broken.
        "call" => Some([0, 255, 80]),
        "alarm" | "error" => Some([255, 40, 0]),
        "message" => Some([0, 120, 255]),
        "reminder" => Some([255, 160, 0]),
        "social" => Some([160, 0, 255]),
        "other-high" => Some([200, 200, 200]),
        // No category declared, default importance. Included — dimly — after checking what actually
        // lands in this bucket: `classify` puts *ongoing and progress* notifications in their own
        // classes below, so what is left here is an app that chose to interrupt and simply never filled
        // in a category field. That is most apps. Excluding it would have made the whole feature look
        // broken while behaving exactly as designed.
        "other" => Some([90, 90, 90]),
        // progress, transport, system, promo, other-low: seen in the list, never on the wall.
        _ => None,
    }
}

/// How long a flash lasts. Long enough to catch out of the corner of an eye, short enough that two
/// notifications in a row read as two events.
const FLASH_MS: u32 = 450;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl NotificationPlugin {
    pub fn new(
        peers: Arc<Sessions>,
        desktop: Arc<DesktopNotifier>,
        otp: Arc<super::otp::OtpPlugin>,
        call: Arc<super::call::CallPlugin>,
    ) -> Self {
        Self {
            live: RwLock::new(Default::default()),
            history: RwLock::new(Default::default()),
            icons: RwLock::new(Default::default()),
            labels: RwLock::new(Default::default()),
            peers,
            desktop,
            otp,
            call,
            light: std::sync::OnceLock::new(),
        }
    }

    /// Hand over the light stack once it exists. Later calls are ignored — see the field note.
    pub fn attach_light(&self, light: Arc<crate::integration::light::Light>) {
        let _ = self.light.set(light);
    }

    /// The class of a live notification, for callers deciding what an action means.
    ///
    /// Exists so the dismissal path can ask "is this media?" without duplicating the classifier. Returns
    /// `None` once the notification is gone, and a caller should treat that as "do not forward": a
    /// dismissal for something we no longer know about is not worth guessing at.
    pub fn class_of(&self, key: &str) -> Option<String> {
        self.live.read().ok()?.get(key).map(|n| n.class.clone())
    }

    pub fn desktop(&self) -> Arc<DesktopNotifier> {
        self.desktop.clone()
    }

    /// Live notifications, ranked. **No filtering happens here** — see the module note.
    pub fn list(&self) -> Vec<Notification> {
        let Ok(l) = self.live.read() else { return Vec::new() };
        let mut v: Vec<Notification> = l.values().cloned().collect();
        // Rank first, then recency. Ordering is the entire mechanism by which a class
        // "demotes" something.
        v.sort_by(|a, b| {
            b.rank
                .cmp(&a.rank)
                .then_with(|| b.when.unwrap_or(0).cmp(&a.when.unwrap_or(0)))
                .then_with(|| b.received_at.cmp(&a.received_at))
        });
        // Attach the cached icon on the way out.
        if let Ok(icons) = self.icons.read() {
            for n in &mut v {
                if n.icon_png_b64.is_none() {
                    n.icon_png_b64 = icons.get(&n.package).cloned();
                }
            }
        }
        v
    }

    pub fn history(&self) -> Vec<Notification> {
        self.history.read().map(|h| h.iter().cloned().collect()).unwrap_or_default()
    }

    /// The classifier's audit trail, busiest first. This is what makes T8 reviewable:
    /// read it after a day of real traffic and every wrong class is visible with the
    /// inputs that produced it.
    pub fn labels(&self) -> Vec<Label> {
        let Ok(l) = self.labels.read() else { return Vec::new() };
        let mut v: Vec<Label> = l.values().cloned().collect();
        v.sort_by(|a, b| b.count.cmp(&a.count));
        v
    }

    /// Is anything ringing right now? The island's call-ring animation hangs off this.
    pub fn active_call(&self) -> Option<Notification> {
        self.list().into_iter().find(|n| n.class == "call")
    }

    pub fn counts_by_class(&self) -> serde_json::Value {
        let mut m: HashMap<String, u64> = HashMap::new();
        for n in self.list() {
            *m.entry(n.class.clone()).or_default() += 1;
        }
        serde_json::to_value(m).unwrap_or(serde_json::Value::Null)
    }

    /// Send an action back to the phone. `action` is `dismiss|activate|action|reply`.
    pub async fn act(&self, key: &str, action: &str, value: &str) -> Result<(), String> {
        let n = self
            .live
            .read()
            .ok()
            .and_then(|l| l.get(key).cloned())
            .or_else(|| self.history().into_iter().find(|n| n.key == key))
            .ok_or_else(|| format!("no notification '{key}'"))?;

        let body = match action {
            "dismiss" => serde_json::json!({"op": "dismiss", "key": key}),
            "activate" => serde_json::json!({"op": "activate", "key": key}),
            "action" => {
                let idx: u32 = value
                    .parse()
                    .map_err(|_| format!("action needs a numeric index, got '{value}'"))?;
                if !n.actions.iter().any(|a| a.index == idx) {
                    return Err(format!(
                        "'{}' has no action {idx} (it has {})",
                        n.app_name,
                        n.actions.len()
                    ));
                }
                serde_json::json!({"op": "action", "key": key, "index": idx})
            }
            "reply" => {
                let reply_idx = n
                    .actions
                    .iter()
                    .find(|a| a.is_reply)
                    .map(|a| a.index)
                    .ok_or_else(|| {
                        format!("'{}' has no inline reply action", n.app_name)
                    })?;
                if value.is_empty() {
                    return Err("reply text is empty".into());
                }
                serde_json::json!({
                    "op": "reply", "key": key, "index": reply_idx, "text": value
                })
            }
            other => {
                return Err(format!(
                    "unknown action '{other}'; expected dismiss|activate|action|reply"
                ))
            }
        };

        let sent = self
            .peers
            .send_to(&n.device_id, Packet::Plugin { plugin: "notification".into(), body })
            .await;
        if !sent {
            return Err(format!("phone '{}' is not connected", n.device_id));
        }
        // Dismissing locally as well, rather than waiting for the phone's `removed`:
        // the phone may be killed before it gets to answer (§3.4), and a dismissed
        // notification that stays on screen reads as a broken button.
        if action == "dismiss" {
            if let Ok(mut l) = self.live.write() {
                l.remove(key);
            }
            self.desktop.close(key).await;
        }
        Ok(())
    }

    /// Ask every connected phone to re-post its shade.
    ///
    /// Called on session open. The phone's listener service is killed and restarted
    /// independently of its socket, so without this the laptop's list silently drifts
    /// from reality and the only fix a user could find would be rebooting something.
    pub async fn request_sync(&self) -> usize {
        self.peers
            .broadcast(Packet::Plugin {
                plugin: "notification".into(),
                body: serde_json::json!({"op": "sync_request"}),
            })
            .await
    }

    fn record_label(&self, n: &Notification) {
        // Key on the inputs, not the output: two packages that both land in "message"
        // are separate observations, and that is the point of the log.
        let key = format!(
            "{}|{}|{}",
            n.package,
            n.android_category.as_deref().unwrap_or("-"),
            n.android_importance.unwrap_or(-1)
        );
        if let Ok(mut m) = self.labels.write() {
            let e = m.entry(key).or_insert_with(|| Label {
                package: n.package.clone(),
                app_name: n.app_name.clone(),
                android_category: n.android_category.clone(),
                android_importance: n.android_importance,
                class: n.class.clone(),
                rank: n.rank,
                reason: n.class_reason.clone(),
                count: 0,
                last_seen: 0,
            });
            e.count += 1;
            e.last_seen = now();
        }
    }
}

#[async_trait::async_trait]
impl Plugin for NotificationPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "notification",
            display_name: "Notifications",
            description: "Phone notifications, with reply and dismiss. Categorised for \
                          ordering only — nothing is ever hidden (§6).",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Measured shape: a notification body is ~500 bytes; an app icon is a few KiB and
        // sent once per package, so it amortises to nothing. Idle is zero — this is
        // entirely event-driven off Android's listener callback.
        let icons: u64 = self
            .icons
            .read()
            .map(|m| m.values().map(|v| v.len() as u64).sum())
            .unwrap_or(0);
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 60_000,
            laptop_rss_bytes: icons + (MAX_HISTORY * 700) as u64,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // The permission that gates this lives on the phone, so the laptop cannot check
        // it. Reporting Ready-with-no-data would hide the single most common failure —
        // the grant never being given — so say what to check, on the device that has it.
        if self.list().is_empty() && self.history().is_empty() {
            PluginState::Degraded {
                reason: "no notifications received yet. If the phone is connected, the \
                         listener grant is probably missing: Settings → Notifications → \
                         Special access → Notification access → Orbit. On Android 13 open \
                         App info → ⋮ → Allow restricted settings first."
                    .into(),
            }
        } else {
            PluginState::Active
        }
    }

    async fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "live": self.list(),
            "count": self.list().len(),
            "by_class": self.counts_by_class(),
            "active_call": self.active_call(),
            "labelled_shapes": self.labels().len(),
        })
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            "post" => {
                let mut n: Notification = match serde_json::from_value(body) {
                    Ok(n) => n,
                    Err(e) => {
                        tracing::warn!("notification: undecodable post: {e}");
                        return;
                    }
                };
                if n.key.is_empty() {
                    tracing::warn!("notification: post with no key; ignored");
                    return;
                }
                n.device_id = device_id.to_string();
                n.received_at = now();

                // Cache and strip the icon: one copy, in the icons map.
                if let Some(icon) = n.icon_png_b64.take() {
                    if !n.package.is_empty() {
                        if let Ok(mut m) = self.icons.write() {
                            m.insert(n.package.clone(), icon);
                        }
                    }
                }

                // Checked before classification, because a bank's OTP is usually `category: msg`
                // and would otherwise just be another message. Detection is narrow enough that a
                // non-OTP notification costs a substring scan and nothing else.
                self.otp.observe(
                    &n.app_name,
                    n.title.as_deref().unwrap_or(""),
                    n.text.as_deref().unwrap_or(""),
                );

                let Class(class, rank, reason) = classify(&n);
                n.class = class.to_string();
                n.rank = rank;
                n.class_reason = reason.to_string();
                self.record_label(&n);

                tracing::info!(
                    app = %n.app_name, class = %n.class, rank = n.rank,
                    title = ?n.title, "notification"
                );

                // A ringing phone goes to the call plugin first, and it may take over presenting
                // it. Only presenting — the entry is still stored and still listed below, because
                // §6's rule is about the list and this is about which of two bubbles appears. Two
                // bubbles for one call is the real hazard: one would carry the dialer's own
                // PendingIntent buttons and one the laptop's key events, and the user would have
                // to guess which Answer works.
                let handled_as_call = self.call.observe(&n).await;

                // Flash the strip — for a notification that is genuinely a new *event*.
                //
                // Two different questions, because the two cases fail differently.
                //
                // A call is presented by the call plugin, so `would_announce` never sees it; and a
                // ringing call notification reposts constantly as its duration ticks, so the content
                // hash changes every second. For a call, then, first sight of the key is the event.
                //
                // Everything else asks the desktop notifier, which already knows the difference
                // between "the phone resent its whole shade" and "something happened". See
                // `would_announce` for the two bugs that answer prevents.
                //
                // Both are read *before* the store below — the only ordering that works, since after
                // it every notification looks like one already seen.
                let already_live =
                    self.live.read().map(|l| l.contains_key(&n.key)).unwrap_or(false);
                let flash_worthy = if handled_as_call {
                    !already_live
                } else {
                    self.desktop
                        .would_announce(
                            &n.key,
                            if n.app_name.is_empty() { &n.package } else { &n.app_name },
                            n.title.as_deref().unwrap_or(""),
                            n.text.as_deref().or(n.sub_text.as_deref()).unwrap_or(""),
                            &n.class,
                            n.actions.len(),
                            n.when.unwrap_or(0),
                        )
                        .await
                };
                if flash_worthy {
                    if let (Some(light), Some(rgb)) = (self.light.get(), flash_colour(&n.class)) {
                        // Fired, not awaited. A strip whose Wi-Fi has stalled must not hold up the
                        // desktop bubble below — the notification is the feature and the flash is
                        // the decoration, and that order has to survive a bad network.
                        let light = light.clone();
                        let (class, app) = (n.class.clone(), n.app_name.clone());
                        tokio::spawn(async move {
                            match light.flash(rgb, FLASH_MS).await {
                                // `false` is the `notify_flash` preference being off, which is a
                                // setting rather than a failure — worth distinguishing in the log,
                                // because "the strip did not flash" has two very different causes.
                                Ok(true) => tracing::info!(
                                    app = %app, class = %class, rgb = ?rgb,
                                    "flashed the strip for a notification"
                                ),
                                Ok(false) => tracing::debug!(
                                    "notification flash suppressed by the notify_flash preference"
                                ),
                                Err(e) => tracing::info!(
                                    "notification flash did not reach the strip: {e}"
                                ),
                            }
                        });
                    }
                }

                // Post to the desktop before storing, so the bubble appears as close to the
                // phone's own notification as the network allows. Nothing here polls: this runs
                // on the packet, which arrives on the phone's notification callback.
                let icon_for_post = self
                    .icons
                    .read()
                    .ok()
                    .and_then(|m| m.get(&n.package).cloned());
                let actions: Vec<(u32, String, bool)> = n
                    .actions
                    .iter()
                    .map(|a| (a.index, a.title.clone(), a.is_reply))
                    .collect();
                // Suppressed classes are still stored, listed and flashed — only the desktop bubble is
                // withheld. §6's demote-only-never-hide rule is about the *list*, and this is about
                // which bubbles appear; conflating them would hide a notification from the user's own
                // history, which is the thing that rule protects.
                let suppress = desktop_suppressed(&n.class, &n.package);
                if !handled_as_call && !suppress {
                    self.desktop
                        .post(
                            &n.key,
                            if n.app_name.is_empty() { &n.package } else { &n.app_name },
                            &n.package,
                            n.title.as_deref().unwrap_or(""),
                            // Prefer the fuller text where an app provided both.
                            n.text.as_deref().or(n.sub_text.as_deref()).unwrap_or(""),
                            &n.class,
                            icon_for_post.as_deref(),
                            &actions,
                            // Absent means unknown, and 0 is a fine stand-in: an app that never
                            // sets `when` gets content-only deduplication, which is the best
                            // available.
                            n.when.unwrap_or(0),
                        )
                        .await;
                }

                if let Ok(mut l) = self.live.write() {
                    l.insert(n.key.clone(), n.clone());
                }
                if let Ok(mut h) = self.history.write() {
                    // Collapse consecutive updates of the same notification in history —
                    // a download's progress bar would otherwise be 400 entries.
                    if h.front().is_some_and(|f| f.key == n.key) {
                        h.pop_front();
                    }
                    h.push_front(n);
                    while h.len() > MAX_HISTORY {
                        h.pop_back();
                    }
                }
            }
            "removed" => {
                let Some(key) = body.get("key").and_then(|v| v.as_str()) else { return };
                if let Ok(mut l) = self.live.write() {
                    l.remove(key);
                }
                // Clear the desktop bubble too. Otherwise dismissing something on the phone
                // leaves it sitting in GNOME's tray, and the two devices disagree about what is
                // outstanding — which is exactly the thing notification sync is supposed to fix.
                self.desktop.close(key).await;
                // And the call bubble, if this was the call's notification. That removal is the
                // only signal the laptop gets that the other end hung up, since nothing polls.
                self.call.removed(key).await;
                tracing::debug!(%key, "notification removed on phone");
            }
            other => tracing::debug!(op = %other, "notification: op meant for the phone"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_progress_bar_never_reaches_the_wall() {
        // The bug this guards is a strobe, not a missing feature: Android reposts a progress
        // notification constantly, so any class that arrives in bulk must not flash.
        for quiet in ["progress", "transport", "system", "promo", "other-low"] {
            assert_eq!(flash_colour(quiet), None, "{quiet} should not flash");
        }
    }

    #[test]
    fn the_things_worth_looking_up_for_do_flash() {
        for loud in ["call", "alarm", "error", "message", "reminder", "social", "other-high", "other"] {
            assert!(flash_colour(loud).is_some(), "{loud} should flash");
        }
    }

    #[test]
    fn a_ringing_phone_is_not_the_same_colour_as_an_alarm() {
        // Two classes that both matter and mean different things. Identical colours would make the
        // flash carry no information beyond "something happened".
        assert_ne!(flash_colour("call"), flash_colour("alarm"));
        assert_ne!(flash_colour("message"), flash_colour("call"));
    }
}
