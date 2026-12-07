//! The laptop's Do Not Disturb, seen and set from the phone.
//!
//! Asked for on 2026-09-28: *"the dnd mode activation, especially of laptop controlled from phone. this
//! lets me control from my phone that if i wanna hide notifications showing on my laptop."* The laptop
//! already had the switch — the extension's quick-settings tile (`extension/lib/quicksettings.js`) — but
//! nothing on the phone could see it or change it.
//!
//! ## It is GNOME's switch, not an Orbit one
//!
//! GNOME's Do Not Disturb is `org.gnome.desktop.notifications show-banners`, inverted; there is no "dnd"
//! key anywhere, and the calendar popover's own switch writes exactly this. So this plugin reads and
//! writes that key and nothing else. Every notification source on the laptop — Orbit's mirrored phone
//! notifications included — honours it, the extension's tile and GNOME's popover stay in step with the
//! phone for free, and there is no second "quiet" state that could disagree with the one GNOME shows.
//! Notifications still arrive and are still listed in the tray; only the banners stop.
//!
//! ## Absolute, never a toggle
//!
//! The phone sends `{"op":"set","quiet":true|false}` and never "flip it". The project's rule for relays
//! applies with the same force here: a UI that draws a known state must ask for a state, because a toggle
//! sent twice — a retry, a double tap, a packet replayed on reconnect — lands on the opposite of what the
//! person asked for, and the screen would show the wrong one with confidence.
//!
//! ## Pushed on change, from GNOME's own signal
//!
//! `gsettings monitor` prints a line whenever the key changes, from any source — the phone, the tile,
//! the calendar popover, or `gsettings set` in a terminal — and each line becomes a push. Nothing polls.
//! If the monitor cannot run, the phone still gets the state on every `get`, which it sends whenever
//! the link comes up.

use std::sync::Arc;

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;

const SCHEMA: &str = "org.gnome.desktop.notifications";
const KEY: &str = "show-banners";

pub struct DndPlugin {
    peers: Arc<Sessions>,
}

impl DndPlugin {
    pub fn new(peers: Arc<Sessions>) -> Self {
        Self { peers }
    }

    /// Is the laptop quiet right now? `None` when GNOME could not be asked.
    async fn quiet() -> Option<bool> {
        let out = tokio::process::Command::new("gsettings")
            .args(["get", SCHEMA, KEY])
            .output()
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_banners(&String::from_utf8_lossy(&out.stdout)).map(|banners| !banners)
    }

    async fn set_quiet(quiet: bool) -> Result<(), String> {
        let out = tokio::process::Command::new("gsettings")
            .args(["set", SCHEMA, KEY, if quiet { "false" } else { "true" }])
            .output()
            .await
            .map_err(|e| format!("could not run gsettings: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    /// Tell every connected phone what the switch says now.
    pub async fn push(&self) {
        let body = match Self::quiet().await {
            Some(q) => serde_json::json!({ "op": "state", "quiet": q }),
            // Said as an absence, not as "off": a phone that drew this as "notifications showing" would
            // be claiming a fact nobody measured.
            None => serde_json::json!({ "op": "state", "quiet": null,
                                        "error": "GNOME did not answer for show-banners" }),
        };
        self.peers
            .broadcast(crate::protocol::Packet::Plugin { plugin: "dnd".into(), body })
            .await;
    }

    /// Follow GNOME's own change signal and push on every change. Restarted if it ever exits.
    ///
    /// Called from `main.rs`, because the registry never calls `Plugin::start` — the same reason
    /// `deskmedia`'s watcher is launched there.
    pub fn spawn_watcher(self: Arc<Self>) {
        tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            loop {
                let child = tokio::process::Command::new("gsettings")
                    .args(["monitor", SCHEMA, KEY])
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .spawn();
                match child {
                    Ok(mut child) => {
                        if let Some(stdout) = child.stdout.take() {
                            let mut lines = tokio::io::BufReader::new(stdout).lines();
                            while let Ok(Some(line)) = lines.next_line().await {
                                let quiet = parse_banners(&line).map(|b| !b);
                                tracing::info!(?quiet, "laptop Do Not Disturb changed");
                                self.push().await;
                            }
                        }
                        let _ = child.wait().await;
                        tracing::debug!("gsettings monitor exited; restarting it");
                    }
                    Err(e) => tracing::warn!("cannot watch Do Not Disturb (gsettings monitor): {e}"),
                }
                // Not a tight loop if gsettings is missing or the session bus is gone.
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        });
    }
}

/// `true`/`false` out of `gsettings get` (`true`) or a `gsettings monitor` line (`show-banners: true`).
fn parse_banners(s: &str) -> Option<bool> {
    let v = s.rsplit(':').next().unwrap_or(s).trim();
    match v {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

#[async_trait::async_trait]
impl Plugin for DndPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "dnd",
            display_name: "Laptop Do Not Disturb",
            description: "GNOME's Do Not Disturb (show-banners), shown on and set from the phone.",
            link_requirement: None,
            requires: &["gsettings and the org.gnome.desktop.notifications schema"],
        }
    }

    async fn cost(&self) -> PluginCost {
        // One idle `gsettings monitor` process blocked on D-Bus, and a packet of a few bytes per change.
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
        match Self::quiet().await {
            Some(_) => PluginState::Ready,
            None => PluginState::Unavailable {
                reason: format!("`gsettings get {SCHEMA} {KEY}` did not answer — is this a GNOME session?"),
            },
        }
    }

    async fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({ "quiet": Self::quiet().await })
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()) {
            Some("get") => self.push().await,
            Some("set") => {
                let Some(quiet) = body.get("quiet").and_then(|v| v.as_bool()) else {
                    // No state, no action. A `set` without one is exactly the toggle this refuses.
                    tracing::warn!(device = device_id, "dnd set without a boolean `quiet`; ignored");
                    self.push().await;
                    return;
                };
                match Self::set_quiet(quiet).await {
                    Ok(()) => tracing::info!(device = device_id, quiet, "Do Not Disturb set from the phone"),
                    Err(e) => tracing::warn!(device = device_id, quiet, "could not set Do Not Disturb: {e}"),
                }
                // Pushed here as well as by the monitor: if the monitor is not running, this is the
                // only way the phone learns whether the write took.
                self.push().await;
            }
            other => tracing::debug!(?other, "dnd: unknown op"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_banners;

    #[test]
    fn parses_get_output() {
        assert_eq!(parse_banners("true\n"), Some(true));
        assert_eq!(parse_banners("false"), Some(false));
    }

    #[test]
    fn parses_monitor_lines() {
        assert_eq!(parse_banners("show-banners: false"), Some(false));
        assert_eq!(parse_banners("show-banners: true\n"), Some(true));
    }

    #[test]
    fn refuses_anything_else() {
        assert_eq!(parse_banners(""), None);
        assert_eq!(parse_banners("uint32 5"), None);
    }
}
