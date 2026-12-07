//! Phone battery, reported by the companion app.
//!
//! Contrast with `battery.rs`, which reads the laptop's own sysfs. This one holds
//! whatever the phone last told us, and reports `null` until it has actually said
//! something — §4.2's rule that a deliberate null beats a plausible guess applies to
//! the UI as much as to the performance matrix.

use std::sync::RwLock;

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::transport::CONTROL_PLANE;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct PhoneBattery {
    pub capacity_pct: Option<i64>,
    pub charging: Option<bool>,
    pub temperature_c: Option<f64>,
    /// Unix seconds of the last report, so the UI can tell stale from absent.
    pub updated_at: Option<u64>,
}

#[derive(Default)]
pub struct PhoneBatteryPlugin {
    last: RwLock<PhoneBattery>,
}

#[async_trait::async_trait]
impl Plugin for PhoneBatteryPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "battery-phone",
            display_name: "Phone battery",
            description: "Charge level and state reported by the companion app.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Measured shape, not a guess: one small JSON packet per report. The app sends
        // on change plus a 5-minute heartbeat, so worst case is ~12 packets/hour of
        // roughly 150 bytes including TLS framing.
        PluginCost {
            idle_bytes_per_hour: 1_800,
            active_bytes_per_hour: 1_800,
            laptop_rss_bytes: 0,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            // Reported by the app itself once it measures its own BatteryStats delta;
            // null until then rather than invented.
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Nothing local is required — it becomes useful when a phone connects, and the
        // UI already distinguishes "no data yet" from "unavailable".
        PluginState::Ready
    }

    async fn snapshot(&self) -> serde_json::Value {
        let v = self.last.read().ok().map(|g| g.clone()).unwrap_or_default();
        serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let next = PhoneBattery {
            capacity_pct: body.get("capacity_pct").and_then(|v| v.as_i64()),
            charging: body.get("charging").and_then(|v| v.as_bool()),
            temperature_c: body.get("temperature_c").and_then(|v| v.as_f64()),
            updated_at: Some(now),
        };
        tracing::info!(
            device = %device_id,
            pct = ?next.capacity_pct,
            charging = ?next.charging,
            "phone battery"
        );
        if let Ok(mut g) = self.last.write() {
            *g = next;
        }
    }
}
