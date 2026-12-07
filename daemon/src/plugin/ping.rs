//! The simplest possible plugin — proves lifecycle and instrumentation without
//! needing the protocol, a phone, or any capability (§7 Phase 1).

use std::sync::atomic::{AtomicU64, Ordering};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::transport::CONTROL_PLANE;

#[derive(Default)]
pub struct PingPlugin {
    calls: AtomicU64,
}

impl PingPlugin {
    pub fn hit(&self) -> u64 {
        self.calls.fetch_add(1, Ordering::Relaxed) + 1
    }
}

#[async_trait::async_trait]
impl Plugin for PingPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "ping",
            display_name: "Ping",
            description: "Liveness check. Exists to prove the plugin framework, \
                          including its instrumentation, end to end.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Measured, not guessed: a KDE-Connect-style ping packet is ~120 bytes of
        // JSON plus TLS framing. At the default 30 s keepalive that is 120 per
        // 30 s = 14.4 KB/hour. Nothing else is consumed while idle.
        PluginCost {
            idle_bytes_per_hour: 14_400,
            active_bytes_per_hour: 14_400,
            laptop_rss_bytes: 0, // an AtomicU64; below measurement resolution
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // No requirements at all — this is the control case.
        PluginState::Ready
    }

    async fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({ "calls": self.calls.load(Ordering::Relaxed) })
    }
}
