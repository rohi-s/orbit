//! Which Orbit actions the phone offers to Samsung Routines.
//!
//! ## What this is for
//!
//! Samsung's Modes and Routines has an action called *"Open an app or do an app action"*, and the
//! "app action" half is simply the app's published Android shortcuts. So an Orbit action published as
//! a shortcut becomes selectable inside a routine — no Samsung SDK, no partner status, no permission.
//! Adobe Scan's "New Scan" gets there by exactly this route.
//!
//! (The SDK route was investigated first and is closed: `routine-plugin-sdk` is not in Samsung's
//! public catalogue and its `ACCESS_ROUTINES` permission is `signature|privileged`. The public answer
//! was visible on the phone's own screen the whole time.)
//!
//! ## Why the laptop holds the list at all
//!
//! The user's requirement was that the choice be changeable *"without reinstalling the applicaiotn"*.
//! Static shortcuts live in the APK's XML and can only change by reinstalling; **dynamic** shortcuts
//! are published at runtime. So this plugin stores the chosen ids, pushes them to the phone, and the
//! phone republishes — Routines sees the new list immediately, and the APK is installed once.
//!
//! ## What this plugin deliberately does not know
//!
//! The **catalogue** — which actions exist — lives on the phone and arrives in its `state` message.
//! That is the right way round: only the installed app knows which actions its own build can perform,
//! and a copy kept here would drift the first time either side shipped without the other. This side
//! stores a list of ids and nothing more.
//!
//! The limit is the phone's too (`maxShortcutsPerActivity`, 15 on this device). It is reported rather
//! than assumed, so a different phone does not silently lose the tail of the list.

use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::transport::CONTROL_PLANE;
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;

/// One action the phone says it can perform. Mirrored from its `state` message, never invented here.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CatalogueEntry {
    pub id: String,
    pub label: String,
    /// True when the action goes through the daemon rather than straight to an ESP — so a routine
    /// firing while this laptop is asleep will do nothing. Shown when choosing, because that is
    /// exactly the case a routine is most likely to fire in.
    #[serde(default)]
    pub needs_laptop: bool,
}

#[derive(Default)]
struct State {
    /// What the phone last told us it can do.
    catalogue: Vec<CatalogueEntry>,
    /// What the phone last told us it is actually publishing, in order.
    published: Vec<String>,
    /// The phone's own ceiling. 0 until it has said.
    max: usize,
    /// Whether the phone has ever answered. Distinguishes "no shortcuts" from "never asked".
    seen: bool,
}

pub struct ShortcutsPlugin {
    state: RwLock<State>,
    peers: std::sync::Arc<Sessions>,
}

impl ShortcutsPlugin {
    pub fn new(peers: std::sync::Arc<Sessions>) -> Self {
        Self { state: RwLock::new(State::default()), peers }
    }

    async fn send_body(&self, body: serde_json::Value) -> bool {
        let sessions = self.peers.list().await;
        let Some(s) = sessions.first() else { return false };
        s.send(Packet::Plugin { plugin: "shortcuts".into(), body }).await
    }

    /// Ask the phone for its catalogue and current list.
    ///
    /// Called when a session opens, so Barycentre has something to draw before the user asks. The
    /// phone answers with `state`; nothing here waits for it.
    pub async fn request(&self) -> bool {
        self.send_body(serde_json::json!({ "op": "get" })).await
    }

    /// Publish exactly these ids, in this order.
    ///
    /// Order is preserved all the way to the picker, so the list is also the ordering — the only
    /// control there is over how they appear in Routines.
    ///
    /// Returns an error the UI can show rather than a bool: "the phone is not connected" and "the
    /// phone refused" need different words, and a silent false would leave a picker that looks saved
    /// and is not.
    pub async fn publish(&self, ids: Vec<String>) -> Result<(), String> {
        if self.send_body(serde_json::json!({ "op": "set", "ids": ids })).await {
            Ok(())
        } else {
            Err("the phone is not connected, so the shortcut list was not sent".into())
        }
    }

    /// Take the phone's `state` message.
    pub fn on_state(&self, body: &serde_json::Value) {
        let mut s = self.state.write().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = body.get("catalogue").and_then(|v| v.as_array()) {
            s.catalogue = c
                .iter()
                .filter_map(|e| serde_json::from_value::<CatalogueEntry>(e.clone()).ok())
                .collect();
        }
        if let Some(p) = body.get("published").and_then(|v| v.as_array()) {
            s.published = p
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
        }
        if let Some(m) = body.get("max").and_then(|v| v.as_u64()) {
            s.max = m as usize;
        }
        s.seen = true;
        tracing::info!(
            catalogue = s.catalogue.len(),
            published = s.published.len(),
            max = s.max,
            "the phone reported its shortcut list"
        );
    }

    pub fn snapshot_value(&self) -> serde_json::Value {
        let s = self.state.read().unwrap_or_else(|e| e.into_inner());
        serde_json::json!({
            // `seen` rather than an empty list meaning "none": a phone that has never answered and a
            // phone publishing nothing need different words in the UI, and only one of them is a
            // problem.
            "seen": s.seen,
            "max": s.max,
            "catalogue": s.catalogue,
            "published": s.published,
        })
    }
}

#[async_trait::async_trait]
impl Plugin for ShortcutsPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "shortcuts",
            display_name: "Phone shortcuts",
            description: "Which Orbit actions the phone offers to Samsung Routines and to the \
                          launcher's long-press menu. Chosen here, published there — changing the \
                          list never needs the app reinstalling.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // A few hundred bytes when the list changes, nothing otherwise. There is no polling: the
        // phone reports once at connect and again whenever it republishes.
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 400,
            laptop_rss_bytes: 0,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Nothing on this laptop can make this unavailable — the feature lives on the phone, and the
        // laptop only chooses. Reporting Ready here and letting the UI say "no phone has answered" is
        // more honest than calling the plugin degraded because a device is asleep.
        PluginState::Ready
    }

    async fn snapshot(&self) -> serde_json::Value {
        self.snapshot_value()
    }

    /// The phone reporting what it can do and what it is publishing.
    ///
    /// One op only. Anything else is ignored rather than answered — the phone is the authority here
    /// and this side has nothing to tell it that it did not ask for.
    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        if body.get("op").and_then(|v| v.as_str()) == Some("state") {
            self.on_state(&body);
        }
    }
}
