//! Remote input from a paired device — the peer-facing half of T23.
//!
//! The mechanism lives in `stream::input`; this is the plugin that lets the phone reach it.
//!
//! Kept as a plugin rather than folded into the mirroring stream on purpose. Input and video are
//! separate concerns with different requirements: §2.3 gates them on *different* link thresholds
//! — `VIRTUAL_INPUT` needs RTT under 50 ms and jitter under 10 ms, where `MIRRORING` tolerates
//! 150 ms and 30 ms — because a laggy picture is watchable and a laggy pointer is unusable. A
//! link can legitimately pass one and fail the other, and modelling them as one feature would
//! make that impossible to report.
//!
//! Input also has to work *without* video, for a phone-as-trackpad case where the laptop screen
//! is the one being looked at.

use std::sync::Arc;

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::stream::input::VirtualInput;
use crate::transport::VIRTUAL_INPUT;

/// Shared with the D-Bus surface, which is what creates and destroys the session, and with the
/// stream manager, which rebinds it as captures come and go. Defined next to the session itself so
/// there is one name for it; re-exported here because this is where callers look for it.
pub type InputHandle = crate::stream::input::Handle;

pub struct InputPlugin {
    handle: InputHandle,
    /// Counters, so the performance matrix has something measured rather than declared.
    events: std::sync::atomic::AtomicU64,
    refused: std::sync::atomic::AtomicU64,
}

impl InputPlugin {
    pub fn new(handle: InputHandle) -> Self {
        Self {
            handle,
            events: std::sync::atomic::AtomicU64::new(0),
            refused: std::sync::atomic::AtomicU64::new(0),
        }
    }

    async fn session(&self) -> Option<Arc<VirtualInput>> {
        self.handle.read().await.clone()
    }
}

#[async_trait::async_trait]
impl Plugin for InputPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "input",
            display_name: "Remote input",
            description: "Keyboard, pointer and touch injected into the compositor via Mutter \
                          RemoteDesktop. Off by default — this is remote control of the \
                          desktop, not a data feature.",
            // Gated on the input thresholds, not the mirroring ones: a laggy pointer is
            // unusable at latencies a video stream tolerates fine (§2.3).
            link_requirement: Some(&VIRTUAL_INPUT),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Idle is genuinely zero: entirely event-driven, nothing is polled. The active figure is
        // shape rather than measurement — a pointer event is ~120 bytes of JSON and a phone
        // dragging continuously produces at most the panel's 60 Hz.
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 120 * 60 * 3600,
            laptop_rss_bytes: 4 * 1024,
            laptop_cpu_pct: 0.0,
            // Injecting input does not itself hold the machine awake — but a person using it
            // certainly intends the machine to stay awake, which is a policy question for the
            // profiles engine rather than a fact about this plugin.
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
        // The byte figures above are shape, not measurement. The *event* counters are real and
        // surface through `snapshot()` — deliberately not folded in here, because §4.2 wants the
        // difference between a measured number and a declared one to stay visible.
    }

    /// Written as early returns rather than a `match` with guards because the liveness check is a
    /// D-Bus round trip, and `await` is not allowed in a match guard.
    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        let Some(s) = self.session().await else { return PluginState::Disabled };
        if !s.is_enabled() {
            return PluginState::Disabled;
        }
        // Asked, not assumed, for the reason `stream::input::status` gives: a session the compositor
        // has reaped went on reporting Active for ever, while every event from the phone failed.
        if let Err(why) = s.liveness().await {
            return PluginState::Degraded {
                reason: format!(
                    "the compositor has destroyed the input session ({why}) — blanking or locking \
                     the screen does that. The next event from the phone reopens it, so there is \
                     nothing to turn off and on."
                ),
            };
        }
        if !s.has_absolute() {
            return PluginState::Degraded {
                reason: "relative pointer, buttons, scroll and keys work. Absolute positioning \
                         and touch need a screencast-associated session — re-enable with \
                         `orbitctl input on virtual` or `orbitctl input on eDP-1`."
                    .into(),
            };
        }
        PluginState::Active
    }

    async fn snapshot(&self) -> serde_json::Value {
        use std::sync::atomic::Ordering::Relaxed;
        let base = match self.session().await {
            Some(s) => s.status().await,
            None => serde_json::json!({"enabled": false, "session": "not opened"}),
        };
        let mut v = base;
        if let Some(o) = v.as_object_mut() {
            o.insert("events_applied".into(), serde_json::json!(self.events.load(Relaxed)));
            o.insert("events_refused".into(), serde_json::json!(self.refused.load(Relaxed)));
        }
        v
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(session) = self.session().await else {
            // Counted, not logged per event: a phone with input UI open will send a stream of
            // these, and one log line each would bury everything else.
            self.refused.fetch_add(1, Relaxed);
            return;
        };

        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("");
        let f = |k: &str| body.get(k).and_then(|v| v.as_f64());
        let u = |k: &str| body.get(k).and_then(|v| v.as_u64());
        let i = |k: &str| body.get(k).and_then(|v| v.as_i64());
        let b = |k: &str| body.get(k).and_then(|v| v.as_bool()).unwrap_or(false);

        let result: Result<(), String> = match op {
            "key" => match u("keysym") {
                Some(ks) => session.key_sym(ks as u32, b("pressed")).await,
                None => Err("key needs a keysym".into()),
            },
            "text" => match body.get("text").and_then(|v| v.as_str()) {
                // Bounded. A peer sending a megabyte of text would otherwise hold the input
                // session for hours at the deliberate inter-character pacing.
                Some(t) if t.chars().count() <= 4096 => session.type_text(t).await.map(|_| ()),
                Some(_) => Err("text longer than 4096 characters is refused".into()),
                None => Err("text op needs a text field".into()),
            },
            "pointer" => {
                let mode = body.get("mode").and_then(|v| v.as_str()).unwrap_or("relative");
                match mode {
                    "absolute" => match (f("x"), f("y")) {
                        (Some(x), Some(y)) => session.pointer_absolute(x, y).await,
                        _ => Err("absolute pointer needs x and y".into()),
                    },
                    _ => session
                        .pointer_relative(f("dx").unwrap_or(0.0), f("dy").unwrap_or(0.0))
                        .await,
                }
            }
            "button" => match i("button") {
                Some(btn) => session.button(btn as i32, b("pressed")).await,
                None => Err("button needs a button code".into()),
            },
            "scroll" => session
                .scroll(u("axis").unwrap_or(0) as u32, i("steps").unwrap_or(0) as i32)
                .await,
            "touch" => {
                let slot = u("slot").unwrap_or(0) as u32;
                match body.get("action").and_then(|v| v.as_str()).unwrap_or("") {
                    "down" => match (f("x"), f("y")) {
                        (Some(x), Some(y)) => session.touch_down(slot, x, y).await,
                        _ => Err("touch down needs x and y".into()),
                    },
                    "motion" => match (f("x"), f("y")) {
                        (Some(x), Some(y)) => session.touch_motion(slot, x, y).await,
                        _ => Err("touch motion needs x and y".into()),
                    },
                    "up" => session.touch_up(slot).await,
                    other => Err(format!("unknown touch action {other:?}")),
                }
            }
            other => Err(format!("unknown input op {other:?}")),
        };

        match result {
            Ok(()) => {
                self.events.fetch_add(1, Relaxed);
            }
            Err(reason) => {
                let n = self.refused.fetch_add(1, Relaxed);
                // Rate-limited logging for the same reason as above.
                if n % 100 == 0 {
                    tracing::warn!(device = %device_id, refused = n + 1, "input refused: {reason}");
                }
            }
        }
    }
}

