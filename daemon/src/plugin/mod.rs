//! Plugin framework with mandatory instrumentation — PROJECT_PLAN §4.4.
//!
//! The design constraint that shapes this module: **"a plugin that cannot report
//! its cost is a bug."** Retrofitting instrumentation across 40 plugins is not
//! realistic, so `cost()` is a required trait method rather than an optional hook.
//! You cannot write a plugin here without declaring what it consumes.
//!
//! The second constraint from §3.2: a plugin declares its requirements, and if they
//! are unmet it is reported as unavailable **with the reason**, never silently
//! skipped.

pub mod battery;
pub mod battery_phone;
pub mod call;
pub mod clipboard;
pub mod filetransfer;
pub mod input;
pub mod media;
pub mod notification;
pub mod commands;
pub mod deskaudio;
pub mod deskmedia;
pub mod dnd;
pub mod findme;
pub mod shortcuts;
pub mod hunt;
pub mod photos;
pub mod lights;
pub mod links;
pub mod notes;
pub mod otp;
pub mod screenmirror;
pub mod sms;
pub mod unlock;
pub mod phone_cost;
pub mod ping;
pub mod watch;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::transport::LinkRequirement;

/// Measured cost of one plugin. Every field is "as measured", not "as estimated" —
/// §4.2 is explicit that vendor or guessed numbers are worthless here.
///
/// Laptop-side figures come from the systemd unit's cgroup accounting, which is
/// already enabled (`CPUAccounting`/`MemoryAccounting` in orbit-daemon.service), so
/// they cost nothing to collect. Phone-side figures arrive over the protocol from
/// the companion app's own BatteryStats deltas.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginCost {
    /// Bytes/hour on the wire while idle — the number that actually drains a phone.
    pub idle_bytes_per_hour: u64,
    /// Bytes/hour while actively doing its job.
    pub active_bytes_per_hour: u64,
    /// Resident memory attributable to this plugin, laptop side.
    pub laptop_rss_bytes: u64,
    /// Rough CPU share, laptop side, as a percentage of one core.
    pub laptop_cpu_pct: f32,
    /// Does this plugin prevent the laptop from suspending while enabled?
    pub inhibits_suspend: bool,
    /// Phone drain in mA attributable to this plugin. `None` until the phone reports it —
    /// honest, rather than a plausible-looking guess.
    ///
    /// `f64` rather than `f32` purely for presentation: rounding an `f32` to two decimals
    /// still serialises as `0.2199999988079071`, and this is the one table whose entire
    /// point is being readable.
    pub phone_ma: Option<f64>,
    /// Wakelock time held per hour, phone side.
    pub phone_wakelock_secs_per_hour: Option<u32>,
}

/// Whether a plugin can run right now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PluginState {
    Ready,
    /// Enabled and doing work.
    Active,
    /// Works, but with a named limitation — §3.2's third state. Distinct from
    /// Unavailable: the feature IS usable, the user just needs to know what is missing.
    Degraded { reason: String },
    /// Cannot run, with a user-facing reason (§3.2).
    Unavailable { reason: String },
    Disabled,
}

/// Static identity and declared needs. Separated from the trait so the registry can
/// reason about a plugin without instantiating it.
#[derive(Debug, Clone)]
pub struct PluginInfo {
    /// Stable machine name, used in D-Bus and settings keys. Never change it.
    pub id: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    /// What this plugin needs from the link, if anything. `None` = works offline.
    pub link_requirement: Option<&'static LinkRequirement>,
    /// Laptop capabilities that must be present, by manifest field name, for the
    /// reason string. Checked by the plugin's own `probe()`.
    pub requires: &'static [&'static str],
}

/// Every plugin implements this. Note there is no default `cost()` — that is
/// deliberate (§4.4).
#[async_trait::async_trait]
pub trait Plugin: Send + Sync {
    fn info(&self) -> PluginInfo;

    /// Measured cost. Called by the performance matrix; must not be a guess.
    async fn cost(&self) -> PluginCost;

    /// Can this run given the current capability manifest? Returning
    /// `Unavailable` requires a reason a user can act on.
    async fn probe(&self, caps: &crate::capability::LaptopManifest) -> PluginState;

    /// Start doing work. Idempotent — the daemon may call it after a reconnect.
    async fn start(&self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn stop(&self) -> anyhow::Result<()> {
        Ok(())
    }

    /// A snapshot of whatever this plugin exposes, as JSON, for the UI.
    async fn snapshot(&self) -> serde_json::Value {
        serde_json::Value::Null
    }

    /// An inbound packet addressed to this plugin. Default ignores it, so a plugin
    /// that only reports outward needs no boilerplate.
    async fn on_packet(&self, _device_id: &str, _body: serde_json::Value) {}
}

/// One plugin's entry in the registry.
pub struct Entry {
    pub plugin: Arc<dyn Plugin>,
    pub state: PluginState,
}

/// The plugin instances the rest of the daemon needs to talk to directly.
///
/// Cloneable because every field is an `Arc` — cloning a `Shared` hands out more handles
/// to the *same* plugins, never copies of them.
#[derive(Clone)]
pub struct Shared {
    pub clipboard: Arc<clipboard::ClipboardPlugin>,
    pub phone_cost: Arc<phone_cost::PhoneCostPlugin>,
    pub media: Arc<media::MediaPlugin>,
    pub notification: Arc<notification::NotificationPlugin>,
    pub filetransfer: Arc<filetransfer::FileTransferPlugin>,
    pub input: Arc<input::InputPlugin>,
    pub watch: Arc<watch::WatchPlugin>,
    pub battery_laptop: Arc<battery::LaptopBatteryPlugin>,
    pub otp: Arc<otp::OtpPlugin>,
    pub sms: Arc<sms::SmsPlugin>,
    pub findme: Arc<findme::FindMePlugin>,
    pub shortcuts: Arc<shortcuts::ShortcutsPlugin>,
    pub hunt: Arc<hunt::HuntPlugin>,
    pub photos: Arc<photos::PhotosPlugin>,
    pub commands: Arc<commands::CommandsPlugin>,
    pub notes: Arc<notes::NotesPlugin>,
    pub links: Arc<links::LinksPlugin>,
    pub deskmedia: Arc<deskmedia::DeskMediaPlugin>,
    pub deskaudio: Arc<deskaudio::DeskAudioPlugin>,
    pub screenmirror: Arc<screenmirror::ScreenMirrorPlugin>,
    pub call: Arc<call::CallPlugin>,
    pub unlock: Arc<unlock::UnlockPlugin>,
}

/// Holds every plugin and their probed state.
pub struct Registry {
    pub(crate) entries: RwLock<HashMap<&'static str, Entry>>,
    /// Kept so `cost_report` can overlay the phone's measured figures onto each plugin.
    /// `Option` only because the registry exists briefly before `with_defaults` fills it.
    shared: RwLock<Option<Shared>>,
}

impl Registry {
    pub fn new() -> Self {
        Self { entries: RwLock::new(HashMap::new()), shared: RwLock::new(None) }
    }

    /// Register and immediately probe. Probing at registration means the daemon
    /// knows its own limitations before anything asks.
    pub async fn register(
        &self,
        plugin: Arc<dyn Plugin>,
        caps: &crate::capability::LaptopManifest,
    ) {
        let info = plugin.info();
        let state = plugin.probe(caps).await;
        match &state {
            PluginState::Unavailable { reason } => {
                warn!(plugin = info.id, "unavailable: {reason}")
            }
            PluginState::Degraded { reason } => {
                warn!(plugin = info.id, "degraded: {reason}")
            }
            _ => info!(plugin = info.id, ?state, "registered"),
        }
        self.entries.write().await.insert(info.id, Entry { plugin, state });
    }

    /// Build the default plugin set.
    ///
    /// Every plugin the D-Bus surface needs to reach directly is constructed by the
    /// caller and handed in through [`Shared`], then registered here. That indirection
    /// exists because there must be exactly **one** instance of each: an earlier version
    /// let the registry construct its own clipboard plugin while `main.rs` held another,
    /// and the two had separate histories — the extension pushed into one and the UI read
    /// the other, which looked exactly like the capture silently not working.
    pub async fn with_defaults(
        caps: &crate::capability::LaptopManifest,
        shared: Shared,
    ) -> Self {
        let r = Self::new();
        r.register(Arc::new(ping::PingPlugin::default()), caps).await;
        r.register(shared.battery_laptop.clone(), caps).await;
        r.register(Arc::new(battery_phone::PhoneBatteryPlugin::default()), caps).await;
        r.register(shared.clipboard.clone(), caps).await;
        r.register(shared.phone_cost.clone(), caps).await;
        r.register(shared.media.clone(), caps).await;
        r.register(shared.notification.clone(), caps).await;
        r.register(shared.filetransfer.clone(), caps).await;
        r.register(shared.input.clone(), caps).await;
        r.register(shared.otp.clone(), caps).await;
        r.register(shared.sms.clone(), caps).await;
        r.register(shared.findme.clone(), caps).await;
        r.register(shared.shortcuts.clone(), caps).await;
        r.register(shared.hunt.clone(), caps).await;
        r.register(shared.photos.clone(), caps).await;
        r.register(shared.commands.clone(), caps).await;
        r.register(shared.notes.clone(), caps).await;
        r.register(shared.links.clone(), caps).await;
        r.register(shared.deskmedia.clone(), caps).await;
        r.register(shared.deskaudio.clone(), caps).await;
        r.register(shared.screenmirror.clone(), caps).await;
        r.register(shared.call.clone(), caps).await;
        r.register(shared.unlock.clone(), caps).await;
        r.register(shared.watch.clone(), caps).await;
        // A second id for the same feature, because the phone's routing packets need somewhere to land
        // and the registry keys by exactly one id per plugin.
        r.register(
            Arc::new(call::CallAudioPlugin::new(shared.call.clone())),
            caps,
        )
        .await;
        *r.shared.write().await = Some(shared);
        r
    }

    /// Re-run every plugin's probe. Needed because availability is not static: the
    /// Shell extension can appear or vanish, a module can be loaded, a device can
    /// connect. A state probed once at startup goes quietly wrong.
    pub async fn reprobe(&self, caps: &crate::capability::LaptopManifest) {
        let ids: Vec<&'static str> = self.entries.read().await.keys().copied().collect();
        for id in ids {
            let plugin = {
                let e = self.entries.read().await;
                e.get(id).map(|x| x.plugin.clone())
            };
            let Some(plugin) = plugin else { continue };
            let state = plugin.probe(caps).await;
            if let Some(entry) = self.entries.write().await.get_mut(id) {
                entry.state = state;
            }
        }
    }

    /// `(id, display_name, state, reason)` for the UI.
    pub async fn list(&self) -> Vec<(String, String, String, String)> {
        let e = self.entries.read().await;
        let mut out: Vec<_> = e
            .values()
            .map(|entry| {
                let i = entry.plugin.info();
                let (s, reason) = match &entry.state {
                    PluginState::Ready => ("ready", String::new()),
                    PluginState::Active => ("active", String::new()),
                    PluginState::Disabled => ("disabled", String::new()),
                    PluginState::Degraded { reason } => ("degraded", reason.clone()),
                    PluginState::Unavailable { reason } => ("unavailable", reason.clone()),
                };
                (i.id.to_string(), i.display_name.to_string(), s.to_string(), reason)
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// The performance matrix (§4.3): every plugin's measured cost, plus totals.
    ///
    /// Three things happen here, and keeping them distinguishable is the point:
    ///
    /// 1. Each plugin's own declared cost, from `cost()`.
    /// 2. The phone's **measured** figures overlaid on top, where it has reported any.
    ///    An overlaid value replaces the declared one and is marked `"measured"`; a
    ///    declared one stays marked `"declared"`. §4.2 forbids presenting a guess as a
    ///    measurement, and the only way to honour that in a mixed table is to label every
    ///    cell with where it came from.
    /// 3. Real process-level laptop figures from `/proc/self`, which are measured, next to
    ///    the per-plugin laptop numbers, which are declared upper bounds. The gap between
    ///    the sum and the process total is worth being able to see rather than smoothing
    ///    over — it is how you find a plugin whose declaration has drifted from reality.
    pub async fn cost_report(&self) -> serde_json::Value {
        let phone = self.shared.read().await.as_ref().map(|s| s.phone_cost.clone());

        let e = self.entries.read().await;
        let mut per = serde_json::Map::new();
        let mut idle_total = 0u64;
        let mut rss_total = 0u64;
        let mut cpu_total = 0.0f32;
        let mut measured_phone_plugins = 0u32;

        for entry in e.values() {
            let info = entry.plugin.info();
            let mut c = entry.plugin.cost().await;

            // Overlay whatever the phone actually measured for this plugin.
            let mut phone_source = "unreported";
            let mut counted: Option<u64> = None;
            let mut packets: Option<u64> = None;
            if let Some(pc) = &phone {
                let o = pc.overlay_for(info.id);
                counted = o.counted_bytes;
                packets = o.packets;
                if let Some(b) = o.bytes_per_hour {
                    // The phone counted real bytes for this plugin; prefer them over our
                    // declared shape, which was only ever an estimate of the same thing.
                    c.idle_bytes_per_hour = b;
                    phone_source = "measured";
                    measured_phone_plugins += 1;
                } else if o.counted_bytes.is_some() {
                    // Counted, but too early to turn into a rate. Distinct from
                    // "unreported" on purpose — the declared figure is still what is shown,
                    // and the reader needs to know a real measurement exists but is not yet
                    // extrapolatable.
                    phone_source = "counted-no-rate";
                    measured_phone_plugins += 1;
                }
                if o.phone_ma.is_some() {
                    c.phone_ma = o.phone_ma;
                }
                if o.wakelock_secs_per_hour.is_some() {
                    c.phone_wakelock_secs_per_hour = o.wakelock_secs_per_hour;
                }
            }

            idle_total += c.idle_bytes_per_hour;
            rss_total += c.laptop_rss_bytes;
            cpu_total += c.laptop_cpu_pct;

            let mut v = serde_json::to_value(&c).unwrap_or(serde_json::Value::Null);
            if let Some(o) = v.as_object_mut() {
                o.insert("bytes_source".into(), serde_json::json!(phone_source));
                if let Some(b) = counted {
                    o.insert("phone_counted_bytes".into(), serde_json::json!(b));
                }
                if let Some(n) = packets {
                    o.insert("phone_packets".into(), serde_json::json!(n));
                }
                if phone_source == "counted-no-rate" {
                    o.insert(
                        "bytes_source_detail".into(),
                        serde_json::json!(
                            "the phone counted these bytes, but has not been up long enough \
                             for a per-hour rate to mean anything. idle_bytes_per_hour below \
                             is still the declared estimate."
                        ),
                    );
                }
                o.insert("laptop_source".into(), serde_json::json!("declared"));
                o.insert(
                    "phone_ma_source".into(),
                    serde_json::json!(if c.phone_ma.is_some() {
                        "apportioned from a measured current delta"
                    } else {
                        "not yet calibrated"
                    }),
                );
                o.insert("display_name".into(), serde_json::json!(info.display_name));
            }
            per.insert(info.id.to_string(), v);
        }

        let proc = measure_self();

        serde_json::json!({
            "plugins": per,
            "totals": {
                "idle_bytes_per_hour": idle_total,
                "idle_kb_per_hour": idle_total / 1024,
                "declared_laptop_rss_bytes": rss_total,
                "declared_laptop_cpu_pct": cpu_total,
                "plugins_with_phone_data": measured_phone_plugins,
            },
            // Measured, not declared. Named differently from the totals above so the two
            // can never be mistaken for each other in a UI.
            "process_measured": proc,
            "phone": phone.as_ref().map(|p| p.provenance()),
            "note": "`bytes_source: measured` means the phone counted those bytes at the \
                     point of send. `declared` laptop figures are per-plugin upper bounds; \
                     compare their sum against `process_measured` rather than trusting \
                     either alone. `phone_ma` is apportioned from ONE measured current \
                     delta and is null until the phone finishes calibrating."
        })
    }

    pub async fn snapshot_all(&self) -> serde_json::Value {
        let e = self.entries.read().await;
        let mut m = serde_json::Map::new();
        for entry in e.values() {
            m.insert(entry.plugin.info().id.to_string(), entry.plugin.snapshot().await);
        }
        serde_json::Value::Object(m)
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    /// Route an inbound plugin packet. Returns false if no such plugin is registered.
    pub async fn deliver(
        &self,
        plugin_id: &str,
        device_id: &str,
        body: serde_json::Value,
    ) -> bool {
        let entry = self.entries.read().await;
        let Some(e) = entry.get(plugin_id) else { return false };
        e.plugin.on_packet(device_id, body).await;
        true
    }
}

/// Measured figures for this process, from `/proc/self`.
///
/// Cheap enough to call on every cost report: two small reads of procfs, no allocation
/// worth worrying about. These are the *only* laptop numbers in the report that are
/// measured rather than declared, which is why they are reported under their own key.
///
/// The systemd unit also has `CPUAccounting`/`MemoryAccounting` enabled, so a cgroup read
/// would work too — procfs is used instead because it also works when the daemon is run
/// straight from `cargo run` during development, and a figure that only exists under
/// systemd is a figure nobody checks.
pub fn measure_self() -> serde_json::Value {
    let page = 4096u64; // getpagesize() on every platform this runs on

    // statm: size resident shared text lib data dt — all in pages.
    let (rss, vsize) = std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| {
            let mut it = s.split_whitespace();
            let size: u64 = it.next()?.parse().ok()?;
            let resident: u64 = it.next()?.parse().ok()?;
            Some((resident * page, size * page))
        })
        .unwrap_or((0, 0));

    // stat: field 14 utime, 15 stime, in clock ticks. The comm field can contain spaces
    // and parentheses, so split after the last ')' rather than by whitespace from the
    // start — the naive split is a classic way to read the wrong column.
    let (cpu_secs, threads) = std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            let rest = &s[s.rfind(')')? + 1..];
            let f: Vec<&str> = rest.split_whitespace().collect();
            // rest[0] is state, so utime is index 11 and stime 12 here.
            let utime: f64 = f.get(11)?.parse().ok()?;
            let stime: f64 = f.get(12)?.parse().ok()?;
            let threads: u64 = f.get(17).and_then(|t| t.parse().ok()).unwrap_or(0);
            Some(((utime + stime) / 100.0, threads))
        })
        .unwrap_or((0.0, 0));

    serde_json::json!({
        "rss_bytes": rss,
        "rss_mib": (rss as f64 / 1_048_576.0 * 10.0).round() / 10.0,
        "vsize_bytes": vsize,
        "cpu_secs": (cpu_secs * 100.0).round() / 100.0,
        "threads": threads,
        "source": "/proc/self/statm and /proc/self/stat — measured",
    })
}
