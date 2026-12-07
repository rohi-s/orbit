//! Laptop battery plugin.
//!
//! Deliberately the *laptop* battery, not the phone's: it reads real data from
//! sysfs today, so the framework is provable end to end before the protocol exists.
//! The phone-side counterpart lands with the protocol and reports through the same
//! `PluginCost` contract.

use std::sync::Arc;

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::protocol::session::Sessions;
use crate::capability::LaptopManifest;

const SUPPLY: &str = "/sys/class/power_supply";

pub struct LaptopBatteryPlugin {
    /// The link, so the reading can actually leave this machine.
    ///
    /// It could not, before. The module note said the phone-side counterpart "lands with the protocol",
    /// and the protocol landed — but this plugin was never given a way to speak on it, so it read sysfs
    /// faithfully and told nobody. The phone had no way to know the laptop's charge at all, which is why
    /// the app's status card could only ever show the phone's own battery back to it.
    peers: Option<Arc<Sessions>>,
}

impl Default for LaptopBatteryPlugin {
    fn default() -> Self {
        Self { peers: None }
    }
}

impl LaptopBatteryPlugin {
    /// Find the first real battery. Machines have several power_supply entries
    /// (AC adapters, HID device batteries) and only some are the system battery.
    async fn battery_dir() -> Option<String> {
        let mut rd = tokio::fs::read_dir(SUPPLY).await.ok()?;
        while let Ok(Some(e)) = rd.next_entry().await {
            let p = e.path();
            let t = tokio::fs::read_to_string(p.join("type")).await.unwrap_or_default();
            if t.trim() == "Battery" {
                // Skip peripheral batteries (mice, keyboards) — they have a scope.
                let scope = tokio::fs::read_to_string(p.join("scope")).await.unwrap_or_default();
                if scope.trim().eq_ignore_ascii_case("Device") {
                    continue;
                }
                return Some(p.to_string_lossy().into_owned());
            }
        }
        None
    }

    pub fn new(peers: Arc<Sessions>) -> Self {
        Self { peers: Some(peers) }
    }

    /// Push the current reading to the phone.
    ///
    /// Sent as its own op rather than folded into the identity handshake, because charge changes and an
    /// identity does not — and a value that only arrives on connect would be stale for as long as the
    /// session lasts, which on a good link is hours.
    pub async fn push(&self) {
        let Some(peers) = &self.peers else { return };
        let body = self.snapshot().await;
        peers
            .broadcast(crate::protocol::Packet::Plugin {
                plugin: "battery-laptop".into(),
                body: serde_json::json!({ "op": "state", "battery": body }),
            })
            .await;
    }

    async fn read_num(dir: &str, f: &str) -> Option<i64> {
        tokio::fs::read_to_string(format!("{dir}/{f}"))
            .await
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

#[async_trait::async_trait]
impl Plugin for LaptopBatteryPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "battery-laptop",
            display_name: "Laptop battery",
            description: "Laptop charge level and state, read from sysfs. The phone \
                          counterpart arrives with the protocol.",
            link_requirement: None, // purely local
            requires: &["/sys/class/power_supply with a system battery"],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Local sysfs reads on a 60 s timer: no network at all, and four small
        // file reads per minute is below the resolution of cgroup CPU accounting.
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 0,
            laptop_rss_bytes: 0,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        match Self::battery_dir().await {
            Some(_) => PluginState::Ready,
            None => PluginState::Unavailable {
                reason: format!(
                    "no system battery found under {SUPPLY} — expected on a desktop, \
                     unexpected on a laptop"
                ),
            },
        }
    }

    /// Poll for a change and push it.
    ///
    /// Thirty seconds, and only on a *change*: a battery percentage moves a handful of times an hour, so
    /// a shorter interval would spend the phone's radio to re-send a number that has not moved. The
    /// comparison is on the rendered snapshot rather than the percentage alone, so plugging the charger
    /// in reaches the phone immediately even at the same percentage.
    async fn start(&self) -> anyhow::Result<()> {
        if self.peers.is_none() {
            return Ok(());
        }
        let me = LaptopBatteryPlugin { peers: self.peers.clone() };
        tokio::spawn(async move {
            let mut last: Option<serde_json::Value> = None;
            loop {
                let now = me.snapshot().await;
                if last.as_ref() != Some(&now) {
                    me.push().await;
                    last = Some(now);
                }
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
        });
        Ok(())
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        // One op, because there is nothing to set — a laptop's charge is a fact, not a setting.
        if body.get("op").and_then(|v| v.as_str()) == Some("get") {
            self.push().await;
        }
    }

    async fn snapshot(&self) -> serde_json::Value {
        let Some(dir) = Self::battery_dir().await else {
            return serde_json::json!({ "available": false });
        };
        let status = tokio::fs::read_to_string(format!("{dir}/status"))
            .await
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let capacity = Self::read_num(&dir, "capacity").await;
        // energy_* on some machines, charge_* on others — try both rather than
        // assuming, since this differs across firmware.
        let full = match Self::read_num(&dir, "energy_full").await {
            Some(v) => Some(v),
            None => Self::read_num(&dir, "charge_full").await,
        };
        let now = match Self::read_num(&dir, "energy_now").await {
            Some(v) => Some(v),
            None => Self::read_num(&dir, "charge_now").await,
        };
        let design = match Self::read_num(&dir, "energy_full_design").await {
            Some(v) => Some(v),
            None => Self::read_num(&dir, "charge_full_design").await,
        };
        // Health = how much of the design capacity survives.
        let health_pct = match (full, design) {
            (Some(f), Some(d)) if d > 0 => Some((f as f64 / d as f64) * 100.0),
            _ => None,
        };
        serde_json::json!({
            "available": true,
            "path": dir,
            "status": status,
            "capacity_pct": capacity,
            "energy_now": now,
            "energy_full": full,
            "energy_full_design": design,
            "health_pct": health_pct,
        })
    }
}
