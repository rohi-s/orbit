//! orbitd — the Orbit daemon.
//!
//! Architecture (PROJECT_PLAN §1.1): this process does all the real work. The
//! GNOME Shell extension is UI only and talks to us over D-Bus. The one deliberate
//! exception is clipboard capture, which must live in the extension because
//! `Meta.Selection` only exists inside gnome-shell.
//!
//! Phase 1 scope: capability system, D-Bus surface, systemd user unit. Transport
//! and plugins land next.

mod auth;
mod ambient;
mod automation;
mod capability;
mod integration;
mod plugin;
mod protocol;
mod scan;
mod screenguard;
mod stream;
mod suspend;
mod transport;
mod voice;

use zbus::connection;

// `snapshot()` and friends are trait methods, so the trait has to be in scope for the
// D-Bus layer to call them on an `Arc<ConcretePlugin>`.
use plugin::Plugin as _;

/// D-Bus surface. Names derive from the project name and must stay stable — the
/// Shell extension, Android app and browser extension all bind to them.
const DBUS_NAME: &str = "dev.orbit.Daemon";
const DBUS_PATH: &str = "/dev/orbit/Daemon";

/// Peers we have seen, keyed by device id.
type PeerMap = std::sync::Arc<tokio::sync::RwLock<
    std::collections::HashMap<String, (protocol::Identity, String)>>>;

/// Addresses we have actually seen peers at, so the link probe measures the device
/// rather than the route's gateway.
type PeerAddrs = std::sync::Arc<tokio::sync::RwLock<Vec<std::net::IpAddr>>>;

struct Daemon {
    manifest: capability::LaptopManifest,
    plugins: std::sync::Arc<plugin::Registry>,
    tls_id: std::sync::Arc<protocol::tls::Identity>,
    sessions: std::sync::Arc<protocol::session::Sessions>,
    /// Handles to the plugin instances the D-Bus surface drives directly. One instance
    /// each, shared with the registry — see `plugin::Shared`.
    shared: plugin::Shared,
    light: std::sync::Arc<integration::light::Light>,
    esp: std::sync::Arc<integration::esp::Esp>,
    profiles: std::sync::Arc<automation::profiles::Profiles>,
    proximity: std::sync::Arc<automation::proximity::Proximity>,
    api: std::sync::Arc<automation::Api>,
    stream_mgr: std::sync::Arc<stream::Manager>,
    /// Guards *this machine's* screen against remote-initiated capture. The phone has its own for the
    /// phone's screen — see the module note on why the secret lives with the screen it protects.
    screenguard: std::sync::Arc<screenguard::Guard>,
    /// The phone's screen passphrase, in memory only. See `mirror_remember_phone`.
    peer_secret: std::sync::Arc<screenguard::PeerSecret>,
    voice: std::sync::Arc<voice::VoiceEngine>,
    wake: std::sync::Arc<voice::wake::Wake>,
    ambient: std::sync::Arc<ambient::Ambient>,
    /// Controls the phone over ADB. See the module note: injecting input needs a privilege no
    /// third-party Android app can hold, which is why this is on the laptop side.
    phone: std::sync::Arc<integration::phone_control::PhoneControl>,
    /// The desktop notifier, so operations driven from D-Bus can report their result the same way an
    /// arriving file does. Without it, finishing a document from the CLI would be silent — the exact
    /// complaint that started this work.
    desktop: std::sync::Arc<integration::desktop_notify::DesktopNotifier>,
    /// Created lazily, on first enable. Opening a RemoteDesktop session eagerly would mean
    /// holding one — and, in the absolute case, a virtual monitor — for the daemon's whole life
    /// just in case someone wants it.
    input: std::sync::Arc<tokio::sync::RwLock<Option<std::sync::Arc<stream::input::VirtualInput>>>>,
    /// The session bus, kept so a RemoteDesktop session can be opened on demand.
    conn: zbus::Connection,
    device_id: String,
    peers: PeerMap,
    peer_addrs: PeerAddrs,
}

// ── virtual-input opt-in, remembered across restarts ───────────────────────
/// Where the virtual-input opt-in is remembered.
///
/// Off on a *first ever* run is the right default — this is remote control of the desktop, not a data
/// feature. Off again after every daemon restart is not: the user has already said yes, and being made
/// to repeat it each time is friction on the feature rather than safety. The screen guard's master
/// switch persists for the same reason.
fn input_pref_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit/input.json")
}

/// Remember one boolean setting across restarts, by name.
///
/// Generic because this is the **fourth** setting to need it, and the first three each grew their own
/// copy — ambient lighting, the input opt-in, and the laptop's volume slider. Every one of them shipped
/// broken in the same way first: switched on, worked, and was silently off again after the next daemon
/// restart. The user has reported that symptom three separate times, which is three times too many for a
/// pattern this mechanical.
///
/// Temp file plus rename, so a crash mid-write cannot leave a file that parses as the opposite of what was
/// asked for. Failures are swallowed on purpose: not remembering a preference is a disappointment, and
/// refusing to apply it because it could not be written down would be worse.
/// Remember where a peer has been reachable, so a restart does not have to rediscover it.
///
/// In `~/.local/share/orbit` rather than `~/.config`: this is observed state, not a setting the user
/// chose, and deleting it costs nothing but one discovery round.
fn remember_peer_addrs(addrs: &[std::net::IpAddr]) {
    let path = peer_addrs_path();
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(json) = serde_json::to_vec(addrs) else { return };
    // Temp file then rename, so a daemon killed mid-write leaves the old list rather than a truncated one.
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Same `XDG_DATA_HOME` convention as `plugin::photos`, which is the other thing here that stores observed
/// state rather than a setting.
fn peer_addrs_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local/share")
        });
    base.join("orbit/peer-addrs.json")
}

/// Addresses a peer was last reachable at, or empty. A malformed file is treated as empty rather than
/// fatal: the worst case is one broadcast-only discovery round, which is what happened before this existed.
fn recall_peer_addrs() -> Vec<std::net::IpAddr> {
    std::fs::read_to_string(peer_addrs_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn remember_flag(name: &str, on: bool) {
    let p = flag_path(name);
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::json!({ "enabled": on }).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

pub fn recall_flag(name: &str) -> Option<bool> {
    let text = std::fs::read_to_string(flag_path(name)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("enabled")?.as_bool()
}

fn flag_path(name: &str) -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join(format!("orbit/{name}.json"))
}

/// Where the ambient-lighting on/off choice is kept.
///
/// Ambient had no persistence at all, and the consequence was invisible rather than loud: a daemon
/// restart silently stopped the lights. Nothing announced it — `ambient status` simply said
/// `running: false` next to a frame counter that proved it had been working a moment earlier. Anyone
/// who had switched it on had to notice the room had gone dark and switch it on again, without ever
/// being told why. The input opt-in below already learned this lesson; this is the same fix.
fn ambient_pref_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit/ambient.json")
}

/// Crate-visible because `plugin::lights` writes it too: selecting a music or screen source from the
/// phone *is* enabling ambient lighting, and it has to land in the file the supervisor reads rather
/// than in a second copy of the same fact.
pub fn remember_ambient_pref(on: bool, mode: ambient::Mode) {
    let p = ambient_pref_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Written to a temp file and renamed, so a crash mid-write cannot leave a half-written file that
    // parses as something other than what was asked for.
    let tmp = p.with_extension("json.tmp");
    let body = serde_json::json!({"enabled": on, "mode": mode.as_str()}).to_string();
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// The remembered on/off choice, or `None` if it was never given.
///
/// The mode is read separately by [`recall_ambient_mode`] rather than returned as a tuple, because the
/// two are independently absent: a file written before modes existed has `enabled` and no `mode`, and
/// that must keep restoring the lights rather than being treated as unreadable.
pub fn recall_ambient_pref() -> Option<bool> {
    let text = std::fs::read_to_string(ambient_pref_path()).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("enabled")?.as_bool()
}

/// The remembered mode, or the default when the file predates modes or names one that no longer exists.
pub fn recall_ambient_mode() -> ambient::Mode {
    std::fs::read_to_string(ambient_pref_path())
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("mode")?.as_str().and_then(ambient::Mode::parse))
        .unwrap_or_default()
}

fn remember_input_pref(on: bool, mode: &str) {
    let p = input_pref_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let body = serde_json::json!({"enabled": on, "mode": mode}).to_string();
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// The remembered opt-in, or `None` if it was never given.
pub fn recall_input_pref() -> Option<(bool, String)> {
    let text = std::fs::read_to_string(input_pref_path()).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let on = v.get("enabled")?.as_bool()?;
    let mode = v.get("mode").and_then(|m| m.as_str()).unwrap_or("").to_string();
    Some((on, mode))
}


#[zbus::interface(name = "dev.orbit.Daemon1")]
impl Daemon {
    /// Full capability manifest as JSON. The extension renders Available /
    /// Unavailable-with-reason / Degraded directly from this (§3.2).
    async fn capabilities(&self) -> String {
        serde_json::to_string(&self.manifest).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// Everything that is not fully working, in plain language. Cheap for the UI
    /// to poll and the first thing to look at when a feature seems missing.
    async fn limitations(&self) -> Vec<String> {
        // Merged from three sources: the hardware manifest, the ESP integration, and
        // streaming. Kept as one list because a user asking "what is not working" does not
        // care which subsystem owns the answer.
        let mut v = self.manifest.limitations();

        // Drop the manifest's clipboard line once the Shell bridge has actually registered.
        //
        // `manifest` is a snapshot taken at startup, and the extension comes and goes
        // independently — a Shell reload, a logout, the user toggling it. Reporting the
        // startup answer is the same stale-snapshot bug that made `plugin-cost` claim no phone
        // had reported while the report sat in memory, and a stale reason is worse than none
        // because it sends people to the wrong place. The clipboard plugin's own probe is live,
        // so let that be the single source of truth for this one.
        if self.shared.clipboard.bridge_connected() {
            v.retain(|l| !l.starts_with("clipboard:"));
        }

        // Same treatment for ambient lighting, and for the same reason.
        //
        // HyperHDR is a service the user starts and stops independently of this daemon, so its
        // reachability at startup says nothing about now. Observed directly: HyperHDR was started
        // mid-session, the client connected to it happily and its self-test passed, and this list
        // still insisted it was unreachable. A live check costs one loopback connection.
        //
        // Checked positively rather than negatively — if HyperHDR is *still* unreachable the
        // manifest's line is correct and stays.
        if self.light.status().await.reachable {
            v.retain(|l| !l.starts_with("ambient lighting:"));
        }

        // The ESP integration, which the comment above has always claimed was merged here and
        // which in fact never was — so its notes have been invisible until now.
        v.extend(self.esp.limitations().await);
        v.extend(self.stream_mgr.limitations());
        v
    }

    /// Liveness check. The `ping` plugin of §7 Phase 1, in its simplest form.
    async fn ping(&self) -> String {
        "pong".to_string()
    }

    /// Measure every available transport path right now and return the results as
    /// JSON. Deliberately on-demand rather than cached: Phase 0 saw the USB
    /// interface name change between sessions (`enp0s20f0u2` → `enp0s20f0u1`), so
    /// anything cached goes stale in a way that is hard to notice.
    async fn probe_links(&self) -> String {
        let addrs = self.peer_addrs.read().await.clone();
        let q = transport::probe::probe_all_with_peers(30, 20, &addrs).await;
        serde_json::to_string(&q).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// For each feature, is the current best link good enough — and if not, why?
    ///
    /// This is §2.3's contract in one call: video and input are judged on
    /// *different* axes, so a link can legitimately pass mirroring and fail typing.
    async fn link_verdicts(&self) -> Vec<(String, String, String)> {
        let addrs = self.peer_addrs.read().await.clone();
        let qualities = transport::probe::probe_all_with_peers(30, 20, &addrs).await;
        let best = transport::probe::best(&qualities);
        transport::ALL_REQUIREMENTS
            .iter()
            .map(|req| {
                let (state, detail) = match req.evaluate(best) {
                    transport::LinkVerdict::Ok => (
                        "ok".to_string(),
                        best.map(|b| {
                            let n = |v: Option<f64>| {
                                v.map(|x| format!("{x:.2} ms")).unwrap_or_else(|| "—".into())
                            };
                            format!(
                                "{} — {} rtt, {} jitter, {:.1}% loss",
                                b.kind.label(), n(b.rtt_ms), n(b.jitter_ms), b.loss_pct
                            )
                        })
                        .unwrap_or_default(),
                    ),
                    transport::LinkVerdict::Insufficient { reason } => {
                        ("insufficient".to_string(), reason)
                    }
                    transport::LinkVerdict::Unknown => {
                        ("unknown".to_string(), "no link measured".to_string())
                    }
                };
                (req.name.to_string(), state, detail)
            })
            .collect()
    }

    /// Registered plugins: `(id, display_name, state, reason)`. A plugin that
    /// cannot run reports *why* (§3.2), never silently vanishes from the list.
    async fn plugins(&self) -> Vec<(String, String, String, String)> {
        // Re-probe before answering rather than trusting the state from registration.
        //
        // Availability genuinely changes at runtime: a phone connects, the Shell extension
        // appears or vanishes, a cost report arrives. Reporting the startup snapshot meant
        // `plugin-cost` still said "no phone has reported cost figures yet" while the
        // report was sitting in memory — a stale reason is worse than no reason, because it
        // sends people looking in the wrong place.
        //
        // Cheap enough to do on every call: eight probes, none of which does more than
        // read an atomic or stat a directory.
        self.plugins.reprobe(&self.manifest).await;
        self.plugins.list().await
    }

    /// The performance matrix (§4.3): measured cost per plugin plus totals.
    /// Phone-side fields are null until the companion app reports them — a
    /// deliberate null beats a plausible guess.
    async fn cost_report(&self) -> String {
        serde_json::to_string(&self.plugins.cost_report().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// Current data from every plugin.
    async fn plugin_snapshot(&self) -> String {
        serde_json::to_string(&self.plugins.snapshot_all().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// Broadcast our identity on every interface. Returns how many targets were
    /// reached. Peers that see it connect back over TLS.
    async fn announce(&self) -> String {
        let plugins: Vec<String> =
            self.plugins.list().await.into_iter().map(|(id, ..)| id).collect();
        let ident = protocol::discovery::with_local_addresses(
            protocol::discovery::build_identity(&self.device_id, &self.manifest, plugins),
        )
        .await;
        match protocol::discovery::announce(&ident).await {
            Ok(n) => format!("announced on {n} broadcast address(es)"),
            Err(e) => format!("announce failed: {e}"),
        }
    }

    /// Peers seen so far: `(device_id, name, type, tls_fingerprint)`.
    async fn peers(&self) -> Vec<(String, String, String, String)> {
        self.peers
            .read()
            .await
            .values()
            .map(|(id, fp)| {
                (
                    id.device_id.clone(),
                    id.device_name.clone(),
                    format!("{:?}", id.device_type).to_lowercase(),
                    fp.clone(),
                )
            })
            .collect()
    }

    /// Loopback handshake against our own TLS listener.
    ///
    /// Proves certificate generation, *mutual* TLS, the role inversion, and
    /// newline-JSON framing without needing the phone. Run this before blaming the
    /// network for a pairing failure.
    async fn protocol_self_test(&self) -> String {
        let plugins: Vec<String> =
            self.plugins.list().await.into_iter().map(|(id, ..)| id).collect();
        let ident = protocol::discovery::with_local_addresses(
            protocol::discovery::build_identity(&self.device_id, &self.manifest, plugins),
        )
        .await;
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], protocol::PORT));
        match protocol::discovery::connect_to_peer(addr, self.tls_id.clone(), ident).await {
            Ok(fp) => {
                let ours = &self.tls_id.fingerprint;
                if &fp == ours {
                    format!("PASS — mutual TLS ok, fingerprint matches our own ({fp})")
                } else {
                    format!("PASS(handshake) but fingerprint {fp} != ours {ours}")
                }
            }
            Err(e) => format!("FAIL — {e}"),
        }
    }

    /// Clipboard text captured by the Shell extension.
    ///
    /// This is the §1.1 exception made concrete: `Meta.Selection` exists only inside
    /// gnome-shell, so the extension captures and calls this. Everything after — dedup,
    /// sensitive-value filtering, history, forwarding to the phone — happens here.
    async fn clipboard_push(&self, text: &str) -> bool {
        self.shared.clipboard.ingest_and_forward(text, "laptop").await
    }

    /// Take an image the Shell extension has already written to a file into the clipboard history.
    ///
    /// A path rather than the bytes, deliberately: a screenshot is megabytes and D-Bus is the wrong
    /// pipe for that — the extension writes the file, this reads it. The daemon already stores images
    /// by path (`ImageInfo`), so nothing is copied twice.
    ///
    /// Exists because the extension could only ever capture *text*: `St.Clipboard.get_text` is what
    /// `clipboard.js` called, so a copied screenshot was silently ignored while the whole
    /// image-in-history machinery sat unused behind `ingest_image`.
    async fn clipboard_ingest_image(&self, path: &str, mime: &str) -> String {
        match self
            .shared
            .clipboard
            .ingest_image(std::path::Path::new(path), mime, "laptop")
            .await
        {
            Ok(()) => serde_json::json!({"ok": true}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// The laptop's own media players, as MPRIS reports them.
    async fn desk_media(&self) -> String {
        self.shared.deskmedia.refresh().await;
        self.shared.deskmedia.snapshot().await.to_string()
    }

    /// Play, pause, toggle, next, previous or stop. Empty `player` targets whatever is playing.
    async fn desk_media_command(&self, player: &str, action: &str) -> String {
        match self.shared.deskmedia.command(player, action).await {
            Ok(id) => serde_json::json!({"ok": true, "player": id}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Jump to an absolute position, in milliseconds.
    async fn desk_media_seek(&self, player: &str, position_ms: i64) -> String {
        match self.shared.deskmedia.seek_to(player, position_ms).await {
            Ok(()) => serde_json::json!({"ok": true}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Set that player's own volume, 0.0–1.0. Not the system volume.
    /// Show or hide a laptop volume slider in the phone's volume panel.
    async fn desk_media_volume_keys(&self, on: bool) -> u32 {
        self.shared.deskmedia.set_volume_keys(on).await as u32
    }

    /// The laptop's master output volume, 0.0-1.0. Distinct from a player's own volume.
    async fn desk_media_master_volume(&self, level: f64) -> String {
        match self.shared.deskmedia.set_master_volume(level).await {
            Ok(()) => serde_json::json!({"ok": true, "level": level}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    async fn desk_media_volume(&self, player: &str, level: f64) -> String {
        match self.shared.deskmedia.set_volume(player, level).await {
            Ok(v) => serde_json::json!({"ok": true, "volume": v}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Send a link to the phone. Only http and https are accepted.
    async fn link_send(&self, url: &str, title: &str) -> String {
        match self.shared.links.send(url, title).await {
            Ok(()) => serde_json::json!({"ok": true}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Recent links, both directions.
    async fn links(&self) -> String {
        self.shared.links.snapshot().await.to_string()
    }

    /// Open links arriving from the phone immediately, or only list them.
    async fn links_set_auto_open(&self, on: bool) -> bool {
        self.shared.links.set_auto_open(on);
        on
    }

    /// Every note, pinned first then newest edit first.
    async fn notes(&self) -> String {
        self.shared.notes.snapshot().await.to_string()
    }

    async fn note_add(&self, text: &str) -> String {
        match self.shared.notes.add(text, "laptop").await {
            Ok(n) => serde_json::json!({"ok": true, "note": n}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    async fn note_edit(&self, id: &str, text: &str) -> String {
        // Resolved by id or text fragment, refusing anything ambiguous — editing the wrong note loses
        // what was in it.
        let target = match self.shared.notes.resolve(id) {
            Ok(n) => n.id,
            Err(e) => return serde_json::json!({"ok": false, "error": e}).to_string(),
        };
        match self.shared.notes.edit(&target, text).await {
            Ok(n) => serde_json::json!({"ok": true, "note": n}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    async fn note_delete(&self, id: &str) -> String {
        let target = match self.shared.notes.resolve(id) {
            Ok(n) => n.id,
            Err(e) => return serde_json::json!({"ok": false, "error": e}).to_string(),
        };
        match self.shared.notes.delete(&target).await {
            Ok(()) => serde_json::json!({"ok": true, "id": target}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    async fn note_pin(&self, id: &str, pinned: bool) -> String {
        let target = match self.shared.notes.resolve(id) {
            Ok(n) => n.id,
            Err(e) => return serde_json::json!({"ok": false, "error": e}).to_string(),
        };
        match self.shared.notes.set_pinned(&target, pinned).await {
            Ok(n) => serde_json::json!({"ok": true, "note": n}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Can the phone be controlled from here, and how?
    async fn phone_status(&self) -> String {
        self.phone.status().await.to_string()
    }

    /// Tap the phone's screen.
    async fn phone_tap(&self, x: i32, y: i32) -> String {
        match self.phone.tap(x, y).await {
            Ok(()) => serde_json::json!({"ok": true}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Swipe on the phone. `ms` is how long the gesture takes, which is what distinguishes a fling
    /// from a drag.
    async fn phone_swipe(&self, x1: i32, y1: i32, x2: i32, y2: i32, ms: u32) -> String {
        match self.phone.swipe(x1, y1, x2, y2, ms).await {
            Ok(()) => serde_json::json!({"ok": true}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Press a key by name (`back`, `home`, `enter`, …) or by raw Android keycode.
    async fn phone_key(&self, name: &str) -> String {
        match self.phone.key(name).await {
            Ok(code) => serde_json::json!({"ok": true, "keycode": code}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Type text on the phone.
    async fn phone_type(&self, text: &str) -> String {
        match self.phone.text(text).await {
            Ok(()) => serde_json::json!({"ok": true, "chars": text.chars().count()}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Wake the phone and swipe up. Does not enter a PIN.
    async fn phone_wake(&self) -> String {
        match self.phone.wake().await {
            Ok(()) => serde_json::json!({"ok": true}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    // ── phone calls ─────────────────────────────────────────────────────────
    //
    // Answering is a key event, and `KEYCODE_HEADSETHOOK` with no call is a media-button press that
    // can start the voice assistant or redial the last number. So every one of these asks the phone
    // what state it is in first and refuses rather than guessing — see `plugin::call`. The refusal
    // is a D-Bus error, not an `ok: false` body, so a caller that ignores the result cannot mistake
    // a refusal for a call that was answered.

    /// What the phone's call state is, who is calling, and which actions that permits.
    async fn call_status(&self) -> String {
        self.shared.call.status().await.to_string()
    }

    async fn call_answer(&self) -> zbus::fdo::Result<String> {
        self.shared
            .call
            .answer()
            .await
            .map(|v| v.to_string())
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn call_reject(&self) -> zbus::fdo::Result<String> {
        self.shared
            .call
            .reject()
            .await
            .map(|v| v.to_string())
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn call_hangup(&self) -> zbus::fdo::Result<String> {
        self.shared
            .call
            .hangup()
            .await
            .map(|v| v.to_string())
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Turn the call media duck on or off: `true` restores the default behaviour, `false` stops a
    /// call on the phone touching this laptop's audio at all — and undoes any duck outstanding now.
    async fn call_duck(&self, on: bool) -> String {
        self.shared.call.set_duck(on).await.to_string()
    }

    /// Where a call parks the laptop's volume, as a 0.0–1.0 level. Refused outside 0.05–0.9.
    async fn call_duck_floor(&self, floor: f64) -> zbus::fdo::Result<String> {
        self.shared
            .call
            .set_duck_floor(floor)
            .await
            .map(|v| v.to_string())
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Hold the phone's own call audio mode for `ms` milliseconds, so the duck above can be watched
    /// end to end without placing a call. `phase` is `ringing` or `in-call`.
    async fn call_duck_test(&self, phase: &str, ms: u64) -> zbus::fdo::Result<String> {
        self.shared
            .call
            .duck_selftest(phase, ms)
            .await
            .map(|v| v.to_string())
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Search YouTube on the laptop and return the top hits as JSON.
    async fn watch_search(&self, query: &str, count: u32) -> zbus::fdo::Result<String> {
        self.shared
            .watch
            .search(query, count as usize)
            .await
            .map(|hits| {
                serde_json::json!({
                    "hits": hits.iter().map(|h| serde_json::json!({
                        "id": h.id, "title": h.title, "channel": h.channel, "secs": h.secs,
                    })).collect::<Vec<_>>()
                })
                .to_string()
            })
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Open a video id, pausing whatever is playing if solo mode is on.
    async fn watch_play(&self, id: &str, same_tab: bool) -> zbus::fdo::Result<String> {
        self.shared
            .watch
            .play_where(id, same_tab)
            .await
            // `same_tab` here is what *happened*, not what was asked for. The caller cannot tell the
            // difference from the URL alone, and a request that quietly opened a new window while
            // reporting success is the kind of half-truth this project keeps out of status output.
            .map(|(url, reused)| {
                serde_json::json!({"ok": true, "url": url, "same_tab": reused}).to_string()
            })
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Whether starting one player pauses the others.
    async fn watch_solo(&self, on: bool) -> String {
        self.shared.watch.set_solo(on);
        self.shared.watch.stats().to_string()
    }

    async fn watch_status(&self) -> String {
        self.shared.watch.stats().to_string()
    }

    /// Commands the phone may trigger.
    async fn commands(&self) -> String {
        self.shared.commands.snapshot().await.to_string()
    }

    /// Re-read `~/.config/orbit/commands.json` and tell the phone the new list.
    async fn commands_reload(&self) -> String {
        let n = self.shared.commands.reload();
        self.shared.commands.publish().await;
        self.shared.commands.snapshot().await.to_string().replace(
            "\"commands\":",
            &format!("\"loaded\":{n},\"commands\":"),
        )
    }

    /// Run one, from the laptop side. Same path the phone uses.
    async fn command_run(&self, id: &str) -> String {
        match self.shared.commands.run(id).await {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Recent photos the phone has announced. Thumbnails are omitted; ask for one with `PhotoThumb`.
    async fn photos(&self) -> String {
        self.shared.photos.snapshot().await.to_string()
    }

    /// One photo's thumbnail, as base64 JPEG, or empty if we do not hold it.
    async fn photo_thumb(&self, id: i64) -> String {
        self.shared
            .photos
            .recent()
            .into_iter()
            .find(|p| p.id == id)
            .and_then(|p| p.thumb_b64)
            .unwrap_or_default()
    }

    /// Ask the phone for recent photos.
    async fn photos_refresh(&self, limit: u32) -> bool {
        self.shared.photos.request_recent(limit.clamp(1, 200)).await
    }

    /// Ask the phone to send one original.
    async fn photo_fetch(&self, id: i64) -> String {
        match self.shared.photos.fetch(id).await {
            Ok(()) => serde_json::json!({"ok": true, "id": id}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Fetch every new photo's original automatically. Off by default, and remembered.
    async fn photos_set_auto(&self, on: bool) -> bool {
        self.shared.photos.set_auto_fetch(on);
        // Written down, because the flag itself was only ever an in-memory `AtomicBool`. Turning it on
        // worked until the next daemon restart and then silently reverted — the same fault ambient
        // lighting, the input opt-in and the volume slider each shipped with.
        remember_flag("photos", on);
        on
    }

    /// Ring the phone with everything except the sound, for testing the rest of the path.
    async fn ring_phone_silent(&self) -> String {
        match self.shared.findme.ring_phone_maybe_silent(true).await {
            Ok(()) => serde_json::json!({"ok": true, "silent": true}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Make the phone ring, overriding silent mode.
    async fn ring_phone(&self) -> String {
        match self.shared.findme.ring_phone().await {
            Ok(()) => serde_json::json!({"ok": true}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Stop the phone ringing.
    async fn stop_ringing(&self) -> String {
        match self.shared.findme.stop_phone().await {
            Ok(()) => serde_json::json!({"ok": true}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Start hunting: ask the phone to beacon and begin measuring its signal.
    ///
    /// Ringing tells you the phone is somewhere nearby; this tells you which way to walk. Kept as
    /// three calls rather than one streaming method because the caller polls `HuntReading` while the
    /// user walks around, and a D-Bus method that blocked for the length of a hunt would be unusable.
    async fn hunt_start(&self) -> String {
        match self.shared.hunt.start().await {
            Ok(()) => serde_json::json!({"ok": true}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Stop hunting, switching the phone's beacon back off.
    async fn hunt_stop(&self) -> String {
        self.shared.hunt.stop().await;
        serde_json::json!({"ok": true}).to_string()
    }

    /// The current warmer/colder readout.
    async fn hunt_reading(&self) -> String {
        self.shared.hunt.reading().await.to_string()
    }

    /// Ask the phone for its conversation list, then return what we hold.
    ///
    /// The ask and the answer are separate messages, so this returns immediately with whatever is
    /// already known and the list updates when the phone replies. A method that blocked waiting for the
    /// phone would hang the caller whenever the phone was asleep.
    async fn sms_refresh(&self) -> bool {
        self.shared.sms.request_conversations().await
    }

    /// Conversations, newest first.
    async fn sms_conversations(&self) -> String {
        serde_json::to_string(&self.shared.sms.conversations()).unwrap_or_else(|_| "[]".into())
    }

    /// Messages of one thread. Ask with `SmsFetchThread` first if it is empty.
    async fn sms_messages(&self, thread_id: i64) -> String {
        serde_json::to_string(&self.shared.sms.messages(thread_id)).unwrap_or_else(|_| "[]".into())
    }

    /// Ask the phone for a thread's messages. `before` of 0 means "the most recent".
    async fn sms_fetch_thread(&self, thread_id: i64, before: i64) -> bool {
        self.shared
            .sms
            .request_messages(thread_id, (before > 0).then_some(before))
            .await
    }

    /// Send a message. `to` may be a number, or a thread id or name fragment already in the list.
    async fn sms_send(&self, to: &str, text: &str) -> String {
        // Resolved here rather than on the phone so an ambiguous name is refused before anything is
        // sent. Sending a message to the wrong person cannot be undone.
        // Three ways to name a recipient, tried in order of confidence: a thread already in the list, a
        // contact from the last lookup, or a literal number. Anything ambiguous is refused rather than
        // resolved — the caller sees the candidates and picks.
        let target = match self.shared.sms.resolve_thread(to) {
            Ok(c) => c.address,
            Err(thread_err) => match self.shared.sms.resolve_contact(to) {
                Ok(m) => m.number,
                Err(contact_err) => {
                    // A plain number needs no resolving. Anything else is a name we could not pin down,
                    // and guessing would send the message to the wrong person.
                    let digits = to.chars().filter(|c| c.is_ascii_digit()).count();
                    if digits >= 5 && to.chars().all(|c| c.is_ascii_digit() || "+-() ".contains(c)) {
                        to.to_string()
                    } else if thread_err.contains("matches") {
                        return serde_json::json!({"ok": false, "error": thread_err}).to_string();
                    } else {
                        return serde_json::json!({"ok": false, "error": contact_err}).to_string();
                    }
                }
            },
        };
        match self.shared.sms.send_message(&target, text).await {
            Ok(()) => serde_json::json!({"ok": true, "to": target}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Ask the phone to search its contacts. Results arrive separately; read them with `SmsContacts`.
    async fn sms_find_contact(&self, query: &str) -> bool {
        self.shared.sms.find_contact(query).await
    }

    /// The last contact search's matches.
    async fn sms_contacts(&self) -> String {
        let (query, matches) = self.shared.sms.contact_matches();
        serde_json::json!({"query": query, "matches": matches}).to_string()
    }

    async fn sms_mark_read(&self, thread_id: i64) -> bool {
        self.shared.sms.mark_read(thread_id).await
    }

    /// Multi-page document drafts: every draft, newest first.
    async fn scan_docs(&self) -> String {
        serde_json::to_string(&crate::scan::doc::Docs::list().await).unwrap_or_else(|_| "[]".into())
    }

    /// One draft: its pages, their detected corners, rotation and colour mode.
    async fn scan_doc_show(&self, doc_id: &str) -> String {
        match crate::scan::doc::Docs::show(doc_id).await {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Change one page of a draft.
    ///
    /// `corners` is four `x,y` pairs in the *original photo's* pixels, or `"auto"` to re-detect, or
    /// `"full"` for no cropping, or empty to leave the corners alone. `rotate` is negative to leave
    /// rotation alone. `mode` is empty to leave the colour mode alone. Everything is optional so a UI
    /// can send only what the user touched.
    async fn scan_doc_set(
        &self,
        doc_id: &str,
        page: &str,
        corners: &str,
        rotate: i32,
        mode: &str,
    ) -> String {
        match crate::scan::doc::Docs::set_page(doc_id, page, corners, rotate, mode).await {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Reorder a draft's pages. `order` is a comma-separated list of page ids or positions.
    async fn scan_doc_order(&self, doc_id: &str, order: &str) -> String {
        match crate::scan::doc::Docs::reorder(doc_id, order).await {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    async fn scan_doc_remove(&self, doc_id: &str, page: &str) -> String {
        match crate::scan::doc::Docs::remove_page(doc_id, page).await {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Render a draft to one PDF in `~/Downloads/Orbit`. `ocr` is opt-in.
    async fn scan_doc_finalise(&self, doc_id: &str, name: &str, ocr: bool) -> String {
        match crate::scan::doc::Docs::finalise(doc_id, name, ocr).await {
            Ok(v) => {
                if let Some(out) = v["out"].as_str() {
                    let pages = v["pages"].as_u64().unwrap_or(0);
                    self.desktop
                        .post_local(
                            "Document ready",
                            &format!("{pages} page{} saved.\n{out}",
                                     if pages == 1 { "" } else { "s" }),
                            "scan",
                            None,
                        )
                        .await;
                }
                v.to_string()
            }
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    async fn scan_doc_discard(&self, doc_id: &str) -> String {
        match crate::scan::doc::Docs::discard(doc_id).await {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    // ── the document editor's non-visual half ──────────────────────────────
    //
    // The visual editor is a front end onto exactly these calls. They exist first, and are driveable
    // from `orbitctl` today, for the reason the corner editing was: an operation that has only ever
    // been exercised through a UI has never been exercised.

    /// Every edit made to a document, oldest first, with what can still be undone.
    async fn scan_doc_history(&self, doc_id: &str) -> String {
        match crate::scan::editor::Editor::history(doc_id) {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// What is actually on disk for a document, versus what its index claims.
    async fn scan_doc_check(&self, doc_id: &str) -> String {
        match crate::scan::editor::Editor::check(doc_id) {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// A document's recognised text with the position of every word, corrections applied. `page` empty
    /// for all of them.
    async fn scan_doc_text(&self, doc_id: &str, page: &str) -> String {
        match crate::scan::editor::Editor::text(doc_id, page) {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Recognise text, keeping the word boxes. `page` empty for every page; `force` re-runs pages that
    /// already have text.
    async fn scan_doc_ocr(&self, doc_id: &str, page: &str, force: bool) -> String {
        match crate::scan::doc::Docs::ocr(doc_id, page, force).await {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Correct one recognised word. Recorded in the history rather than written over the recognition,
    /// so re-recognising the page does not destroy it.
    async fn scan_doc_fix_text(&self, doc_id: &str, page: &str, word: u32, text: &str) -> String {
        match crate::scan::editor::Editor::fix_text(doc_id, page, word as usize, text) {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Reverse the newest reversible edit, or with `redo` re-apply the newest reversed one.
    async fn scan_doc_undo(&self, doc_id: &str, redo: bool) -> String {
        match crate::scan::editor::Editor::undo(doc_id, redo).await {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Put a removed page back where it was.
    async fn scan_doc_restore(&self, doc_id: &str, page: &str) -> String {
        match crate::scan::doc::Docs::restore_page(doc_id, page).await {
            Ok(v) => v.to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Write the document's text out as `text` or `json`. Separate from `ScanDocFinalise`, which makes
    /// the PDF: the text of a page too uncertain to earn a PDF text layer is still worth reading.
    async fn scan_doc_export(&self, doc_id: &str, format: &str) -> String {
        match crate::scan::editor::Editor::export(doc_id, format) {
            Ok(v) => {
                if let Some(out) = v["out"].as_str() {
                    self.desktop
                        .post_local("Document text exported", out, "scan", None)
                        .await;
                }
                v.to_string()
            }
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Send whatever image is on the local clipboard to the phone.
    ///
    /// Deliberately a separate call from `ClipboardPush`, and deliberately manual: text syncs by
    /// itself because it is small, whereas a clipboard image is routinely megabytes and copying a
    /// screenshot should not quietly spend the phone's data on it.
    async fn clipboard_send_image(&self, device_id: &str) -> String {
        let (path, mime) = match self.shared.clipboard.image_from_local_clipboard().await {
            Ok(v) => v,
            Err(e) => return serde_json::json!({"ok": false, "error": e}).to_string(),
        };
        let dev = (!device_id.is_empty()).then_some(device_id);
        match self
            .shared
            .filetransfer
            .send_file_with_purpose(&path, dev, "clipboard")
            .await
        {
            Ok(id) => serde_json::json!({
                "ok": true, "id": id, "mime": mime,
                "path": path.display().to_string(),
            })
            .to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    /// Clipboard history, newest first.
    async fn clipboard_history(&self) -> String {
        serde_json::to_string(&self.shared.clipboard.history())
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// What the phone said about its own clipboard capture limits, or an empty string.
    ///
    /// Separate from `ClipboardHistory` rather than folded into it: that method returns a bare
    /// JSON array and the browser extension parses it as one, so wrapping it in an object to
    /// carry one string would break a caller that has nothing to do with this.
    /// Every reason the clipboard is not doing what someone expects, local first.
    ///
    /// Local first on purpose. The phone note explains the *phone → laptop* restriction, which is an
    /// Android rule and cannot be fixed; the local note explains why *this laptop's* copies are not
    /// being captured, which usually can be. Returning only the phone note — as this did — told
    /// someone debugging "Ctrl+C does not reach my phone" about an unrelated limitation in the other
    /// direction, and left the actual cause reachable only through `orbitctl plugins`.
    async fn clipboard_note(&self) -> String {
        [
            self.shared.clipboard.local_note(),
            self.shared.clipboard.phone_note(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n")
    }

    /// Drop unpinned history. Returns how many entries went.
    async fn clipboard_clear(&self) -> u32 {
        self.shared.clipboard.clear() as u32
    }

    /// Tell the daemon the Shell extension is present, so the clipboard plugin stops
    /// reporting itself as degraded.
    async fn register_shell_bridge(&self, capture_enabled: bool) -> bool {
        self.shared.clipboard.set_bridge(true, capture_enabled);
        // Re-probe so `Plugins` stops reporting the stale "not registered yet" reason.
        self.plugins.reprobe(&self.manifest).await;
        tracing::info!("Shell extension registered its clipboard bridge");
        true
    }

    /// Pin or unpin a history entry by index, so it survives Clear.
    async fn clipboard_set_pinned(&self, index: u32, pinned: bool) -> bool {
        self.shared.clipboard.set_pinned(index as usize, pinned)
    }

    // ── notifications (T7/T8) ───────────────────────────────────────────────

    /// Live notifications, ranked by class then recency. Nothing is filtered out — see
    /// the module note in `plugin/notification.rs`.
    async fn notifications(&self) -> String {
        serde_json::to_string(&self.shared.notification.list())
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// Everything seen this run, including dismissed entries.
    async fn notification_history(&self) -> String {
        serde_json::to_string(&self.shared.notification.history())
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// The classifier's audit trail: every (package, category, importance) shape observed,
    /// what class it was given and why, busiest first.
    ///
    /// This is the "collect and label first" half of §6's rule made inspectable. Read it
    /// after a day of real traffic and a wrong classification is visible together with the
    /// inputs that produced it, which is the only way to fix a classifier without guessing.
    async fn notification_labels(&self) -> String {
        serde_json::to_string(&self.shared.notification.labels())
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// `action` is `dismiss|activate|action|reply`. `value` is the action index for
    /// `action`, the reply text for `reply`, and ignored otherwise.
    ///
    /// Failures come back as a D-Bus error carrying the reason rather than a bare `false`.
    /// Callers already surface `error.message`, so this is how §3.2's "always with a
    /// reason" reaches the UI without a second method for the explanation.
    async fn notification_action(
        &self,
        key: &str,
        action: &str,
        value: &str,
    ) -> zbus::fdo::Result<bool> {
        self.shared
            .notification
            .act(key, action, value)
            .await
            .map(|()| true)
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Ask every phone to re-post its notification shade. Returns how many were asked.
    async fn notification_sync(&self) -> u32 {
        self.shared.notification.request_sync().await as u32
    }

    /// Are phone notifications posted into GNOME's own notification service, and what does that
    /// support? Includes `inline_reply: false`, because GNOME 50 does not advertise it and a
    /// caller needs to know that a typed reply has to happen elsewhere.
    async fn desktop_notifications(&self) -> String {
        self.shared.notification.desktop().status().await.to_string()
    }

    /// Turn desktop notification posting on or off.
    ///
    /// On by default, unlike virtual input and proximity lock: showing a notification is the
    /// expected behaviour of notification sync and takes no control of the machine, so the reason
    /// those default to off does not apply here. Off still keeps them in Orbit's own list.
    async fn set_desktop_notifications(&self, on: bool) -> bool {
        self.shared.notification.desktop().set_enabled(on);
        tracing::info!(enabled = on, "desktop notification posting");
        // Pinned notes live in the tray as persistent notifications, so this switch decides whether they
        // are on the desktop at all. Reconciling here is what makes switching it back on restore them,
        // rather than leaving the desktop empty until the next time a note happened to change.
        self.shared.notes.reconcile_sticky().await;
        on
    }

    // ── media (T6) ──────────────────────────────────────────────────────────

    /// Now-playing sessions, with the playhead extrapolated from the
    /// `(position_ms, position_at)` pair so the caller does not have to.
    async fn media_sessions(&self) -> String {
        serde_json::to_string(&self.shared.media.snapshot().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// `action` is `play|pause|toggle|next|previous|stop|seek|volume`. `value` is
    /// milliseconds for `seek`, an absolute index for `volume`, empty otherwise. An empty
    /// `key` addresses whatever is currently playing.
    async fn media_command(
        &self,
        key: &str,
        action: &str,
        value: &str,
    ) -> zbus::fdo::Result<bool> {
        let v = if value.is_empty() { None } else { value.parse::<i64>().ok() };
        // A non-numeric value for an action that needs one is a caller bug, and silently
        // treating it as "no value" would turn a seek into a no-op with no explanation.
        if !value.is_empty() && v.is_none() {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "value must be an integer, got '{value}'"
            )));
        }
        self.shared
            .media
            .command(Some(key), action, v)
            .await
            .map(|()| true)
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Mute or unmute the *phone's* music stream, leaving its level alone.
    ///
    /// BACKLOG #62's phone→laptop half, and the mirror of `SetMasterMute`. When the phone is the
    /// source — its playback forwarded here as `audio-in`, or simply the phone playing in the same
    /// room as this laptop — this is what stops the phone's own speaker.
    ///
    /// Returns `{ok, device}` or `{ok:false, error}`. `ok` means the request *reached* a phone;
    /// whether Android honoured it arrives in the phone's next state packet and shows up as
    /// `phone_audio[device].error` in `MediaSessions`. The distinction is real — a stream mute can be
    /// refused — so it is not collapsed into one boolean here.
    async fn set_phone_mute(&self, muted: bool) -> String {
        match self.shared.media.set_mute(muted).await {
            Ok(device) => {
                serde_json::json!({"ok": true, "device": device, "muted": muted}).to_string()
            }
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        }
    }

    // ── file transfer (T5) ──────────────────────────────────────────────────

    /// Offer a local file to a peer. Returns the transfer id immediately; watch progress
    /// through `Transfers`. An empty `device_id` means the one connected device.
    async fn send_file(&self, path: &str, device_id: &str) -> zbus::fdo::Result<String> {
        self.shared
            .filetransfer
            .send_file(std::path::Path::new(path), Some(device_id))
            .await
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Active transfers plus the recent log, both directions.
    async fn transfers(&self) -> String {
        serde_json::to_string(&self.shared.filetransfer.snapshot().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    async fn cancel_transfer(&self, id: &str) -> bool {
        self.shared.filetransfer.cancel(id)
    }

    // ── one-time codes ──────────────────────────────────────────────────────

    /// The current one-time code, **and forget it**.
    ///
    /// Single use on purpose: reading it twice from an unattended laptop should not be possible.
    /// Deliberately separate from `PluginSnapshot`, which the UI polls every few seconds and which
    /// ends up in logs — a credential belongs in neither.
    async fn otp_take(&self) -> String {
        match self.shared.otp.take() {
            Some(c) => serde_json::json!({
                "code": c.code, "app": c.app, "context": c.context
            })
            .to_string(),
            None => serde_json::json!({
                "error": "no one-time code is being held. They are kept for five minutes and \
                          discarded, and only one at a time."
            })
            .to_string(),
        }
    }

    /// Is a code available, without revealing it?
    async fn otp_status(&self) -> String {
        use plugin::Plugin as _;
        self.shared.otp.snapshot().await.to_string()
    }

    async fn otp_clear(&self) -> bool {
        self.shared.otp.clear();
        true
    }

    // ── unlocking the laptop with the phone's fingerprint ───────────────────
    //
    // Three read-mostly methods and nothing that can unlock anything. The decision lives in
    // `orbit-unlock-helper`, which PAM runs and which verifies the signature itself against a
    // root-owned key; this surface only asks the phone questions. See docs/UNLOCK_DESIGN.md.

    /// Enrolment state, the live session, the rate limiter, and what the verifier would decide
    /// about the installed key file. JSON.
    async fn unlock_status(&self) -> String {
        self.shared.unlock.status().await.to_string()
    }

    /// Ask the phone for its unlock public key.
    ///
    /// Returns the key and nothing else — **it is not installed here.** `orbitctl` writes it to a
    /// staging file and prints the one `sudo` command that puts it where the verifier will trust it.
    /// A key this daemon could install into `/etc` is a key malware running as this user could
    /// install into `/etc`, which is precisely what UNLOCK_DESIGN.md §3 exists to prevent.
    async fn unlock_enroll(&self) -> String {
        match self.shared.unlock.enrol().await {
            Ok((key, device)) => serde_json::json!({
                "ok": true, "publicKey": key, "device": device,
            })
            .to_string(),
            Err(e) => serde_json::json!({
                "ok": false, "reason": e.tag(), "error": e.as_str(),
            })
            .to_string(),
        }
    }

    /// Ask the phone to destroy its unlock key.
    ///
    /// Best effort, and honest that it is not the revocation that counts: while
    /// `/etc/orbit/unlock.pub` exists, a phone that still had the private half would still be
    /// accepted. Removing that file needs root, so `orbitctl` prints the command.
    async fn unlock_revoke(&self) -> String {
        let told = self.shared.unlock.tell_phone_to_forget().await;
        serde_json::json!({
            "told_phone": told,
            "key_path": self.shared.unlock.key_path().display().to_string(),
            "note": "the phone was asked to destroy its key. That is not the revocation that \
                     matters: while the enrolled public key is installed, any phone still holding \
                     the private half would be accepted. Remove the key file to revoke."
        })
        .to_string()
    }

    // ── sound-reactive lighting (T26) ───────────────────────────────────────

    /// Start ambient audio: the strip follows whatever the laptop is playing.
    async fn ambient_start(&self) -> zbus::fdo::Result<bool> {
        self.ambient.start().await.map_err(zbus::fdo::Error::Failed)?;
        // Recorded only after it actually started, so a failed start is not remembered as a wish to
        // have the lights on — otherwise every subsequent daemon start would retry something known
        // to be broken and log the same failure for ever.
        remember_ambient_pref(true, self.ambient.mode());
        Ok(true)
    }

    async fn ambient_stop(&self) -> bool {
        self.ambient.stop().await;
        // The mode is remembered across an off/on cycle: it is a choice about how the lighting should
        // look, not part of switching it on, and having to re-pick it every time would be a nuisance.
        remember_ambient_pref(false, self.ambient.mode());
        true
    }

    /// Read or set which pixels the lighting uses. An empty string only reads.
    ///
    /// A separate method rather than an argument on `ambient_start`, so that the mode can be changed
    /// while the lighting is running — which is the only way to compare the two — and so existing
    /// callers of `AmbientStart` keep working unchanged.
    async fn ambient_mode(&self, mode: String) -> zbus::fdo::Result<String> {
        if !mode.trim().is_empty() {
            let m = ambient::Mode::parse(&mode).ok_or_else(|| {
                zbus::fdo::Error::InvalidArgs(format!(
                    "unknown ambient mode {mode:?}; try one of: {}",
                    ambient::Mode::names()
                ))
            })?;
            // `switch_mode`, not `set_mode`: `screen` and the two music modes read different
            // devices, so crossing between them while the engine runs has to restart capture. Within
            // a family this is still a single atomic store applied on the next frame.
            self.ambient
                .switch_mode(m)
                .await
                .map_err(zbus::fdo::Error::Failed)?;
            // Persisted whether or not the engine is running, so picking a mode with the lights off
            // still means something when they next come on.
            remember_ambient_pref(recall_ambient_pref().unwrap_or(false), m);
        }
        Ok(self.ambient.mode().as_str().to_string())
    }

    /// Includes a frame counter, because "running" alone cannot distinguish a working engine from
    /// one whose capture source went silent.
    async fn ambient_status(&self) -> String {
        self.ambient.status().await.to_string()
    }

    // ── voice (T28) ─────────────────────────────────────────────────────────

    /// Record for `seconds`, transcribe, and act if the command is unambiguous.
    ///
    /// Returns what was heard either way. A refusal is a normal outcome, not an error: the whole
    /// design is that it declines rather than guessing, and the caller needs the reason.
    async fn voice_listen(&self, seconds: f64) -> String {
        // Clamped: under a second cannot contain a command, and a long recording is both a worse
        // experience and a bigger transcription bill.
        let s = seconds.clamp(1.0, 15.0) as f32;
        serde_json::to_string(&self.voice.listen(s).await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// What a phrase *would* do, without doing it.
    ///
    /// A dry run, because the honest way to check whether "night light off" is understood should not
    /// involve switching off the night light. Matching is pure — it touches no hardware — so this is
    /// the whole understanding half with the acting half left out.
    async fn voice_match(&self, text: &str) -> String {
        // Shaped by hand rather than derived: `Outcome` is an internal enum and giving it a serde
        // derive would freeze its shape as a wire format for the sake of one diagnostic.
        let v = match crate::voice::intent::match_intent(text, None) {
            crate::voice::intent::Outcome::Matched(m) => serde_json::json!({
                "would_act": true,
                "intent": m.name,
                "score": m.score,
                "number": m.number,
            }),
            crate::voice::intent::Outcome::Refused { heard, reason } => serde_json::json!({
                "would_act": false,
                "heard": heard,
                "reason": reason,
            }),
        };
        v.to_string()
    }

    /// Act on text as though it had been spoken. The whole understand-and-act path without a
    /// microphone — which is how each command was tested.
    async fn voice_command(&self, text: &str) -> String {
        serde_json::to_string(&self.voice.handle_text(text, None, 0).await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// Record from the wake microphone and keep the file, so a person can hear what it hears.
    ///
    /// **Deliberately breaks the rule that recordings are deleted immediately.** Everywhere else in the
    /// voice path a recording exists only long enough to be transcribed, and that is the right default.
    /// This is the one place it cannot be: "the accuracy dropped" is not answerable from logs, and the
    /// first question — is the recogniser bad, or is the audio bad? — needs a human ear. The file is
    /// written to a predictable path, its location is *returned* rather than hidden, and `orbitctl`
    /// deletes it after playing unless asked to keep it.
    ///
    /// Both versions are written: what the microphone delivered, and what the recogniser is actually
    /// given after levelling. Hearing the difference is usually the whole diagnosis.
    async fn mic_record(&self, secs: f64) -> String {
        let secs = (secs as f32).clamp(1.0, 30.0);
        let pcm = match self.wake.capture_pcm(secs).await {
            Ok(p) => p,
            Err(e) => return serde_json::json!({"ok": false, "error": e}).to_string(),
        };
        let levels = crate::voice::transcribe::levels(&pcm);
        let dir = std::env::temp_dir();
        let raw = dir.join("orbit-mic-raw.wav");
        let levelled = dir.join("orbit-mic-levelled.wav");
        if let Err(e) = crate::voice::transcribe::write_wav_16k_mono(&pcm, &raw).await {
            return serde_json::json!({"ok": false, "error": e}).to_string();
        }
        let mut norm = pcm.clone();
        crate::voice::transcribe::normalise_for_asr(&mut norm);
        if let Err(e) = crate::voice::transcribe::write_wav_16k_mono(&norm, &levelled).await {
            return serde_json::json!({"ok": false, "error": e}).to_string();
        }
        serde_json::json!({
            "ok": true,
            "raw": raw.to_string_lossy(),
            "levelled": levelled.to_string_lossy(),
            "levels": levels,
        })
        .to_string()
    }

    async fn voice_status(&self) -> String {
        self.voice.status().await.to_string()
    }

    /// Speak results out loud via espeak-ng. Off by default — a machine that talks back
    /// unprompted is a surprise, and the text is already returned to the caller.
    async fn set_voice_speak(&self, on: bool) -> bool {
        self.voice.set_speak(on);
        on
    }

    // ── streaming (Phase 5) ─────────────────────────────────────────────────

    /// Live streams: webcam, mirroring, and the phone's audio. Each entry reports the pipeline's
    /// health separately from the connection's, because a stream can have a healthy socket and a
    /// dead `gst-launch` and those look identical from the network side.
    ///
    /// The audio kinds additionally carry `rms`/`peak`/`silent_frames`, because for audio the byte
    /// count alone cannot tell a working path from one carrying 1.5 Mbps of digital silence — which
    /// is what an app that opted out of playback capture produces in one direction, and an idle sink
    /// monitor in the other.
    async fn streams(&self) -> String {
        serde_json::to_string(&self.stream_mgr.status().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// Stop one stream by kind: `webcam`, `mirror-in`, `mirror-out`, `audio-in` or `audio-out`.
    ///
    /// For `audio-in` this is also the *only* stop the laptop needs: closing the socket is what
    /// ends the phone's capture loop, because its `AudioRecord` read is a blocking call that
    /// nothing else interrupts.
    ///
    /// `audio-out` is the one kind where this is the blunt half of the operation rather than the
    /// whole of it. It stops the capture, and the phone then finds its socket closed and stops
    /// playing — but the phone has not been *told*, so its own notification and its report back are
    /// a socket timeout rather than a clean stop. `AudioOutStop` does both and is what `orbitctl
    /// audio-out off` calls.
    async fn stop_stream(&self, kind: &str) -> zbus::fdo::Result<bool> {
        let k = match kind {
            "webcam" => protocol::bulk::StreamKind::Webcam,
            "mirror-in" => protocol::bulk::StreamKind::MirrorIn,
            "mirror-out" => protocol::bulk::StreamKind::MirrorOut,
            "audio-in" => protocol::bulk::StreamKind::AudioIn,
            "audio-out" => protocol::bulk::StreamKind::AudioOut,
            other => {
                return Err(zbus::fdo::Error::InvalidArgs(format!(
                    "unknown stream {other:?}; expected \
                     webcam|mirror-in|mirror-out|audio-in|audio-out"
                )))
            }
        };
        Ok(self.stream_mgr.stop(k).await)
    }

    // ── laptop audio on the phone (`audio-out`) ─────────────────────────────

    /// Ask the phone to play this laptop's output — the phone as a speaker or a headset.
    ///
    /// Returns when the request has been sent, not when sound comes out: the phone still has to dial
    /// the bulk plane back. `orbitctl streams` is where that becomes visible, including its RMS, so
    /// a stream that is running and inaudible can be told from one that never started.
    async fn audio_out_start(&self) -> zbus::fdo::Result<String> {
        self.shared
            .deskaudio
            .start()
            .await
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Stop it at both ends: the capture here, and the playback there.
    async fn audio_out_stop(&self) -> bool {
        self.shared.deskaudio.stop().await
    }

    async fn audio_out_status(&self) -> String {
        self.shared.deskaudio.snapshot_value().await.to_string()
    }

    // ── virtual input (T23) ─────────────────────────────────────────────────

    /// Is virtual input on, and what can it do? Includes how many events the rate limiter has
    /// dropped, because "input feels laggy" and "input is being throttled" are different
    /// problems with the same symptom.
    ///
    /// Costs one D-Bus round trip, which it did not use to: `status` now asks the compositor
    /// whether the session still exists instead of reporting this process's belief that it does.
    /// See the reap note in `stream::input`.
    async fn input_status(&self) -> String {
        match self.input.read().await.as_ref() {
            Some(i) => i.status().await.to_string(),
            None => serde_json::json!({
                "enabled": false,
                "session": "not opened",
                "reason": "virtual input has never been enabled this run. It is off by \
                           default because it is remote control of this desktop, not a data \
                           feature — enable it with `orbitctl input on`."
            })
            .to_string(),
        }
    }

    /// Enable or disable virtual input. `mode` selects what kind of session to open:
    /// empty for relative-only, `virtual` for a new virtual monitor, or a connector name to
    /// position against an existing screen.
    async fn input_enable(&self, on: bool, mode: &str) -> zbus::fdo::Result<bool> {
        if !on {
            if let Some(i) = self.input.write().await.take() {
                i.set_enabled(false);
                i.stop().await;
            }
            // Remembered too, so an explicit "off" is not undone by the next restart.
            remember_input_pref(false, "");
            return Ok(false);
        }
        // Already open: just flip consent rather than opening a second session.
        if let Some(i) = self.input.read().await.as_ref() {
            i.set_enabled(true);
            remember_input_pref(true, mode);
            return Ok(true);
        }
        let vi = match mode {
            // The default opens relative-only and lets a mirror upgrade it. Third answer to this
            // question; the first two were each wrong in a way the user could see.
            //
            // It first defaulted to relative-only and stayed there, which silently lost half the
            // feature: touching the mirrored laptop screen on the phone sends *absolute*
            // coordinates, those need a screencast-associated session, and without one the status
            // said `absolute_available: false` and every touch was refused — the fix being to know
            // to type a connector name nobody would guess at.
            //
            // So it then bound to the primary monitor here, at enable time. That made touch work
            // and left an associated ScreenCast session open for the whole life of the daemon,
            // which is a live capture as far as Mutter is concerned: GNOME showed the
            // screen-sharing indicator from startup onwards, with a Stop item in it that could not
            // stop anything, and the phone leaving the mirror could not clear it. An indicator that
            // is always on says nothing.
            //
            // Now `stream::input::rebind` moves the association onto whatever screen is actually
            // being mirrored, for exactly as long as it is being mirrored, so the default needs no
            // screencast of its own and touch still works. An explicit connector or `virtual` below
            // still binds immediately, for testing absolute positioning without a phone — and does
            // light the indicator, correctly, because it really is a capture.
            "relative" | "" => stream::input::VirtualInput::open_relative_only(&self.conn).await,
            "virtual" => stream::input::VirtualInput::open(&self.conn, None).await,
            connector => {
                if !self.manifest.compositor.monitors.iter().any(|m| m == connector) {
                    return Err(zbus::fdo::Error::InvalidArgs(format!(
                        "no monitor named {connector:?}; this machine has: {}. Use an empty \
                         mode for relative-only, or \"virtual\" for a new virtual monitor.",
                        self.manifest.compositor.monitors.join(", ")
                    )));
                }
                stream::input::VirtualInput::open(&self.conn, Some(connector)).await
            }
        }
        .map_err(|e| zbus::fdo::Error::Failed(format!("could not open an input session: {e}")))?;
        vi.set_enabled(true);
        *self.input.write().await = Some(vi);
        // Recorded here as well as on the already-open path. Only instrumenting the latter meant the
        // preference was written when input was *already* on and never when it was first switched on —
        // so a restart always came back off, which is the one case the persistence exists for.
        remember_input_pref(true, mode);
        Ok(true)
    }

    /// Type text as keysyms. Returns how many characters were sent.
    async fn input_type(&self, text: &str) -> zbus::fdo::Result<u32> {
        let vi = self.require_input().await?;
        vi.type_text(text)
            .await
            .map(|n| n as u32)
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn input_key(&self, keysym: u32, pressed: bool) -> zbus::fdo::Result<bool> {
        let vi = self.require_input().await?;
        vi.key_sym(keysym, pressed).await.map(|()| true).map_err(zbus::fdo::Error::Failed)
    }

    /// `mode` is `relative` or `absolute`. Absolute coordinates are in stream pixels.
    async fn input_pointer(&self, mode: &str, x: f64, y: f64) -> zbus::fdo::Result<bool> {
        let vi = self.require_input().await?;
        let r = match mode {
            "relative" => vi.pointer_relative(x, y).await,
            "absolute" => vi.pointer_absolute(x, y).await,
            other => {
                return Err(zbus::fdo::Error::InvalidArgs(format!(
                    "pointer mode must be relative or absolute, got {other:?}"
                )))
            }
        };
        r.map(|()| true).map_err(zbus::fdo::Error::Failed)
    }

    async fn input_button(&self, button: i32, pressed: bool) -> zbus::fdo::Result<bool> {
        let vi = self.require_input().await?;
        vi.button(button, pressed).await.map(|()| true).map_err(zbus::fdo::Error::Failed)
    }

    async fn input_scroll(&self, axis: u32, steps: i32) -> zbus::fdo::Result<bool> {
        let vi = self.require_input().await?;
        vi.scroll(axis, steps).await.map(|()| true).map_err(zbus::fdo::Error::Failed)
    }

    // ── performance matrix (T9) ─────────────────────────────────────────────

    /// The phone's own measured cost reports, verbatim, plus how much to trust each part.
    async fn phone_cost(&self) -> String {
        serde_json::to_string(&self.shared.phone_cost.snapshot().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// Ask every phone for a cost report now rather than waiting for its timer.
    async fn request_phone_cost(&self) -> u32 {
        self.sessions
            .broadcast(protocol::Packet::Plugin {
                plugin: "plugin-cost".into(),
                body: serde_json::json!({"op": "request"}),
            })
            .await as u32
    }

    // ── Phase 4: ambient light (T14) ────────────────────────────────────────

    /// The strip's brightness, 0–255.
    ///
    /// Exists because the desktop popup grew a brightness slider and there was no way to move
    /// brightness over D-Bus at all — the phone reaches it through the session protocol's `strip`
    /// command, and `orbitctl` could not do it either. Deliberately does **not** touch `on`:
    /// brightness without power is how someone turns the strip up without first having to think about
    /// whether it is on, which is the same reasoning the phone's path already records.
    /// Mute or unmute this laptop's speakers without changing the level.
    ///
    /// Paired with sending this laptop's sound to the phone, which is a *duplicate* and not a
    /// redirect: the capture taps the sink's monitor, so muting the speakers leaves the phone playing.
    /// Two switches rather than one, because both ends audible is a legitimate thing to want.
    async fn set_master_mute(&self, muted: bool) -> zbus::fdo::Result<bool> {
        self.shared
            .deskmedia
            .set_master_mute(muted)
            .await
            .map(|()| true)
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn light_brightness(&self, bri: u32) -> zbus::fdo::Result<bool> {
        if bri > 255 {
            return Err(zbus::fdo::Error::InvalidArgs("brightness is 0-255".into()));
        }
        self.light
            .wled()
            .json_post("/json/state", serde_json::json!({ "bri": bri }))
            .await
            .map(|()| true)
            .map_err(zbus::fdo::Error::Failed)
    }

    /// This laptop's master output volume, as `{level, muted}` with `level` a 0.0–1.0 fraction.
    ///
    /// The setter has been on the bus since the phone's volume panel was built; the *getter* never was,
    /// so anything drawing a slider had to guess where the knob sat. A slider that starts in the wrong
    /// place moves the volume the moment it is touched, which is worse than having no slider.
    async fn master_volume(&self) -> String {
        match self.shared.deskmedia.master_volume().await {
            Some((level, muted)) => {
                serde_json::json!({"level": level, "muted": muted}).to_string()
            }
            None => serde_json::json!({"error": "wpctl did not report a volume"}).to_string(),
        }
    }

    async fn light_status(&self) -> String {
        serde_json::to_string(&self.light.status().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// `duration_ms` of 0 means "hold until cleared". Non-zero hands the timer to HyperHDR
    /// rather than keeping it here, so a daemon restart cannot leave the lights stuck.
    async fn light_color(
        &self,
        r: u8,
        g: u8,
        b: u8,
        duration_ms: u32,
    ) -> zbus::fdo::Result<bool> {
        self.light
            .set_color([r, g, b], integration::hyperhdr::DEFAULT_PRIORITY,
                       (duration_ms > 0).then_some(duration_ms))
            .await
            .map(|()| true)
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn light_effect(&self, name: &str) -> zbus::fdo::Result<bool> {
        self.light
            .set_effect(name, integration::hyperhdr::DEFAULT_PRIORITY)
            .await
            .map(|()| true)
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Release our priorities, handing the LEDs back to the screen grabber. There is no
    /// saved state to restore — see `integration/hyperhdr.rs`.
    async fn light_clear(&self) -> zbus::fdo::Result<bool> {
        self.light
            .clear_all_ours()
            .await
            .map(|()| true)
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn light_self_test(&self) -> String {
        self.light.self_test().await
    }

    /// What is driving the strip, what was asked for, and every source with a reason against anything
    /// that cannot run. The same block the phone reads inside `strip`, so the two cannot drift.
    async fn light_sources(&self) -> String {
        plugin::lights::LightsPlugin::source_report(
            self.light.wled(),
            &Some(self.light.clone()),
            &Some(self.ambient.clone()),
        )
        .await
        .to_string()
    }

    /// Select what drives the strip. Returns the source that is true *after* the change.
    ///
    /// Deliberately re-derived rather than echoing the id back: the interesting case is the one where
    /// they differ — a source that was accepted and then could not run — and a method that echoed its
    /// own argument could never show it.
    async fn light_source(&self, source: String) -> zbus::fdo::Result<String> {
        plugin::lights::LightsPlugin::apply_source(
            self.light.wled(),
            &Some(self.ambient.clone()),
            source.trim(),
        )
        .await
        .map_err(zbus::fdo::Error::Failed)?;
        // Give a newly started engine a moment to land its first frame before asking what is true.
        // `derive_source` reads "is a frame younger than 1.2 s", and starting screen mode spends 725 ms
        // in the ScreenCast handshake alone — so without this the answer is always the source that was
        // just replaced, which reads as the command having failed.
        self.ambient.await_live(std::time::Duration::from_millis(1500)).await;
        let report = plugin::lights::LightsPlugin::source_report(
            self.light.wled(),
            &Some(self.light.clone()),
            &Some(self.ambient.clone()),
        )
        .await;
        Ok(report["source"].as_str().unwrap_or("unknown").to_string())
    }

    /// Whether a notification may flash the strip. See `Light::flash` for what is actually visible.
    async fn light_notify_flash(&self, on: bool) -> bool {
        self.light.set_notify_flash(on);
        plugin::lights::remember_notify_flash(on);
        on
    }

    /// The keyboard light (#63): read it, or change any part of it.
    ///
    /// One method with **-1 meaning "leave this alone"** on each argument, rather than three methods or
    /// a JSON blob. The reason is the same one `/light/calibration` gives for merging query parameters:
    /// the callers are a web page's slider, a key binding and a shell, and none of them should have to
    /// resend the other two settings — a page that did would revert whatever was changed from the
    /// keyboard between the page loading and the slider moving.
    ///
    /// Returns the whole state as JSON, including the resulting colour and any note about the strip
    /// having had to be switched on, so a caller can show what actually happened rather than "ok".
    async fn light_keylight(&self, on: i32, brightness: i32, warmth: f64) -> zbus::fdo::Result<String> {
        let wled = self.light.wled();
        let mut k = wled.keylight();
        // Whether this call *asked* for the light, rather than whether it changed anything. An
        // absolute `on` must be able to fix a strip that has since been switched off — otherwise
        // "keyboard light on" does nothing on a dark strip that already has the setting stored, and the
        // only way out is to switch it off and on again in the dark.
        let asked_on = on > 0;
        if on >= 0 {
            k.on = on != 0;
        }
        if brightness >= 0 {
            if brightness > 255 {
                return Err(zbus::fdo::Error::InvalidArgs(
                    "brightness is 0-255, or -1 to leave it alone".into(),
                ));
            }
            k.brightness = brightness as u8;
        }
        if warmth >= 0.0 {
            if warmth > 1.0 {
                return Err(zbus::fdo::Error::InvalidArgs(
                    "warmth is 0 (white) to 1 (2700 K), or -1 to leave it alone".into(),
                ));
            }
            k.warmth = warmth as f32;
        }
        wled.set_keylight(k.clone()).map_err(zbus::fdo::Error::Failed)?;

        // Only when the light was actually asked for. Doing it on every brightness nudge would mean an
        // HTTP write to a contended device on every drag of a slider, and would fight a user who had
        // deliberately dimmed the strip while the light was already on.
        let note = if asked_on {
            crate::integration::keylight::ensure_visible(wled, self.ambient.is_running()).await
        } else {
            None
        };
        Ok(serde_json::json!({
            "on": k.on,
            "brightness": k.brightness,
            "warmth": k.warmth,
            "rgb": k.rgb(),
            "leds": crate::integration::wled::bottom_edge(crate::integration::wled::LAYOUT_LEDS).len(),
            "note": note,
        })
        .to_string())
    }

    // ── Phase 4: ESP bridge (T15) ───────────────────────────────────────────

    async fn esp_status(&self) -> String {
        serde_json::to_string(&self.esp.status().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    async fn esp_alarms(&self) -> zbus::fdo::Result<String> {
        self.esp
            .alarms()
            .await
            .map(|v| v.to_string())
            .map_err(zbus::fdo::Error::Failed)
    }

    /// `kind` is `relay|fan|dim|ac|wake`. `value` is ignored for `wake`.
    ///
    /// Note there is no `light on`/`light off`: the ESP exposes only a toggle and reports no
    /// relay state, so an absolute setter would be a lie with a convincing name.
    async fn esp_command(&self, kind: &str, value: i32) -> zbus::fdo::Result<bool> {
        let v = u8::try_from(value.max(0)).unwrap_or(255);
        let cmd = match kind {
            // `relay` stays a toggle, because that is what it has always meant and something may be
            // relying on it. The absolute forms are named so a caller has to choose deliberately.
            "relay" => integration::esp::Command::ToggleRelay { relay: v },
            "relay-on" => integration::esp::Command::SetRelay { relay: v, on: true },
            "relay-off" => integration::esp::Command::SetRelay { relay: v, on: false },
            "fan" => integration::esp::Command::FanSpeed { speed: v },
            "dim" => integration::esp::Command::DimMode { mode: v },
            "ac" => integration::esp::Command::AcButton { button: v },
            "wake" => integration::esp::Command::WakeLaptop,
            other => {
                return Err(zbus::fdo::Error::InvalidArgs(format!(
                    "unknown kind '{other}'; expected relay|relay-on|relay-off|fan|dim|ac|wake"
                )))
            }
        };
        let touches_room = !matches!(kind, "ac" | "wake");
        self.esp.send(cmd).await.map_err(zbus::fdo::Error::Failed)?;
        // `orbitctl` and the GNOME popup come through here. Without this the phone learned of their
        // changes only on its next poll, 2-3.5 s later. `ac` and `wake` are excluded: neither is room
        // state the phone draws.
        if touches_room {
            plugin::lights::announce_room_change();
        }
        Ok(true)
    }

    /// Something outside the daemon changed the room — a voice command on the hub — so read it and
    /// push it to the phone. `orbit-speaker.py` calls this when it relays a hub event carrying a room
    /// intent; see `plugin::lights::announce_room_change` for why this is needed at all.
    async fn announce_room(&self) -> zbus::fdo::Result<bool> {
        plugin::lights::announce_room_change();
        Ok(true)
    }

    /// The firmware's `runAction` vocabulary, 0-26. Returns a note when the mapping is
    /// lossy — ids 1-3 and 5-7 both become a relay *toggle*.
    async fn esp_action(&self, id: u8) -> zbus::fdo::Result<String> {
        let (cmd, note) = integration::esp::Command::from_action_id(id)
            .map_err(zbus::fdo::Error::InvalidArgs)?;
        let did = cmd.describe();
        let absolute = cmd.is_absolute();
        self.esp.send(cmd).await.map_err(zbus::fdo::Error::Failed)?;
        // JSON rather than the bare caveat string this used to answer with. That string was empty
        // whenever there was nothing to warn about, which — now that ON and OFF are absolute — is almost
        // always, so a successful call was indistinguishable from a call that did nothing.
        Ok(serde_json::json!({
            "ok": true,
            "did": did,
            // Whether repeating it is safe. The relay toggle is the only verb where it is not.
            "absolute": absolute,
            "note": note,
        })
        .to_string())
    }

    /// The measured state of the house, when the firmware can report it.
    ///
    /// `available: false` is a normal answer, not an error: it means this unit predates the return wire
    /// and only a relay *toggle* is possible. Callers use this to decide whether "turn the light on" is
    /// something they may offer, so the distinction is reported explicitly rather than by omission.
    ///
    /// `source` matters as much as the values. `measured` comes from the Arduino reading its own
    /// optocouplers, so it notices a wall switch; `intended` is only what was last commanded, which is a
    /// confident lie after someone touches the wall.
    async fn esp_state(&self) -> String {
        match self.esp.state().await {
            None => serde_json::json!({
                "available": false,
                "why": "this firmware does not expose /api/state, so only a relay toggle is possible",
            })
            .to_string(),
            Some(st) => serde_json::json!({
                "available": true,
                "source": match st.source {
                    integration::esp::StateSource::Measured => "measured",
                    _ => "intended",
                },
                "relays": st.relays.iter()
                    .map(|(k, v)| (k.to_string(), *v))
                    .collect::<std::collections::HashMap<String, bool>>(),
                "fan_speed": st.fan_speed,
                "dim_mode": st.dim_mode,
                "read_at": st.read_at,
            })
            .to_string(),
        }
    }

    // ── screen mirroring, either direction ──────────────────────────────────

    /// Hold the *phone's* screen passphrase here, so its challenges can be answered.
    ///
    /// Separate from this laptop's own passphrase and not interchangeable with it: each device guards its
    /// own screen, so mirroring the phone needs the phone's secret and mirroring this laptop needs this
    /// laptop's.
    async fn mirror_remember_phone(&self, passphrase: &str) -> bool {
        self.peer_secret.remember(passphrase);
        true
    }

    async fn mirror_forget_phone(&self) -> bool {
        self.peer_secret.forget();
        true
    }

    /// Ask the phone to show its screen. Returns when the request is sent; the phone challenges next.
    async fn mirror_phone(&self) -> zbus::fdo::Result<bool> {
        self.shared
            .screenmirror
            .request_phone_screen()
            .await
            .map(|_| true)
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Stop any capture in either direction, and withdraw the announcement.
    async fn mirror_stop(&self) -> u32 {
        let told = self.shared.screenmirror.stop().await as u32;
        for kind in ["mirror-in", "mirror-out"] {
            let k = match kind {
                "mirror-in" => protocol::bulk::StreamKind::MirrorIn,
                _ => protocol::bulk::StreamKind::MirrorOut,
            };
            self.stream_mgr.stop(k).await;
        }
        told
    }

    async fn mirror_status(&self) -> String {
        self.shared.screenmirror.state().to_string()
    }

    // ── screen-capture guard ────────────────────────────────────────────────

    async fn screen_guard_status(&self) -> String {
        self.screenguard.status().to_string()
    }

    /// Set or rotate this machine's screen passphrase. `current` may be empty the first time.
    async fn screen_set_passphrase(&self, current: &str, new: &str) -> zbus::fdo::Result<bool> {
        let cur = if current.is_empty() { None } else { Some(current) };
        self.screenguard
            .set_passphrase(cur, new)
            .map(|_| true)
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Allow or forbid the paired device starting a capture of this machine's screen.
    async fn screen_allow_remote(&self, passphrase: &str, allow: bool) -> zbus::fdo::Result<bool> {
        self.screenguard
            .set_allow_remote(passphrase, allow)
            .map(|_| true)
            .map_err(zbus::fdo::Error::Failed)
    }

    /// Blank the external monitor, or bring it back. Returns whether it is now blanked.
    ///
    /// No passphrase. Hiding the screen is the safe direction, and someone who wants the room's
    /// monitor dark should not have to prove anything to darken it; restoring is never refused
    /// because a monitor stuck dark is the one failure this must not have.
    async fn screen_stealth(&self, hide: bool) -> zbus::fdo::Result<bool> {
        let r = if hide {
            crate::integration::stealth::hide().await
        } else {
            crate::integration::stealth::restore().await
        };
        r.map_err(zbus::fdo::Error::Failed)?;
        Ok(crate::integration::stealth::hidden())
    }

    /// Hold the passphrase for this run so requests to capture the *phone* can be answered without
    /// retyping. No expiry; `ScreenLock` ends it.
    async fn screen_unlock(&self, passphrase: &str) -> zbus::fdo::Result<bool> {
        self.screenguard
            .unlock(passphrase)
            .map(|_| true)
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn screen_lock(&self) -> bool {
        self.screenguard.lock();
        true
    }

    /// Read-only reachability check. Deliberately actuates nothing — the firmware documents
    /// a real inrush/brownout risk, so no self-test toggles hardware.
    async fn esp_self_test(&self) -> String {
        self.esp.self_test().await
    }

    // ── Phase 4: profiles (T17) ─────────────────────────────────────────────

    async fn profiles(&self) -> String {
        serde_json::json!({
            "active": self.profiles.active(),
            "profiles": self.profiles.list(),
        })
        .to_string()
    }

    async fn apply_profile(&self, name: &str) -> zbus::fdo::Result<String> {
        self.profiles
            .apply(name)
            .await
            .map(|r| serde_json::to_string(&r).unwrap_or_default())
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn reload_profiles(&self) -> u32 {
        self.profiles.reload() as u32
    }

    /// Send the browser's current tab to the phone, as a link.
    ///
    /// The last item of the browser extension's original scope. It reuses the link plugin rather than
    /// inventing a second path to the phone: a tab *is* a URL, and the phone already knows what to do
    /// with one.
    async fn send_tab(&self) -> zbus::fdo::Result<String> {
        let Some((url, title)) = self.shared.deskmedia.active_tab() else {
            return Err(zbus::fdo::Error::Failed(
                "the browser extension has not reported a focused tab. Is it loaded, and is a page \
                 in the foreground? `orbitctl trace`-style diagnosis: `orbitctl dm` shows whether the \
                 extension is reporting at all."
                    .into(),
            ));
        };
        // The title is not optional on the wire; an empty one is what the link plugin already treats
        // as "no title", so a tab without one degrades rather than being refused.
        let t = title.clone().unwrap_or_default();
        self.shared
            .links
            .send(&url, &t)
            .await
            .map(|_| serde_json::json!({"ok": true, "url": url, "title": title}).to_string())
            .map_err(zbus::fdo::Error::Failed)
    }

    // ── Wake word ───────────────────────────────────────────────────────────

    /// What the wake listener is doing, and why it is not, if it is not.
    async fn wake_status(&self) -> String {
        serde_json::to_string(&self.wake.status().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// The hard mute. Stops reading the microphone; does not forget the preference.
    async fn wake_mute(&self, muted: bool) -> String {
        self.wake.set_muted(muted);
        serde_json::to_string(&self.wake.status().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// Turn wake listening on or off. Persisted.
    async fn wake_enable(&self, on: bool) -> zbus::fdo::Result<String> {
        let mut c = self.wake.config().await;
        c.enabled = on;
        self.wake.set_config(c).await.map_err(zbus::fdo::Error::Failed)?;
        Ok(serde_json::to_string(&self.wake.status().await).unwrap_or_default())
    }

    /// Replace the wake-word list. Several may be loaded at once.
    async fn wake_words(&self, words: Vec<String>) -> zbus::fdo::Result<String> {
        let mut c = self.wake.config().await;
        c.words = words.into_iter().filter(|w| !w.trim().is_empty()).collect();
        self.wake.set_config(c).await.map_err(zbus::fdo::Error::Failed)?;
        Ok(serde_json::to_string(&self.wake.status().await).unwrap_or_default())
    }

    // ── The laptop as the phone's audio device (§0b, #46/#46a) ──────────────

    /// Status of the Bluetooth hands-free link. See `integration/btaudio.rs`.
    async fn bt_audio(&self) -> String {
        serde_json::to_string(&crate::integration::btaudio::status().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// Bring the hands-free link up or take it down. Returns a sentence for a human either way.
    async fn bt_audio_connect(&self, on: bool) -> zbus::fdo::Result<String> {
        let r = if on {
            crate::integration::btaudio::connect().await
        } else {
            crate::integration::btaudio::disconnect().await
        };
        r.map_err(zbus::fdo::Error::Failed)
    }

    // ── Phase 4: proximity lock (T18) ───────────────────────────────────────

    async fn proximity_status(&self) -> String {
        serde_json::to_string(&self.proximity.status().await)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }

    /// `grace_secs` of 0 leaves the current value alone. Values below 30 are raised to 30 —
    /// anything shorter sits inside the window where the phone's service is routinely killed
    /// and restarted, which would make false locks the common case.
    async fn set_proximity_lock(&self, on: bool, grace_secs: u32) -> String {
        if grace_secs > 0 {
            self.proximity.set_grace(grace_secs as u64);
        }
        self.proximity.set_enabled(on);
        serde_json::to_string(&self.proximity.status().await).unwrap_or_default()
    }

    /// The automation API token, for wiring up a script or Home Assistant.
    ///
    /// Safe to expose here: the session bus is already authenticated to this user, and
    /// anything that can call this could equally read the file it came from.
    async fn api_token(&self) -> String {
        self.api.token().to_string()
    }

    /// Currently *connected* peers, as opposed to merely discovered ones. The
    /// distinction matters: a phone can be known and paired but not reachable.
    async fn sessions(&self) -> Vec<(String, String)> {
        self.sessions
            .list()
            .await
            .into_iter()
            .map(|s| (s.peer.device_id.clone(), s.peer.device_name.clone()))
            .collect()
    }

    #[zbus(property)]
    async fn tls_fingerprint(&self) -> String {
        self.tls_id.fingerprint.clone()
    }

    #[zbus(property)]
    async fn device_id(&self) -> String {
        self.device_id.clone()
    }

    #[zbus(property)]
    async fn version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }

    /// Is phone-as-webcam usable right now, and if not, why? Exposed separately
    /// because this is the capability most likely to break invisibly — it depends
    /// on Secure Boot remaining disabled (§9 risk register).
    #[zbus(property)]
    async fn virtual_camera_device(&self) -> String {
        self.manifest.virtual_camera.device.clone().unwrap_or_default()
    }
}

impl Daemon {
    /// The input session, or a D-Bus error explaining that it is not enabled.
    ///
    /// Deliberately not part of the exported interface — a private helper on the same type. The
    /// message it produces is the one a UI shows, so it names the action rather than the state.
    async fn require_input(
        &self,
    ) -> zbus::fdo::Result<std::sync::Arc<stream::input::VirtualInput>> {
        self.input.read().await.clone().ok_or_else(|| {
            zbus::fdo::Error::Failed(
                "virtual input is not enabled. It is off by default because it is remote \
                 control of this desktop — turn it on with `orbitctl input on`."
                    .into(),
            )
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("ORBIT_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    tracing::info!(version = env!("CARGO_PKG_VERSION"), "orbitd starting");

    // rustls 0.23 requires the crypto provider to be chosen explicitly when more
    // than one could apply. Doing it here rather than relying on feature flags means
    // a future dependency cannot silently reintroduce the ambiguity — the panic it
    // produces surfaces only at the first TLS handshake, far from the cause.
    if rustls::crypto::ring::default_provider().install_default().is_err() {
        tracing::debug!("rustls crypto provider was already installed");
    }

    let conn = zbus::Connection::session().await?;
    let manifest = capability::probe_laptop(&conn).await;

    // Sessions are created *before* the plugins, because plugins now send as well as
    // receive: media commands, notification replies and file chunks all go outward. An
    // earlier ordering would have needed a late-bound handle set after construction, which
    // is the kind of half-initialised state that panics once, in production, months later.
    let sessions = std::sync::Arc::new(protocol::session::Sessions::default());

    // One instance of each plugin, shared between the registry (which dispatches inbound
    // packets to it) and the D-Bus surface (which drives it). Two instances would look
    // exactly like the feature silently not working — see `plugin::Shared`.
    // One input handle, shared between the D-Bus surface (which opens and closes the session)
    // and the plugin (which applies events from the phone). Two handles would mean the phone
    // talking to a session the UI thinks is closed.
    let input_handle: plugin::input::InputHandle =
        std::sync::Arc::new(tokio::sync::RwLock::new(None));

    // Posts phone notifications into GNOME's own notification service.
    // `new` already returns an Arc, so no wrapping here.
    let desktop_notify = integration::desktop_notify::DesktopNotifier::new(conn.clone());

    // Built before `Shared` because the notification plugin needs it too — one instance, so a code
    // captured from a notification is the same code the D-Bus surface hands out.
    let otp_plugin = std::sync::Arc::new(plugin::otp::OtpPlugin::default());

    // Built before `Shared` for the same reason as the OTP plugin: the file-transfer plugin has to
    // hand a received clipboard image to the *same* clipboard instance the D-Bus surface reads, or an
    // image would arrive and never appear in the history.
    let clipboard_plugin =
        std::sync::Arc::new(plugin::clipboard::ClipboardPlugin::new(sessions.clone()));

    // Loaded before anything can ask to capture: an unset passphrase must read as "refuse", not as
    // "allow until configured".
    let screenguard = std::sync::Arc::new(screenguard::Guard::load());
    tracing::info!(
        passphrase_set = screenguard.has_passphrase(),
        allow_remote = screenguard.allows_remote(),
        "screen-capture guard loaded"
    );

    // The phone's passphrase, held only in memory so its challenges can be answered without retyping.
    let peer_secret = std::sync::Arc::new(screenguard::PeerSecret::default());

    // Built here rather than in the `Daemon` literal below, because the call plugin drives it too.
    // One instance: two would each start their own resident injector on the phone, and the second
    // one's `pkill -f` would take the first one's server down under it.
    let phone_control = integration::phone_control::PhoneControl::new();

    // Before `Shared`, because the notification plugin is handed it: a call arrives as a
    // notification, so the two are the same event and must be the same instance.
    let call_plugin = std::sync::Arc::new(plugin::call::CallPlugin::new(
        phone_control.clone(),
        desktop_notify.clone(),
        sessions.clone(),
    ));

    // Streaming. Given the probed virtual-camera device rather than probing again, so the
    // manifest stays the single source of truth for what hardware exists.
    //
    // Built before `Shared` because the screen-mirror plugin holds it: "stop" from the phone has to
    // reach the capture and not just the notice about it, and a late-bound handle set after
    // construction is the half-initialised state the ordering note above exists to avoid.
    let streams = stream::Manager::new(
        conn.clone(),
        manifest.virtual_camera.device.clone(),
        manifest.compositor.monitors.clone(),
        input_handle.clone(),
    );

    let shared = plugin::Shared {
        clipboard: clipboard_plugin.clone(),
        phone_cost: std::sync::Arc::new(plugin::phone_cost::PhoneCostPlugin::default()),
        media: std::sync::Arc::new(plugin::media::MediaPlugin::new(sessions.clone())),
        watch: std::sync::Arc::new(plugin::watch::WatchPlugin::new(sessions.clone())),
        battery_laptop: std::sync::Arc::new(plugin::battery::LaptopBatteryPlugin::new(
            sessions.clone(),
        )),
        notification: std::sync::Arc::new(plugin::notification::NotificationPlugin::new(
            sessions.clone(),
            desktop_notify.clone(),
            otp_plugin.clone(),
            call_plugin.clone(),
        )),
        filetransfer: std::sync::Arc::new(plugin::filetransfer::FileTransferPlugin::new(
            sessions.clone(),
            desktop_notify.clone(),
            clipboard_plugin.clone(),
        )),
        input: std::sync::Arc::new(plugin::input::InputPlugin::new(input_handle.clone())),
        otp: otp_plugin.clone(),
        sms: std::sync::Arc::new(plugin::sms::SmsPlugin::new(sessions.clone())),
        shortcuts: std::sync::Arc::new(plugin::shortcuts::ShortcutsPlugin::new(sessions.clone())),
        findme: std::sync::Arc::new(plugin::findme::FindMePlugin::new(
            sessions.clone(),
            desktop_notify.clone(),
        )),
        hunt: std::sync::Arc::new(plugin::hunt::HuntPlugin::new(sessions.clone())),
        commands: std::sync::Arc::new(plugin::commands::CommandsPlugin::new(sessions.clone())),
        notes: std::sync::Arc::new(plugin::notes::NotesPlugin::new(
            sessions.clone(),
            desktop_notify.clone(),
            conn.clone(),
        )),
        deskmedia: std::sync::Arc::new(plugin::deskmedia::DeskMediaPlugin::new(
            sessions.clone(),
            conn.clone(),
        )),
        // Holds the stream manager for the same reason the screen-mirror plugin does: "off" has to
        // reach the capture itself, not only the phone that was asked to listen.
        deskaudio: std::sync::Arc::new(plugin::deskaudio::DeskAudioPlugin::new(
            sessions.clone(),
            streams.clone(),
        )),
        screenmirror: std::sync::Arc::new(plugin::screenmirror::ScreenMirrorPlugin::new(
            sessions.clone(),
            screenguard.clone(),
            peer_secret.clone(),
            desktop_notify.clone(),
            streams.clone(),
        )),
        links: std::sync::Arc::new(plugin::links::LinksPlugin::new(
            sessions.clone(),
            desktop_notify.clone(),
        )),
        photos: std::sync::Arc::new(plugin::photos::PhotosPlugin::new(
            sessions.clone(),
            desktop_notify.clone(),
        )),
        call: call_plugin.clone(),
        // Unlock. Registered like any other plugin, and it is worth saying why that is safe: it is
        // pure relay. It generates nothing, verifies nothing and decides nothing — see
        // `plugin::unlock` and `docs/UNLOCK_DESIGN.md` property 1. Nothing about how this laptop
        // unlocks changes until the user installs one line of PAM configuration by hand.
        unlock: std::sync::Arc::new(plugin::unlock::UnlockPlugin::new(sessions.clone())),
    };
    // Mutual reference, set after both exist: file transfer tells the photos plugin where a fetched
    // original landed.
    shared.filetransfer.attach_photos(shared.photos.clone());

    // Same shape, and for the same reason: a call on the phone ducks and pauses the laptop's own
    // media, so the call plugin needs the handle to it. Attaching is also what starts the watchdog
    // that puts the volume back if the daemon was killed mid-call — see `plugin::call`.
    shared.call.attach_deskmedia(shared.deskmedia.clone());

    // Voice. The sidecar is started lazily on first use — it holds a few hundred MB of model.
    //
    // The script is looked up next to the repo by default so a development checkout works, and can
    // be pointed elsewhere for an installed layout.
    let voice_script = std::env::var_os("ORBIT_TRANSCRIBE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(
                "Documents/Arduino/HomeAutoMay-20260603T132205Z-3-001/HomeAutoMay/tools/orbit-transcribe.py",
            )
        });

    // The wake sidecar sits beside the transcribe one, so it is derived from that path rather than
    // repeating the checkout layout — one place to change if the tools move.
    let wake_script = std::env::var_os("ORBIT_WAKE_SCRIPT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            voice_script
                .parent()
                .map(|d| d.join("orbit-wake.py"))
                .unwrap_or_default()
        });

    // Streaming recognition sits beside the other two sidecars, for the same reason.
    let stream_script = std::env::var_os("ORBIT_STREAM_SCRIPT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            voice_script
                .parent()
                .map(|d| d.join("orbit-stream.py"))
                .unwrap_or_default()
        });

    let plugins =
        std::sync::Arc::new(plugin::Registry::with_defaults(&manifest, shared.clone()).await);
    tracing::info!(count = plugins.list().await.len(), "plugins registered");

    // Restore a virtual-input opt-in given on an earlier run.
    //
    // Opened here rather than lazily on the first event, because the session has to exist before a peer
    // sends anything — a phone whose trackpad is already open would otherwise have its first gestures
    // refused for no visible reason.
    if let Some((true, mode)) = recall_input_pref() {
        let want = if mode.is_empty() { None } else { Some(mode.clone()) };
        let opened = match want.as_deref() {
            Some("relative") => stream::input::VirtualInput::open_relative_only(&conn).await,
            Some("virtual") => stream::input::VirtualInput::open(&conn, None).await,
            Some(connector) => stream::input::VirtualInput::open(&conn, Some(connector)).await,
            // The remembered default, and the same choice `input_enable` makes for it above: no
            // screencast association until something is actually being mirrored, or the desktop
            // would announce itself as shared from the moment the daemon starts.
            None => stream::input::VirtualInput::open_relative_only(&conn).await,
        };
        match opened {
            Ok(vi) => {
                vi.set_enabled(true);
                *input_handle.write().await = Some(vi);
                tracing::info!(
                    mode = if mode.is_empty() { "primary screen" } else { mode.as_str() },
                    "restored the virtual-input opt-in from a previous run"
                );
            }
            // Not fatal, and said out loud: the desktop may simply not be able to offer it right now
            // (no compositor session yet), and silently starting without it would look like the setting
            // having been forgotten.
            Err(e) => tracing::warn!("could not restore virtual input: {e}"),
        }
    }

    // Watch the laptop's own players so the phone's remote follows what is actually happening. Started
    // here explicitly: `Plugin::start` is never called by the registry, so anything that needs a
    // background task has to be launched from main. See the note on the command list above.
    shared.deskmedia.clone().spawn_watcher();
    // The laptop's Do Not Disturb, for the phone. Registered here rather than through `Shared` because
    // nothing else in the daemon needs a handle to it; its watcher follows GNOME's own change signal.
    {
        let dnd = std::sync::Arc::new(plugin::dnd::DndPlugin::new(sessions.clone()));
        plugins.register(dnd.clone(), &manifest).await;
        dnd.spawn_watcher();
    }
    // The laptop battery's push-on-change loop. `battery.rs` has always had one — "plugging the charger
    // in reaches the phone immediately" — but for the reason above it was never started, so the phone
    // only ever learned the charge when its link came up. Found 2026-09-28 while wiring the DND watcher.
    if let Err(e) = shared.battery_laptop.start().await {
        tracing::warn!("laptop battery watcher did not start: {e}");
    }
    // Give search-and-play the channel to the browser extension, so "same tab" can actually reuse a
    // tab. Done here rather than in the constructor because `WatchPlugin` is built first; see
    // `WatchPlugin::attach_deskmedia`.
    shared.watch.attach_deskmedia(shared.deskmedia.clone());
    // Put the pinned notes back in the tray. Started from here for the same reason as the watcher above:
    // `Plugin::start` is never called by the registry, so a plugin with anything to do at startup has to
    // be given a line in main. It is a no-op for anything gnome-shell still has on screen from the last
    // run, because the record of what was posted is persisted with the notes themselves.
    {
        let notes = shared.notes.clone();
        tokio::spawn(async move { notes.reconcile_sticky().await });
    }
    // Watch the laptop's own volume, so the phone's slider follows a change made at the laptop rather than
    // only one it asked for itself. Event-driven off `pactl subscribe`; see the method's note.
    tokio::spawn(shared.deskmedia.clone().watch_master_volume());

    // The unlock relay's socket. Started here for the same reason as the watcher above:
    // `Plugin::start` is never called by the registry.
    //
    // A failure to bind is logged and not fatal, deliberately. Everything else this daemon does
    // must keep working if the unlock socket cannot be created, and the consequence of it being
    // absent is only that the PAM helper reports "no relay" and the password prompt appears — which
    // is the same outcome as the phone being switched off.
    {
        let unlock = shared.unlock.clone();
        tokio::spawn(async move {
            if let Err(e) = plugin::unlock::serve_socket(unlock).await {
                tracing::warn!("the unlock relay socket is not listening: {e}");
            }
        });
    }

    // End a mirror of this screen once the phone that was watching it has no session left.
    //
    // The bulk plane has its own keep-alive and does eventually notice a dead peer, but only when a
    // write to it fails — and a write to a phone that vanished rather than closed keeps being
    // retransmitted until TCP gives up. Measured 2m16s from the phone leaving its viewer to the
    // pipeline stopping, with Mutter recording and GNOME's screen-sharing indicator up for all of it.
    //
    // The control session is the cheaper witness. It closes the moment the phone's process dies, and
    // within `session::SILENCE_LIMIT` (45s) when the phone simply goes out of range, so this bounds
    // the worst case at something chosen rather than at the kernel's retransmission schedule. A
    // `mirror-out` stream whose phone has no session is a capture with nobody on the other end: the
    // viewer sends its touches over that same control session, so a phone without one is not watching
    // even if the video socket is somehow still open.
    {
        let streams = streams.clone();
        let sessions = sessions.clone();
        let screenmirror = shared.screenmirror.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let mirroring = streams.status().await.iter().any(|s| s.kind == "mirror-out");
                if mirroring && sessions.any_device_id().await.is_none() {
                    tracing::info!(
                        "no phone has a session any more, so nobody is watching this screen; \
                         ending the capture"
                    );
                    // Through the plugin rather than `streams.stop`, so the "Orbit is presenting this
                    // screen" announcement is withdrawn by the same act that ends the capture.
                    screenmirror.stop().await;
                }
            }
        });
    }
    tracing::info!(
        dest = %shared.filetransfer.destination().display(),
        "incoming files land here"
    );

    // Protocol identity. Both the device id and the certificate persist under the
    // state dir, so a pairing survives daemon restarts and reinstalls.
    let device_id = protocol::device_id()?;
    let tls_id = std::sync::Arc::new(protocol::tls::load_or_create(&device_id)?);
    tracing::info!(device_id = %device_id, fingerprint = %tls_id.fingerprint, "protocol identity");

    let peers: PeerMap = std::sync::Arc::new(tokio::sync::RwLock::new(Default::default()));
    // Seeded from disk, so a restarted daemon can unicast straight to where the phone was last seen
    // instead of waiting for a broadcast to be heard — see `discovery::announce_unicast` for why a
    // broadcast may never be heard at all on Wi-Fi.
    let peer_addrs: PeerAddrs =
        std::sync::Arc::new(tokio::sync::RwLock::new(recall_peer_addrs()));
    let peer_addrs_disc = peer_addrs.clone();

    // TLS listener: peers connect back to us after seeing an announcement.
    {
        let peers = peers.clone();
        let tls_id = tls_id.clone();
        let pa_tls = peer_addrs.clone();
        let shared_open = shared.clone();
        let on_peer = std::sync::Arc::new(
            move |id: protocol::Identity, fp: String, addr: std::net::SocketAddr| {
                let peers = peers.clone();
                let pa = pa_tls.clone();
                let shared = shared_open.clone();
                tokio::spawn(async move {
                    // Record the address it connected from AND every address it
                    // advertises, so the probe can measure it on each subnet.
                    let mut v = pa.write().await;
                    if !v.contains(&addr.ip()) {
                        v.push(addr.ip());
                    }
                    for a in &id.addresses {
                        if let Ok(ip) = a.parse::<std::net::IpAddr>() {
                            if !v.contains(&ip) {
                                v.push(ip);
                            }
                        }
                    }
                    drop(v);
                    let device_id = id.device_id.clone();
                    let name = id.device_name.clone();
                    peers.write().await.insert(device_id.clone(), (id, fp));

                    // Resync on every session open, not just the first.
                    //
                    // The phone's notification listener and its socket are killed and
                    // restarted independently (§3.4), so after a reconnect our list has
                    // silently drifted from what is actually in the phone's shade. Without
                    // this the only fix a user could find would be rebooting something,
                    // and a stale list is indistinguishable from a broken feature.
                    //
                    // Small delay so the request does not race the peer finishing its own
                    // handshake bookkeeping; it is cheap and this is not a hot path.
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    let asked = shared.notification.request_sync().await;
                    tracing::info!(device = %name, peers = asked, "asked for a notification resync");

                    // Forget what the phone could do last time, so it is asked again.
                    //
                    // A session opening is precisely when its answer may have changed: the app has
                    // restarted, and a permission granted in between would otherwise stay invisible.
                    // Measured: granting `ANSWER_PHONE_CALLS` over ADB and relaunching the app left
                    // `orbitctl call status` reporting the permission missing, because the cached value
                    // was `Some(false)` and the capability is only asked for when unknown.
                    shared.call.forget_capabilities().await;

                    // Ask the phone which Orbit actions it publishes as shortcuts, so Barycentre can
                    // draw the picker without the user having to prompt it. The phone answers with
                    // `state`; nothing waits for it, and a phone that never answers simply leaves the
                    // section saying so.
                    shared.shortcuts.request().await;

                    // Tell the phone what commands it may run.
                    //
                    // Done here rather than in the plugin's `start()`, because nothing calls `start()` —
                    // it is a trait method the registry never invokes, so a publish there ran exactly
                    // never and the phone's command launcher stayed empty.
                    if shared.commands.publish().await {
                        tracing::info!(device = %name, "published the command list");
                    }
                    // Notes are exchanged as a full set, both directions, and the peer answers with its
                    // own — so one push per connect is enough to converge.
                    let sent = shared.notes.publish_all().await;
                    tracing::info!(device = %name, peers = sent, "published notes");
                    // What is playing on this laptop right now. The watcher only sends *changes*, so
                    // without this the phone's remote stayed empty until the laptop happened to change
                    // track — which on a paused player is never.
                    shared.deskmedia.publish().await;
                    // And whether this laptop's volume belongs on the phone's slider. Kept on this
                    // side because the phone can only remember what it was last told, and after a
                    // laptop reboot nothing had told it anything — reported as the volume bar simply
                    // being gone.
                    shared.deskmedia.reassert_volume_keys().await;
                });
            },
        );
        // Built once at startup. An earlier version used a closure so a
        // later-registered plugin would be reflected without a restart, but that
        // required `blocking_read` on a tokio RwLock from inside a task, which panics.
        // Plugins are static for now, so a value is both correct and simpler.
        let plugin_names: Vec<String> =
            plugins.list().await.into_iter().map(|(id, ..)| id).collect();
        let ours = std::sync::Arc::new(
            protocol::discovery::with_local_addresses(
                protocol::discovery::build_identity(&device_id, &manifest, plugin_names),
            )
            .await,
        );
        // Inbound plugin packets go to the registry. Unknown plugins are logged and
        // ignored rather than erroring, so either half can ship a new plugin first.
        let reg = plugins.clone();
        // Awaited in the session read loop rather than spawned per packet. File-transfer
        // chunks must be hashed in sequence, and a spawned-per-packet dispatch made
        // arrival order arbitrary — see the `Dispatch` doc comment for why that failure is
        // so hard to diagnose from the symptom.
        let dispatch: protocol::session::Dispatch = std::sync::Arc::new(
            move |device_id: String, pkt: protocol::Packet| {
                let reg = reg.clone();
                Box::pin(async move {
                    if let protocol::Packet::Plugin { plugin, body } = pkt {
                        if !reg.deliver(&plugin, &device_id, body).await {
                            tracing::debug!(plugin = %plugin, "no such plugin; ignored");
                        }
                    }
                    None
                })
            },
        );
        // Bulk plane: video, on its own connection with binary framing. Base64 inside the
        // control session costs 33% (measured), which is fine for a photo and indefensible
        // for a 6 Mbps stream on a ~13 Mbps link — see `protocol::bulk`.
        let sm = streams.clone();
        let on_bulk: protocol::discovery::BulkHandler = std::sync::Arc::new(
            move |req: protocol::discovery::BulkRequest,
                  st: protocol::discovery::BulkStream| {
                let sm = sm.clone();
                Box::pin(async move { sm.handle_bulk(req, st).await })
            },
        );
        let ss = sessions.clone();
        tokio::spawn(async move {
            if let Err(e) =
                protocol::discovery::serve_tls(
                    tls_id, ours, ss, dispatch, on_peer, on_bulk,
                )
                .await
            {
                tracing::error!("TLS listener stopped: {e}");
            }
        });
    }

    // UDP discovery: note who is out there, but do not auto-connect. Connecting is
    // an explicit action so an unpaired device on a hostile network cannot pull us
    // into a handshake just by shouting.
    //
    // We do, however, *answer*. Saying where we are is not the same as initiating anything, and without a
    // reply the phone's reconnect time is set entirely by our announce timer: it waits in a blocking
    // receive it cannot shorten, and if its socket was bound before the network changed it may not hear us
    // on the new interface at all. Answering makes the phone's broadcast a question with a round-trip
    // answer. Rate-limited per address so it cannot be used as a reflector — see `SolicitLimiter`.
    {
        let peers = peers.clone();
        let own_id = device_id.clone();
        let solicit = std::sync::Arc::new(protocol::discovery::SolicitLimiter::new(
            std::time::Duration::from_secs(1),
        ));
        let plugins_for_reply = plugins.clone();
        let manifest_for_reply = manifest.clone();
        let device_id_for_reply = device_id.clone();
        tokio::spawn(async move {
            let pa = peer_addrs_disc.clone();
            let cb = move |id: protocol::Identity, addr: std::net::SocketAddr| {
                tracing::info!(device = %id.device_name, %addr, "discovered peer");
                let peers = peers.clone();
                let pa = pa.clone();
                // Answer immediately, before the bookkeeping: the point of the reply is latency, and a
                // peer that just changed network is waiting on exactly this datagram.
                if solicit.allow(addr.ip()) {
                    let plugins = plugins_for_reply.clone();
                    let manifest = manifest_for_reply.clone();
                    let me = device_id_for_reply.clone();
                    tokio::spawn(async move {
                        let names: Vec<String> =
                            plugins.list().await.into_iter().map(|(id, ..)| id).collect();
                        let ident = protocol::discovery::with_local_addresses(
                            protocol::discovery::build_identity(&me, &manifest, names),
                        )
                        .await;
                        // Back to the port we listen on, not the source port: the peer's sending socket
                        // is ephemeral and may already be closed, while 5290 is where it waits for this.
                        let to = std::net::SocketAddr::new(addr.ip(), protocol::PORT);
                        match protocol::discovery::announce_to(&ident, to).await {
                            Ok(()) => tracing::info!(%to, "answered a peer's broadcast"),
                            // Info, not debug: debug is filtered in this deployment, and a reply that
                            // silently fails is exactly the failure this whole change exists to remove.
                            Err(e) => tracing::info!(%to, "could not answer a peer's broadcast: {e}"),
                        }
                    });
                }
                tokio::spawn(async move {
                    {
                        let mut v = pa.write().await;
                        if !v.contains(&addr.ip()) {
                            v.push(addr.ip());
                        }
                    }
                    peers
                        .write()
                        .await
                        .entry(id.device_id.clone())
                        .or_insert((id, "<not connected>".into()));
                });
            };
            if let Err(e) = protocol::discovery::listen_udp(own_id, cb).await {
                tracing::error!("UDP discovery stopped: {e}");
            }
        });
    }

    // ── Phase 4: outward integrations and the automation API ────────────────
    // Two backends behind one interface: the strip driven directly over realtime UDP, or HyperHDR when it
    // is the thing that owns the LEDs. See `integration::light` for why direct is preferred here.
    let wled = integration::wled::Wled::new();
    let light = integration::light::Light::new(
        wled.clone(),
        std::sync::Arc::new(integration::hyperhdr::HyperHdr::default()),
    );
    let esp = integration::esp::Esp::new();

    // Built here rather than further down with the other engines, because the lights plugin and the
    // local HTTP API both need it: the phone's source selector reports what is *actually* driving the
    // strip, and only the engine knows that. It is constructed but not started — the supervisor below
    // owns starting it, and still does.
    //
    // `monitors` is the capability manifest's list, which `capability::compositor::probe` already
    // orders active-and-primary first. That ordering is exactly what screen mode needs and the reason
    // no connector is hardcoded: at home the lid is shut and the desktop is on HDMI-1, so a hardcoded
    // eDP-1 would ask Mutter to record a monitor it refuses with "Monitor not active".
    let ambient_engine = ambient::Ambient::new(
        light.clone(),
        voice_script.parent().map(|d| d.join("orbit-ambient.py")).unwrap_or_default(),
        Some(conn.clone()),
        manifest.compositor.monitors.clone(),
    );

    // The notification-flash switch, put back the way it was left. One flag, no I/O beyond the read.
    light.set_notify_flash(plugin::lights::recall_notify_flash());

    // …and the plugin that has the notifications is handed the light that does the flashing. The
    // toggle, the persistence and the compositing into ambient frames all existed; this is the call
    // that was missing, so `notify_flash` was a preference nothing consulted.
    shared.notification.attach_light(light.clone());

    // Registered here rather than in `Registry::with_defaults`, because it needs `esp` and `wled` and
    // those are built after the registry. Registering late is supported and is the smaller change:
    // hoisting the two integrations above the registry would move a dozen unrelated lines to make one
    // plugin's dependency order read nicer.
    //
    // This is what makes the phone's Lights tab a control surface rather than a readout. The capability
    // was already here — `esp.send()` has driven the relays since 2026-08-19 — but nothing carried it over
    // the session protocol, so the tab could only ever report.
    plugins
        .register(
            {
                let lights = std::sync::Arc::new(plugin::lights::LightsPlugin::new(
                    esp.clone(),
                    wled.clone(),
                    Some(sessions.clone()),
                    Some(light.clone()),
                    Some(ambient_engine.clone()),
                ));
                // So a room change made anywhere else reaches the phone at once. See
                // `plugin::lights::announce_room_change`.
                plugin::lights::set_announcer(lights.clone());
                lights
            },
            &manifest,
        )
        .await;
    // The strip follows the laptop into sleep. Spawned here because this is the first point at which
    // both halves exist; see `suspend` for why it holds a logind delay lock rather than just
    // listening, which is where it parts company with HyperHDR's handler.
    suspend::spawn(wled.clone(), ambient_engine.clone(), sessions.clone());

    let profiles = std::sync::Arc::new(automation::profiles::Profiles::load(
        light.clone(),
        esp.clone(),
    ));
    let proximity = automation::proximity::Proximity::new(sessions.clone(), conn.clone());

    // Proximity lock evaluation. 15s is short enough that the grace period is honoured
    // closely and long enough that the tick costs nothing.
    {
        let prox = proximity.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                tick.tick().await;
                prox.tick().await;
            }
        });
    }

    // Route desktop notification interactions back to the phone.
    //
    // Without this the buttons are decoration: GNOME shows "Answer"/"Decline", the user presses
    // one, and nothing happens on the phone. Two signals matter:
    //
    // * `ActionInvoked` — a button, or the body itself (the spec's "default" action).
    // * `NotificationClosed` — the bubble went away. Reason 2 is "dismissed by the user", which
    //   should clear it on the phone too, so the two devices agree on what is outstanding.
    //   Our own `CloseNotification` calls also raise this, which is why they are recorded and
    //   filtered — otherwise clearing on the phone bounces back as a dismissal and returns.
    {
        let dn = desktop_notify.clone();
        let notif = shared.notification.clone();
        let conn_sig = conn.clone();
        let findme_for_actions = shared.findme.clone();
        let photos_for_actions = shared.photos.clone();
        let call_for_actions = shared.call.clone();
        let screenmirror_for_actions = shared.screenmirror.clone();
        let notes_for_actions = shared.notes.clone();
        tokio::spawn(async move {
            let proxy = match zbus::Proxy::new(
                &conn_sig,
                "org.freedesktop.Notifications",
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
            )
            .await
            {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("cannot watch notification actions: {e}");
                    return;
                }
            };

            let invoked = proxy.receive_signal("ActionInvoked").await;
            let closed = proxy.receive_signal("NotificationClosed").await;
            let (Ok(mut invoked), Ok(mut closed)) = (invoked, closed) else {
                tracing::warn!("could not subscribe to notification signals");
                return;
            };

            loop {
                tokio::select! {
                    Some(msg) = futures_util::StreamExt::next(&mut invoked) => {
                        let Ok((id, action_id)) = msg.body().deserialize::<(u32, String)>()
                        else { continue };
                        use integration::desktop_notify::UserAction;
                        // Our own notifications are handled first, before the phone-key lookup.
                        // They have no phone key by definition, so requiring one here would have
                        // discarded every local action before it was ever dispatched — which is what
                        // the first version of this did.
                        if let Some(name) = action_id.strip_prefix("local:") {
                            if name == "stopring" {
                                findme_for_actions.stop_laptop_ring().await;
                                tracing::info!("stopped ringing from the notification");
                            } else if name == "screen-stop" {
                                // The "Stop" button on the capture announcement. It has been posted
                                // with this action since the announcement existed and nothing
                                // handled it, so pressing it logged "unhandled local notification
                                // action" and the capture carried on — the announcement is supposed
                                // to be the thing you can always act on.
                                let told = screenmirror_for_actions.stop().await;
                                tracing::info!(told, "stopped the capture from the announcement");
                            } else if let Some(id) = name.strip_prefix("photo-get:") {
                                // "Save to laptop" on a photo notification. Auto-fetch is off by default
                                // because originals are megabytes over the phone's link, so this button is
                                // the intended way to pull one.
                                match id.parse::<i64>() {
                                    Ok(id) => match photos_for_actions.fetch(id).await {
                                        Ok(()) => tracing::info!(id, "fetching a photo from the notification"),
                                        Err(e) => tracing::warn!(id, "could not fetch: {e}"),
                                    },
                                    Err(_) => tracing::warn!(%id, "unparseable photo id"),
                                }
                            } else if let Some(rest) = name.strip_prefix("photo-open:") {
                                open_photo(&photos_for_actions, rest, false).await;
                            } else if let Some(rest) = name.strip_prefix("photo-folder:") {
                                open_photo(&photos_for_actions, rest, true).await;
                            } else if let Some(id) = name.strip_prefix("note-pin:") {
                                // "Keep on desktop" on the notice that a note arrived from the phone.
                                // Pinning is what makes it persistent, and the reconcile that follows
                                // retires the notice this button was on.
                                match notes_for_actions.set_pinned(id, true).await {
                                    Ok(n) => tracing::info!(id = %n.id, "kept a note on the desktop"),
                                    Err(e) => tracing::warn!(%id, "could not pin: {e}"),
                                }
                            } else if let Some(id) = name.strip_prefix("note-unpin:") {
                                // "Unpin" on a sticky note: take it off the desktop, keep the note.
                                // Goes through `set_pinned` rather than closing the bubble directly,
                                // because the pin is shared state — the phone has to hear about it, and
                                // the reconcile that follows is what actually removes the bubble.
                                match notes_for_actions.set_pinned(id, false).await {
                                    Ok(n) => tracing::info!(id = %n.id, "unpinned from the notification"),
                                    Err(e) => tracing::warn!(%id, "could not unpin: {e}"),
                                }
                            } else if let Some(id) = name.strip_prefix("note-done:") {
                                // "Done" is a real delete, tombstone and all, so it removes the note
                                // from the phone too. That is the intent — a sticky note you have dealt
                                // with is finished, not merely hidden here — and it is why the button
                                // labelled destructively sits furthest from the body of the bubble.
                                match notes_for_actions.delete(id).await {
                                    Ok(()) => tracing::info!(%id, "note done, from the notification"),
                                    Err(e) => tracing::warn!(%id, "could not delete: {e}"),
                                }
                            } else if let Some(what) = name.strip_prefix("call-") {
                                // Answer / Reject / Hang up on the call bubble. Each one re-reads
                                // the phone's call state and may refuse; a refusal is surfaced
                                // rather than logged only, because the user pressed a button and
                                // silence is indistinguishable from a broken one.
                                let done = match what {
                                    "answer" => call_for_actions.answer().await,
                                    "reject" => call_for_actions.reject().await,
                                    "hangup" => call_for_actions.hangup().await,
                                    other => Err(format!("no call action '{other}'")),
                                };
                                match done {
                                    Ok(v) => tracing::info!(%what, "call action from the \
                                                                    notification: {v}"),
                                    Err(e) => {
                                        tracing::warn!(%what, "call action refused: {e}");
                                        dn.post_local(
                                            "Orbit could not do that to the call",
                                            &e,
                                            "ring",
                                            None,
                                        )
                                        .await;
                                    }
                                }
                            } else {
                                tracing::debug!(%name, "unhandled local notification action");
                            }
                            continue;
                        }
                        // A body click on one of *our own* notifications. Checked before the phone-key
                        // lookup, because `default` is a name the spec reserves and it means something
                        // different depending on whose notification it is: for a phone notification it is
                        // "activate on the phone", and for ours it is whatever we registered.
                        if action_id == "default" {
                            if let Some(local) = dn.local_default_for(id).await {
                                if let Some(rest) = local.strip_prefix("photo-open:") {
                                    open_photo(&photos_for_actions, rest, false).await;
                                } else if let Some(rest) = local.strip_prefix("photo-folder:") {
                                    open_photo(&photos_for_actions, rest, true).await;
                                } else {
                                    tracing::debug!(%local, "unhandled local default action");
                                }
                                continue;
                            }
                        }
                        let Some(key) = dn.key_for(id).await else { continue };
                        match integration::desktop_notify::DesktopNotifier::parse_action(
                            &key, &action_id,
                        ) {
                            Some(UserAction::Activate { key }) => {
                                let _ = notif.act(&key, "activate", "").await;
                            }
                            Some(UserAction::Action { key, index }) => {
                                if let Err(e) =
                                    notif.act(&key, "action", &index.to_string()).await
                                {
                                    tracing::warn!("notification action failed: {e}");
                                }
                            }
                            Some(UserAction::Dismiss { key }) => {
                                // Same rule as the tray-clear path above, and needed separately
                                // because this one arrives as an action rather than a close.
                                let travels = notif
                                    .class_of(&key)
                                    .map(|c| plugin::notification::dismiss_travels(&c))
                                    .unwrap_or(false);
                                if travels {
                                    let _ = notif.act(&key, "dismiss", "").await;
                                }
                            }
                            Some(UserAction::Local { .. }) => {
                                // Unreachable: local actions are handled above, before the phone-key
                                // lookup. Kept so the match stays exhaustive if that changes.
                            }
                            None => {
                                // A reply: there is nowhere in a bubble to type one, since GNOME
                                // does not advertise inline-reply. Say so rather than silently
                                // doing nothing, and leave the notification up so the reply can
                                // still be sent from Orbit's menu.
                                tracing::info!(
                                    %key,
                                    "reply requested from the notification bubble — GNOME has no \
                                     inline reply, so use Orbit's menu to type one"
                                );
                            }
                        }
                    }
                    Some(msg) = futures_util::StreamExt::next(&mut closed) => {
                        let Ok((id, reason)) = msg.body().deserialize::<(u32, u32)>()
                        else { continue };
                        if dn.was_ours(id).await {
                            continue; // we closed it; not a user dismissal
                        }
                        let Some(key) = dn.key_for(id).await else { continue };
                        dn.forget(id).await;
                        // 2 = dismissed by the user. 1 is an expiry and 3 is a programmatic close
                        // by someone else; neither means "the user dealt with this".
                        if reason == 2 {
                            // ── Media dismissals stay on this machine ──────────────────────
                            //
                            // Clearing the laptop's tray was **pausing the music on the phone**. A
                            // MediaStyle notification is not a message about the player, it *is* the
                            // player's session UI — so `cancelNotification` tells Android the session
                            // is over and playback stops. Clearing a tray is a tidying gesture; it
                            // must not be able to stop what you are listening to.
                            //
                            // Checked by class rather than by package, so it holds for any player.
                            // `None` — the notification is already gone from our own list — is also
                            // "do not forward": a dismissal for something we no longer know about is
                            // not worth guessing at.
                            let travels = notif
                                .class_of(&key)
                                .map(|c| plugin::notification::dismiss_travels(&c))
                                .unwrap_or(false);
                            if travels {
                                if let Err(e) = notif.act(&key, "dismiss", "").await {
                                    tracing::debug!("could not dismiss on the phone: {e}");
                                }
                            } else {
                                tracing::debug!(
                                    %key,
                                    "dismissed here only — forwarding this would stop the player"
                                );
                            }
                        }
                    }
                    else => break,
                }
            }
        });
    }

    // Announce periodically.
    //
    // This was missing, and it mattered more than it looks: the daemon only ever announced when
    // something called the `Announce` method. Discovery therefore worked *only* because a human
    // (or a test) kept triggering it — a phone whose foreground service had been killed and
    // restarted, which §3.4 says is the normal case, had no way to find the laptop again. It
    // looked fine in every session where someone happened to run `orbitctl announce`.
    //
    // 60 s with a slim identity is ~24 KiB/hour of LAN broadcast across two interfaces. The
    // phone pays almost nothing for it: receiving a broadcast costs no transmit power and its
    // radio is already listening. An immediate announce at startup means a phone that is already
    // waiting does not have to sit through the first interval.
    //
    // The interval is not fixed, and that turned out to matter. At a flat 60 s a phone that has just
    // changed network sits unable to find the laptop for up to a minute, which is indistinguishable
    // from broken: measured on a real move between networks, the phone waited ~46 s, and then
    // connected 3 s after a manual `orbitctl announce`. The mechanism was never the problem, only how
    // often it ran.
    //
    // So the cadence follows whether anyone is actually listening for it. With no session live,
    // announcing is the single most useful thing the daemon can do and costs a few hundred bytes of
    // LAN broadcast; once a peer is connected the announcement is nearly pointless and drops back to
    // the slow rate. The fast rate applies exactly when nothing is working.
    const ANNOUNCE_WHEN_ALONE: u64 = 5;
    const ANNOUNCE_WHEN_LINKED: u64 = 60;
    {
        let plugins_for_announce = plugins.clone();
        let manifest_for_announce = manifest.clone();
        let device_id_for_announce = device_id.clone();
        let sessions_for_announce = sessions.clone();
        let addrs_for_announce = peer_addrs.clone();
        // How many addresses are worth a datagram each announce. Well above a phone's plausible count
        // (Wi-Fi, tether, mobile) with room for networks it moves between.
        const ADDRS_TO_KEEP: usize = 8;
        tokio::spawn(async move {
            // Compared against before writing, so the common case — nothing changed — touches no disk.
            let mut last_saved: Vec<std::net::IpAddr> = recall_peer_addrs();
            loop {
                let names: Vec<String> = plugins_for_announce
                    .list()
                    .await
                    .into_iter()
                    .map(|(id, ..)| id)
                    .collect();
                let ident = protocol::discovery::with_local_addresses(
                    protocol::discovery::build_identity(
                        &device_id_for_announce,
                        &manifest_for_announce,
                        names,
                    ),
                )
                .await;
                match protocol::discovery::announce(&ident).await {
                    Ok(n) if n > 0 => tracing::debug!(targets = n, "periodic announce"),
                    Ok(_) => tracing::debug!("periodic announce reached no broadcast address"),
                    Err(e) => tracing::debug!("periodic announce failed: {e}"),
                }
                // And directly to anywhere this peer has been reachable. Not a fallback for when the
                // broadcast fails — an addition, because a dropped broadcast fails *silently* and there is
                // nothing here that could detect it. On Wi-Fi the unicast is the one likely to arrive.
                // Filtered to this link first, then trimmed: trimming first would spend the budget on
                // addresses that are about to be discarded anyway.
                let seen = addrs_for_announce.read().await.clone();
                let known = protocol::discovery::recent_addrs(
                    &protocol::discovery::reachable_locally(&seen).await,
                    ADDRS_TO_KEEP,
                );
                if !known.is_empty() {
                    let n = protocol::discovery::announce_unicast(&ident, &known).await;
                    tracing::debug!(reached = n, of = known.len(), "unicast announce");
                    // Written back trimmed, so the file cannot grow without bound either.
                    if known != last_saved {
                        remember_peer_addrs(&known);
                        last_saved = known;
                    }
                }
                // A plain sleep rather than `interval`: `interval`'s first tick completes
                // immediately, so any ordering of announce-and-tick either fires twice at
                // startup or delays the first announce by a whole period. A sleep says exactly
                // what it does.
                let alone = sessions_for_announce.list().await.is_empty();
                let secs = if alone {
                    ANNOUNCE_WHEN_ALONE
                } else {
                    ANNOUNCE_WHEN_LINKED
                };
                tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
            }
        });
    }

    // Reap abandoned inbound transfers. 90s of silence is well past any real stall on a
    // link this project cares about — the slowest measured path does 13 Mbps, so a 64 KiB
    // chunk is milliseconds of transmission, not minutes.
    {
        let ft = shared.filetransfer.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                tick.tick().await;
                let n = ft.reap_stalled(90).await;
                if n > 0 {
                    tracing::info!(count = n, "reaped stalled inbound transfers");
                }
            }
        });
    }

    // Ambient lighting, put back the way it was left.
    //
    // Here rather than with the other restores further up, because the engine does not exist until this
    // point. Spawned rather than awaited: the sidecar starts `parec`, which waits on PipeWire, and
    // blocking startup on the audio stack would hold up everything behind something unrelated to it. A
    // failure is logged and dropped — the lights not coming back is a disappointment, never a reason for
    // the daemon to refuse to start.
    // Set before any start attempt, and unconditionally: the mode is a property of the engine rather
    // than of a run, so it must be right even if the lighting is currently off and switched on later.
    ambient_engine.set_mode(recall_ambient_mode());

    // Photo auto-fetch, put back the way it was left. Cheap and synchronous: it sets one flag, with no
    // process to spawn and nothing to reach over the network.
    if recall_flag("photos") == Some(true) {
        shared.photos.set_auto_fetch(true);
        tracing::info!("photo auto-fetch restored — every new photo's original will transfer");
    }

    // Ambient lighting is supervised, not merely started.
    //
    // Starting it once was not enough, and this is the whole of the user's original report: "the led lights
    // were reacting well to sound but in middle of playing it suddenly went back to normal glowing and even
    // if i play pause the song playing on laptop it doesnt go back to that sound reactive mode."
    //
    // Two separate faults were behind that, and only the first was fixed before. The engine used to die on
    // a *single* failed write, which against a strip that stalls is measured in seconds — now it tolerates
    // an unreachable strip for `WRITE_GRACE`. But when it does finally give up, nothing was ever going to
    // start it again: the engine holds no reconnect, and audio going quiet and loud again does not re-enter
    // its loop, which is exactly why play/pause appeared to do nothing. Proven by blackholing the strip for
    // 75 seconds — the session ended and stayed ended after the strip came back.
    //
    // So the retry lives here, above the engine, where it can outlive the engine's own lifetime. The
    // persisted preference is the authority: an explicit `ambient off` writes false and this loop then
    // leaves it alone, so supervision can never fight the user.
    {
        let amb = ambient_engine.clone();
        tokio::spawn(async move {
            // 20 seconds: fast enough that a strip coming back is picked up while the same song is still
            // playing, and slow enough that a strip switched off for the evening costs one cheap probe
            // every 20s rather than a spin. The light backend caches a negative probe for a few seconds,
            // so a failed attempt is nearly free.
            const EVERY: std::time::Duration = std::time::Duration::from_secs(20);
            let mut announced_failure = false;
            loop {
                if recall_ambient_pref() == Some(true) && !amb.is_running() {
                    match amb.start().await {
                        Ok(()) => {
                            tracing::info!("ambient lighting is running again");
                            announced_failure = false;
                        }
                        Err(e) => {
                            // Said once per outage, not once per attempt: a strip that is off for an hour
                            // would otherwise write 180 identical lines and bury everything else.
                            if !announced_failure {
                                tracing::warn!("ambient lighting is wanted but cannot start: {e}");
                                announced_failure = true;
                            }
                        }
                    }
                }
                tokio::time::sleep(EVERY).await;
            }
        });
    }

    // The keyboard light's keeper (#63).
    //
    // The override itself lives in `Wled::send_frame`, so every source carries it for free. What no
    // source can do is exist when there is no source: the node hands the strip back to its own effect
    // 2.4 s after the last realtime packet (`HOLD_SECS` plus the firmware's `REALTIME_GRACE_MS`), which
    // would take the keyboard light with it exactly when the desk is otherwise dark — nothing playing,
    // no screen following, which is the most likely state for someone who wants to see their keyboard.
    //
    // So when the light is on and nothing else is streaming, this sends the base frame — black, with the
    // bottom edge painted by `send_frame` like any other frame. That does take the strip: while it is
    // keeping the light alive the node's own effect cannot run, because realtime data outranks local
    // intent and this firmware runs no effect while it holds (`render()` in ORBITNODE_v0.1.ino). That is
    // the honest trade and it is stated in Barycentre next to the switch.
    //
    // "Is anything else streaming" is answered from the frame counter rather than a clock: if it has not
    // moved since this loop's own last frame, nothing else is sending. One tick of hysteresis, so a
    // source that stops is picked up on the second tick — 1.4 s at the worst, inside the 2.4 s hold.
    {
        let wled = light.wled().clone();
        tokio::spawn(async move {
            // Comfortably inside the hold, and cheap: 299 bytes at 1.4 Hz against the 25 fps this
            // device already sustains.
            const EVERY: std::time::Duration = std::time::Duration::from_millis(700);
            // `None` means "we have not been the last sender", which is also the state after somebody
            // else sends. The first tick after switching the light on therefore yields once and the
            // second one takes over — and the D-Bus call has already sent an immediate frame, so that
            // delay is never what the user waits for.
            let mut ours: Option<u64> = None;
            // What the strip was showing when the keeper took over, so its own colour is preserved
            // underneath the lit edge rather than blanked. Read once per takeover, not per frame: this
            // device's HTTP server stalls for seconds at a time and the keeper ticks at 1.4 Hz.
            let mut backdrop: Option<[u8; 3]> = None;
            loop {
                tokio::time::sleep(EVERY).await;
                if wled.keylight().is_dark() {
                    ours = None;
                    backdrop = None; // forget it, so the next takeover reads the colour afresh
                    continue;
                }
                let now = wled.frames_sent();
                if ours != Some(now) {
                    // Somebody else has sent since our last frame. They carry the keyboard light
                    // through `send_frame`, so there is nothing to do but note where the counter is.
                    ours = Some(now);
                    continue;
                }
                let n = wled.led_count().await;
                // Read the strip's own colour on the first frame of a takeover. `None` — an unanswered
                // device, which happens routinely here — falls back to black, which is the previous
                // behaviour and still shows the keyboard light.
                if backdrop.is_none() {
                    backdrop = wled.primary_colour().await;
                    if let Some(c) = backdrop {
                        tracing::debug!(colour = ?c, "keeping the strip's own colour under the keyboard light");
                    }
                }
                let fill = backdrop.unwrap_or([0, 0, 0]);
                match wled.set_pixels(&vec![fill; n]).await {
                    Ok(()) => ours = Some(wled.frames_sent()),
                    Err(e) => {
                        // Debug, not warn: a strip that is off for the night would otherwise write a
                        // line every 700 ms for hours.
                        tracing::debug!("the keyboard light's keeper frame did not go out: {e}");
                        ours = None;
                    }
                }
            }
        });
    }

    let voice_engine = voice::VoiceEngine::new(
        voice_script,
        light.clone(),
        esp.clone(),
        shared.media.clone(),
        profiles.clone(),
        conn.clone(),
    );

    // Wake listening. Off unless `~/.config/orbit/wake.json` says otherwise, so this supervisor
    // normally sits in its idle poll and never opens the microphone.
    //
    // Spawned here for the same reason the deskmedia watcher is: `Plugin::start` is never called by the
    // registry, so anything with a background task needs a line in main.
    // Keep a USB tunnel open while a phone is plugged in, so the cable is available as a route.
    //
    // Spawned unconditionally and cheap when idle: it checks whether `adb` exists first, and on a
    // machine without it the loop is two syscalls every ten seconds. The tunnel is a *developer*
    // convenience — it needs USB debugging — and the shipping form of a USB link is USB accessory mode.
    // See `transport::usb` and docs/ADB_SETUP.md.
    tokio::spawn(crate::transport::usb::supervise(protocol::PORT));

    let wake = voice::wake::Wake::new(wake_script);

    // Pay the model's first-inference cost now rather than on the user's first sentence — but **only
    // when voice is actually switched on**. See `Understander::warm`; a no-op when no model is
    // installed.
    //
    // Gated because it was not, and the cost was absurd: with the wake word disabled the daemon still
    // held **3.9 GB** across three sidecars for a feature nobody could use — 3.4 GB of it the language
    // model, 2 GB of that locked into RAM and therefore unreclaimable. On a 15 GB machine that is a
    // quarter of memory spent on a switched-off feature, and it is what the user meant by "stop any
    // running process that slows my system".
    //
    // Warming is an optimisation for a feature in use. `Understander::ensure` is lazy, so a text
    // command through D-Bus still works with the microphone off — it just pays the load on first use,
    // which is the right trade for something switched off.
    {
        let wanted = wake.echo_cancellation_wanted().await || wake.is_enabled().await;
        if wanted {
            voice_engine.warm_understanding();
        } else {
            tracing::info!(
                "voice is switched off, so the language model and speech sidecars are not being \
                 started; they load on demand if a command arrives"
            );
        }
    }


    // Streaming recognition, attached to the pump so it is fed the same bytes the wake detector sees.
    //
    // Started here rather than lazily on the first command: the Vosk model takes ~1.5 s to load, and
    // paying that inside the first utterance would waste exactly the delay this is here to remove. If
    // it cannot start, the pump simply never has a streamer to feed and every command goes the Whisper
    // route — the same behaviour as before it existed.
    {
        let streamer = voice::stream::Streamer::new(stream_script);
        let w = wake.clone();
        tokio::spawn(async move {
            // Two Vosk models are 305 MB, and they exist only to transcribe microphone audio. With the
            // microphone off there is nothing for them to read.
            if !w.is_enabled().await {
                tracing::debug!("voice is switched off; not starting the streaming recognisers");
                return;
            }
            match streamer.ensure().await {
                Ok(()) => w.attach_stream(streamer),
                Err(e) => tracing::warn!(
                    error = %e,
                    "streaming recognition is unavailable; commands will be transcribed after the fact"
                ),
            }
        });
    }

    // The playback reference, for echo cancellation.
    //
    // Attached unconditionally but only *captured* when the feature is on: a `pw-record` on the sink
    // monitor is cheap, but it is not free, and an always-on recording of everything the machine plays
    // is not something to start on somebody's behalf when nothing will read it. `cancel_echo` defaults
    // to false in `~/.config/orbit/wake.json`.
    {
        let reference = voice::reference::Reference::new();
        let w = wake.clone();
        tokio::spawn(async move {
            if !w.echo_cancellation_wanted().await {
                tracing::debug!("echo cancellation is off; not capturing the playback reference");
                return;
            }
            match reference.start().await {
                Ok(()) => w.attach_reference(reference),
                Err(e) => tracing::warn!(
                    error = %e,
                    "cannot capture what the laptop is playing; echo cancellation is unavailable"
                ),
            }
        });
    }
    {
        let w = wake.clone();
        let ve = voice_engine.clone();
        tokio::spawn(async move {
            let handle = w.clone();
            voice::wake::supervise(w, move |word| {
                let ve = ve.clone();
                let wk = handle.clone();
                async move {
                    ve.woken(&word, &wk).await;
                }
            })
            .await;
        });
    }

    // The automation API is built here, after the voice engine and the wake listener, because it now
    // carries a voice panel and needs both. It was constructed earlier and moved: the HTTP surface
    // starting a few hundred milliseconds later costs nothing, where an `OnceLock` attached after the
    // fact would be a second way for a field to be missing.
    let api = automation::Api::new(
        shared.clone(),
        plugins.clone(),
        light.clone(),
        esp.clone(),
        profiles.clone(),
        proximity.clone(),
        ambient_engine.clone(),
        voice_engine.clone(),
        wake.clone(),
        peers.clone(),
    );
    api.spawn_http();
    tracing::info!(
        port = automation::HTTP_PORT,
        token_file = %protocol::state_dir().join("api_token").display(),
        "automation API on loopback; mutating routes need the X-Orbit-Token header"
    );

    let _conn = connection::Builder::session()?
        .name(DBUS_NAME)?
        .serve_at(
            DBUS_PATH,
            Daemon {
                manifest,
                plugins,
                tls_id,
                sessions,
                shared,
                light,
                esp,
                profiles,
                proximity,
                api,
                stream_mgr: streams.clone(),
                screenguard: screenguard.clone(),
                peer_secret: peer_secret.clone(),
                voice: voice_engine.clone(),
                wake: wake.clone(),
                ambient: ambient_engine.clone(),
                desktop: desktop_notify.clone(),
                phone: phone_control.clone(),
                input: input_handle,
                conn: conn.clone(),
                device_id,
                peers,
                peer_addrs,
            },
        )?
        .build()
        .await?;

    tracing::info!(name = DBUS_NAME, path = DBUS_PATH, "D-Bus surface ready");

    // Wait for shutdown. systemd sends SIGTERM; Ctrl-C for interactive runs.
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => tracing::info!("SIGINT, shutting down"),
        _ = sigterm.recv()          => tracing::info!("SIGTERM, shutting down"),
    }
    Ok(())
}

/// Open a fetched photo, or the folder holding it, from a notification button.
///
/// Uses the desktop's own handler rather than picking a viewer: whatever opens a JPEG for this user is the
/// right answer, and hard-coding one would be wrong on any machine but this one.
///
/// A photo that has not been fetched yet has nothing to open, and says so instead of failing silently —
/// that ambiguity is exactly what made the feature feel broken.
async fn open_photo(
    photos: &std::sync::Arc<plugin::photos::PhotosPlugin>,
    id: &str,
    folder: bool,
) {
    let Ok(id) = id.parse::<i64>() else {
        tracing::warn!(%id, "unparseable photo id from a notification action");
        return;
    };
    let Some(path) = photos.local_path_of(id) else {
        tracing::warn!(id, "that photo has not been saved to this laptop yet");
        return;
    };
    let target = if folder {
        std::path::Path::new(&path)
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or(path.clone())
    } else {
        path.clone()
    };
    match tokio::process::Command::new("xdg-open")
        .arg(&target)
        // Detached from our stdio: xdg-open hands off to a viewer that may outlive this call, and
        // inheriting the daemon's pipes would keep them open for as long as it runs.
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(_) => tracing::info!(%target, "opened from a notification"),
        Err(e) => tracing::warn!(%target, "could not open: {e}"),
    }
}
