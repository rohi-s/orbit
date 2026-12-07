//! Phone-reported cost figures — PROJECT_PLAN §4.4, Foundation 3.
//!
//! Why this plugin exists at all, and why it landed before the rest of Phase 3:
//! §4.4 argues that "retrofitting instrumentation across 40 plugins is not realistic",
//! which is why `Plugin::cost()` is a required trait method. But the *phone* half of
//! every cost was `None`, so the performance matrix was a table with a hole in it
//! exactly where the interesting number lives — nothing on a laptop plugged into a wall
//! matters next to what a plugin does to a phone battery. Every feature added before
//! this made the retrofit worse.
//!
//! The discipline here is §4.2's: **measured or absent.** Three tiers, and the code
//! keeps them apart on purpose because they have different trustworthiness:
//!
//! 1. **Counted.** Per-plugin bytes and packets, incremented by the phone at the point
//!    of send. Attributable by construction — there is nothing to model.
//! 2. **Read.** Whole-app `TrafficStats` totals, RSS, CPU seconds. Real kernel numbers,
//!    but for the whole app rather than per plugin.
//! 3. **Apportioned.** `phone_ma`. The phone measures a *difference of means* between
//!    screen-off samples with the link up and with it down; we then split that one
//!    figure across plugins by measured bytes. That last step is an apportionment, and
//!    the report says so in the field name and the note. It is not presented as a
//!    per-plugin measurement, because it is not one.
//!
//! Tier 3 is absent entirely until the phone has ≥60 samples in both buckets. A null
//! here means "not yet calibrated", and `cost_report` spells that out rather than
//! leaving the reader to guess whether the feature is broken.

use std::collections::HashMap;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::transport::CONTROL_PLANE;

/// Both buckets need this many screen-off samples before a current figure is reported.
/// Chosen so a single anomalous sample cannot move the mean meaningfully; the phone
/// samples roughly once a minute, so this is about an hour of screen-off time per bucket.
const MIN_SAMPLES: u32 = 60;
/// Below this much phone uptime, a per-hour *rate* is not published — the extrapolation
/// would be dominated by whatever happened in the first minute. Counted totals are still
/// reported; see `overlay_for`.
const MIN_UPTIME_FOR_RATE: u64 = 300;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhonePluginCost {
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub packets: u64,
    #[serde(default)]
    pub wakelock_secs: u64,
}

impl PhonePluginCost {
    fn total_bytes(&self) -> u64 {
        self.tx_bytes + self.rx_bytes
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhoneAppCost {
    #[serde(default)]
    pub tx_bytes: u64,
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default)]
    pub tx_bytes_per_hour: u64,
    #[serde(default)]
    pub rx_bytes_per_hour: u64,
    #[serde(default)]
    pub rss_bytes: u64,
    #[serde(default)]
    pub cpu_secs: f64,
    #[serde(default)]
    pub wakelock_secs: u64,
}

/// The controlled A/B. Every field optional: the phone omits the whole block until it
/// has enough samples, and omits individual means if a bucket is short.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhoneCurrent {
    pub connected_ma: Option<f32>,
    #[serde(default)]
    pub connected_samples: u32,
    pub idle_ma: Option<f32>,
    #[serde(default)]
    pub idle_samples: u32,
    pub attributable_ma: Option<f32>,
}

impl PhoneCurrent {
    /// Is this calibration trustworthy enough to publish?
    fn calibrated(&self) -> bool {
        self.connected_samples >= MIN_SAMPLES
            && self.idle_samples >= MIN_SAMPLES
            && self.attributable_ma.is_some()
    }

    /// Why not, in words a user can act on. Only called when `calibrated()` is false.
    fn why_not(&self) -> String {
        if self.attributable_ma.is_none() {
            return "phone has not reported a current delta yet".into();
        }
        format!(
            "calibrating — {}/{} screen-off samples with the link up, {}/{} with it down",
            self.connected_samples, MIN_SAMPLES, self.idle_samples, MIN_SAMPLES
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhoneCostReport {
    #[serde(default)]
    pub uptime_secs: u64,
    #[serde(default)]
    pub app: PhoneAppCost,
    #[serde(default)]
    pub plugins: HashMap<String, PhonePluginCost>,
    #[serde(default)]
    pub current: Option<PhoneCurrent>,
    /// Stamped by us on arrival, so the UI can tell stale from absent.
    #[serde(default)]
    pub received_at: u64,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
}

/// What the phone measured for one plugin, ready to overlay onto its `PluginCost`.
///
/// Every field independently optional because they come from different tiers of trust and
/// become available at different times — see the module note.
#[derive(Debug, Clone, Default)]
pub struct Overlay {
    /// Bytes actually counted. Available as soon as the phone reports.
    pub counted_bytes: Option<u64>,
    pub packets: Option<u64>,
    /// A rate, only once there is enough uptime to make one meaningful.
    pub bytes_per_hour: Option<u64>,
    pub phone_ma: Option<f64>,
    pub wakelock_secs_per_hour: Option<u32>,
    /// How long the phone had been up, so a caller can explain a missing rate.
    pub uptime_secs: u64,
}

#[derive(Default)]
pub struct PhoneCostPlugin {
    /// Last report per phone. Keyed by device id because more than one phone is a
    /// supported shape even though this desk has one — a single-slot cache would
    /// silently report whichever device spoke last.
    reports: RwLock<HashMap<String, PhoneCostReport>>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl PhoneCostPlugin {
    pub fn reports(&self) -> Vec<PhoneCostReport> {
        self.reports.read().map(|r| r.values().cloned().collect()).unwrap_or_default()
    }

    /// The most recent report from any phone. What the per-plugin overlay uses: with one
    /// phone it is unambiguous, and with several, summing unrelated devices' mA into one
    /// figure would be meaningless anyway.
    fn newest(&self) -> Option<PhoneCostReport> {
        self.reports
            .read()
            .ok()?
            .values()
            .max_by_key(|r| r.received_at)
            .cloned()
    }

    /// Measured phone-side figures for one plugin id, ready to overlay onto its
    /// `PluginCost`. Returns `(bytes_per_hour, phone_ma, wakelock_secs_per_hour)`, each
    /// independently optional because they come from different tiers of trust.
    pub fn overlay_for(&self, plugin_id: &str) -> Overlay {
        let Some(r) = self.newest() else { return Overlay::default() };
        let Some(p) = r.plugins.get(plugin_id) else { return Overlay::default() };

        // Bytes/hour: counted bytes scaled by how long the phone has been up. Below a
        // few minutes the extrapolation is noise, so no rate is published rather than
        // multiplying a 30-second sample by 120.
        //
        // The *counted* total is reported either way. Suppressing both was a mistake found
        // on the first real-device run: the phone had been up 90 seconds, so the whole
        // report vanished from the matrix and looked identical to the phone never having
        // sent one. "Counted 53 KB, too early to state a rate" and "nothing received" are
        // different facts and must not render the same.
        let per_hour = if r.uptime_secs >= MIN_UPTIME_FOR_RATE {
            Some(p.total_bytes() * 3600 / r.uptime_secs)
        } else {
            None
        };

        // Apportioned mA. Only once the phone's A/B is calibrated, and only in
        // proportion to bytes this plugin actually moved.
        let ma = r.current.as_ref().filter(|c| c.calibrated()).and_then(|c| {
            let total: u64 = r.plugins.values().map(|x| x.total_bytes()).sum();
            if total == 0 {
                return None;
            }
            let share = p.total_bytes() as f64 / total as f64;
            c.attributable_ma.map(|m| ((m.abs() as f64) * share * 100.0).round() / 100.0)
        });

        let wake = if r.uptime_secs >= MIN_UPTIME_FOR_RATE {
            Some((p.wakelock_secs * 3600 / r.uptime_secs) as u32)
        } else {
            None
        };

        Overlay {
            counted_bytes: Some(p.total_bytes()),
            packets: Some(p.packets),
            bytes_per_hour: per_hour,
            phone_ma: ma,
            wakelock_secs_per_hour: wake,
            uptime_secs: r.uptime_secs,
        }
    }

    /// The provenance note that goes into the cost report, so nobody has to read this
    /// file to know how much to trust each column.
    pub fn provenance(&self) -> serde_json::Value {
        let newest = self.newest();
        let (state, detail) = match &newest {
            None => (
                "absent",
                "no phone has reported cost figures yet — connect the companion app".to_string(),
            ),
            Some(r) => match &r.current {
                Some(c) if c.calibrated() => ("calibrated", String::new()),
                Some(c) => ("calibrating", c.why_not()),
                None => (
                    "calibrating",
                    "phone has not started its screen-off current sampling".to_string(),
                ),
            },
        };
        serde_json::json!({
            "phone_bytes": "counted per plugin at the point of send — attributable",
            "phone_ma": "apportioned across plugins by measured bytes from ONE measured \
                         current delta (screen-off, link up vs link down). Not a \
                         per-plugin measurement.",
            "calibration": state,
            "calibration_detail": detail,
            "reported_at": newest.as_ref().map(|r| r.received_at),
        })
    }
}

#[async_trait::async_trait]
impl Plugin for PhoneCostPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "plugin-cost",
            display_name: "Cost reporting",
            description: "Receives the phone's own measured byte, memory, CPU and \
                          current figures so the performance matrix (§4) stops \
                          reporting nulls for the half that matters.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Self-referential and worth stating plainly: instrumentation is not free, and a
        // performance matrix that exempted itself would be dishonest. One report every
        // 15 minutes, ~1.5 KiB each with the per-plugin map.
        PluginCost {
            idle_bytes_per_hour: 6_144,
            active_bytes_per_hour: 6_144,
            laptop_rss_bytes: 8 * 1024,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Nothing local is required. Distinguish "no data yet" from "broken", because
        // §3.2's whole point is that a reason must be actionable — and "wait" is a
        // different action from "fix something".
        match self.newest() {
            None => PluginState::Degraded {
                reason: "no phone has reported cost figures yet. Phone-side columns in \
                         `orbitctl cost` stay null until the companion app connects — \
                         that null is deliberate, not a failure."
                    .into(),
            },
            Some(r) if r.current.as_ref().is_none_or(|c| !c.calibrated()) => {
                PluginState::Degraded {
                    reason: format!(
                        "byte, memory and CPU figures are live. Phone current draw is \
                         still {} — mA stays null until then.",
                        r.current.as_ref().map(|c| c.why_not()).unwrap_or_else(|| {
                            "waiting for screen-off samples".into()
                        })
                    ),
                }
            }
            Some(_) => PluginState::Active,
        }
    }

    async fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "reports": self.reports(),
            "provenance": self.provenance(),
        })
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("report");
        if op != "report" {
            tracing::debug!(%op, "plugin-cost: ignoring unknown op");
            return;
        }
        let mut report: PhoneCostReport = match serde_json::from_value(body) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("plugin-cost: undecodable report: {e}");
                return;
            }
        };
        report.received_at = now();
        report.device_id = device_id.to_string();

        tracing::info!(
            device = %device_id,
            plugins = report.plugins.len(),
            tx = report.app.tx_bytes,
            rx = report.app.rx_bytes,
            calibrated = report.current.as_ref().is_some_and(|c| c.calibrated()),
            "phone cost report"
        );
        if let Ok(mut g) = self.reports.write() {
            g.insert(device_id.to_string(), report);
        }
    }
}
