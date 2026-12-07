//! Media metadata and transport control — T6, PROJECT_PLAN §6.
//!
//! State flows phone → laptop, commands flow laptop → phone. On the phone this rides on
//! `MediaSessionManager`, which is gated behind the *notification listener* grant — the
//! same single permission unlocks both this and notification sync, which is why the two
//! land together.
//!
//! ## The one design decision that matters here
//!
//! Playback position is sent as a `(position_ms, position_at)` **pair**, not as a
//! position that gets refreshed. A progress bar needs to move ~30 times a second; a
//! phone that pushed its position that often would be sending ~100 KB/minute for a
//! moving line, which is the sort of thing §4 exists to catch. Instead the phone reports
//! position once per real change (play, pause, seek, track change) and the laptop
//! extrapolates: `now - position_at + position_ms`, clamped to the duration. Idle cost
//! for a moving progress bar is therefore genuinely zero.
//!
//! `extrapolated_position_ms` is computed here rather than in the Shell so `orbitctl`,
//! the automation API and the extension all agree — a second implementation in JS would
//! drift from this one the first time either changed.

use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaSession {
    pub key: String,
    #[serde(default)]
    pub package: String,
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub position_ms: Option<i64>,
    /// Unix ms at which `position_ms` was true. The other half of the pair; without it
    /// the position is a number with no meaning a second later.
    #[serde(default)]
    pub position_at: Option<i64>,
    #[serde(default)]
    pub playing: bool,
    #[serde(default)]
    pub can_seek: bool,
    #[serde(default)]
    pub volume: Option<i64>,
    #[serde(default)]
    pub volume_max: Option<i64>,
    /// Sent once per `key` change, never per update — see the module note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub art_png_b64: Option<String>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl MediaSession {
    /// Where the playhead is *now*, derived from the pair. `None` when the phone never
    /// told us a position — a missing progress bar is correct there, a zero is a lie.
    pub fn extrapolated_position_ms(&self) -> Option<i64> {
        let pos = self.position_ms?;
        if !self.playing {
            // Paused: the position is still exactly what was reported. Extrapolating
            // here is the classic bug that makes a paused track creep forward.
            return Some(pos);
        }
        let at = self.position_at?;
        let elapsed = (now_ms() - at).max(0);
        let p = pos + elapsed;
        Some(match self.duration_ms {
            Some(d) if d > 0 => p.min(d),
            _ => p,
        })
    }
}

/// What a phone last said about its own music output.
///
/// BACKLOG #62's other half: the laptop can now mute the phone, and a control that cannot read the
/// state back is a control that draws a guess. It rides along on the `state` packet the phone already
/// sends — no new traffic, and no new schedule.
///
/// Every field is an `Option` and every one of them is genuinely absent on an older phone build. A
/// missing mute flag must not render as "not muted", because that is a confident claim about
/// something we were never told; `orbitctl` prints "unknown" for it, which is the honest answer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhoneAudio {
    /// Is the phone's music stream muted? `AudioManager.isStreamMute(STREAM_MUSIC)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
    /// Where the music stream's level sits, as a step index out of `volume_max`.
    ///
    /// Android's stream volume genuinely *is* an integer index (15 steps on this phone), so it is
    /// carried as one rather than converted to a fraction here and back on the way out. The laptop's
    /// own level is a 0.0–1.0 fraction because PipeWire's is; the two units are not reconciled,
    /// because pretending a 15-step control is continuous is how a slider ends up unable to sit
    /// where it is put.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_max: Option<i64>,
    /// Why the last mute did not take, verbatim from the phone.
    ///
    /// Present because the one plausible failure is not a bug we can fix from here: Android may
    /// refuse a stream mute (`SecurityException`), and a mute button that does nothing with no
    /// reason is indistinguishable from a broken link. Cleared by the next successful state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Which device each session came from, so a command goes back to the right phone.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Tracked {
    device_id: String,
    session: MediaSession,
    updated_at: u64,
}

pub struct MediaPlugin {
    sessions: RwLock<Vec<Tracked>>,
    /// Needed to send commands. Held rather than passed per call because the D-Bus
    /// surface, the automation API and profiles will all issue commands, and threading a
    /// handle through every one of them buys nothing.
    peers: Arc<Sessions>,
    /// Art is cached by `key` on our side too. The phone promises to send it once per key
    /// change, so if we dropped it on every state update the art would vanish the moment
    /// the track's position changed.
    art: RwLock<std::collections::HashMap<String, String>>,
    /// Each phone's own music output, by device id. See [`PhoneAudio`].
    ///
    /// Keyed by device rather than held as one value, for the same reason the session store is:
    /// a second phone's answer must not overwrite this one's, and the mute has to be able to say
    /// *which* phone it silenced.
    phone_audio: RwLock<std::collections::HashMap<String, PhoneAudio>>,
}

impl MediaPlugin {
    pub fn new(peers: Arc<Sessions>) -> Self {
        Self {
            sessions: RwLock::new(Vec::new()),
            peers,
            art: RwLock::new(Default::default()),
            phone_audio: RwLock::new(Default::default()),
        }
    }

    /// Same data as `Plugin::snapshot`, without needing the trait in scope.
    pub async fn snapshot_json(&self) -> serde_json::Value {
        <Self as Plugin>::snapshot(self).await
    }

    pub fn list(&self) -> Vec<MediaSession> {
        self.sessions
            .read()
            .map(|s| s.iter().map(|t| t.session.clone()).collect())
            .unwrap_or_default()
    }

    /// The session a command should address when the caller did not name one: whatever is
    /// actually playing, falling back to the most recently updated. "Whatever is playing"
    /// is what a person means by "pause" when three apps hold a session.
    pub fn active_key(&self) -> Option<String> {
        let s = self.sessions.read().ok()?;
        s.iter()
            .find(|t| t.session.playing)
            .or_else(|| s.iter().max_by_key(|t| t.updated_at))
            .map(|t| t.session.key.clone())
    }

    fn device_for(&self, key: &str) -> Option<String> {
        self.sessions
            .read()
            .ok()?
            .iter()
            .find(|t| t.session.key == key)
            .map(|t| t.device_id.clone())
    }

    /// Issue a transport command. Returns a reason string on failure rather than a bare
    /// false — §3.2 applies to the automation API as much as to the UI.
    pub async fn command(
        &self,
        key: Option<&str>,
        action: &str,
        value: Option<i64>,
    ) -> Result<(), String> {
        const ACTIONS: &[&str] = &[
            "play", "pause", "toggle", "next", "previous", "stop", "seek", "volume",
        ];
        if !ACTIONS.contains(&action) {
            return Err(format!("unknown action '{action}'; expected one of {ACTIONS:?}"));
        }
        if matches!(action, "seek" | "volume") && value.is_none() {
            return Err(format!("action '{action}' needs a value"));
        }

        let key = match key.filter(|k| !k.is_empty()) {
            Some(k) => k.to_string(),
            None => self
                .active_key()
                .ok_or_else(|| "no media session is known — is anything playing?".to_string())?,
        };
        let device = self
            .device_for(&key)
            .ok_or_else(|| format!("no session '{key}'; it may have ended"))?;

        let mut body = serde_json::json!({"op": "command", "key": key, "action": action});
        if let Some(v) = value {
            body["value"] = serde_json::json!(v);
        }
        let sent = self
            .peers
            .send_to(&device, Packet::Plugin { plugin: "media".into(), body })
            .await;
        if sent {
            // Optimistically reflect a toggle locally so the UI does not sit still for a
            // round trip. The phone's next state packet is authoritative and will correct
            // this if the app refused.
            if let Ok(mut s) = self.sessions.write() {
                if let Some(t) = s.iter_mut().find(|t| t.session.key == key) {
                    match action {
                        "play" => t.session.playing = true,
                        "pause" | "stop" => t.session.playing = false,
                        "toggle" => {
                            // Freeze the playhead where it is now, or a pause would keep
                            // extrapolating from a stale timestamp.
                            let at_now = t.session.extrapolated_position_ms();
                            t.session.playing = !t.session.playing;
                            t.session.position_ms = at_now;
                            t.session.position_at = Some(now_ms());
                        }
                        "seek" => {
                            t.session.position_ms = value;
                            t.session.position_at = Some(now_ms());
                        }
                        _ => {}
                    }
                }
            }
            Ok(())
        } else {
            Err(format!("phone '{device}' is not connected"))
        }
    }

    /// What each connected phone last said about its own music output.
    pub fn audio(&self) -> std::collections::HashMap<String, PhoneAudio> {
        self.phone_audio.read().map(|m| m.clone()).unwrap_or_default()
    }

    /// The phone this laptop would address, and why.
    ///
    /// The phone that owns the *active* session first, because `audio-in` forwards one phone's
    /// playback and, with two paired, silencing the wrong one is worse than doing nothing. Falling
    /// back to whichever phone is connected keeps the common single-phone case working when nothing
    /// is playing — there is still a music stream to mute even with no media session on it.
    fn mute_target(&self) -> Option<String> {
        self.active_key().and_then(|k| self.device_for(&k))
    }

    /// Mute or unmute the phone's music stream, leaving its level alone.
    ///
    /// The mirror of [`crate::plugin::deskmedia::DeskMediaPlugin::set_master_mute`], and #62's
    /// phone→laptop half: when the phone is the *source* — its playback forwarded to this laptop as
    /// `audio-in`, or simply the phone sitting in the room playing music — this is the switch that
    /// stops the phone's own speaker without stopping what it is sending.
    ///
    /// Returns the device it addressed. "Sent" is not "applied": Android may refuse a stream mute,
    /// and the phone's next `state` packet is the authority — the same contract every other command
    /// on this plugin has. A refusal comes back in [`PhoneAudio::error`] rather than from here.
    pub async fn set_mute(&self, muted: bool) -> Result<String, String> {
        let device = match self.mute_target() {
            Some(d) => d,
            None => self
                .peers
                .any_device_id()
                .await
                .ok_or_else(|| "no phone is connected".to_string())?,
        };
        let sent = self
            .peers
            .send_to(
                &device,
                Packet::Plugin {
                    plugin: "media".into(),
                    body: crate::protocol::mute::request(muted),
                },
            )
            .await;
        if !sent {
            return Err(format!("phone '{device}' is not connected"));
        }
        // Reflected at once so a poller does not draw the old state for a round trip, exactly as
        // `command` does for a transport button. The phone's next state corrects it if Android said
        // no — and that is not hypothetical, which is why `error` exists.
        if let Ok(mut m) = self.phone_audio.write() {
            let e = m.entry(device.clone()).or_default();
            e.muted = Some(muted);
            e.error = None;
        }
        tracing::info!(device = %device, muted, "asked the phone to mute its music stream");
        Ok(device)
    }
}

#[async_trait::async_trait]
impl Plugin for MediaPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "media",
            display_name: "Media",
            description: "Now-playing metadata and transport control for the phone's \
                          media sessions. Needs the phone's notification-listener grant, \
                          which MediaSessionManager shares with notification sync.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Shape, measured rather than guessed: one ~400 byte state packet per real
        // change. Idle is zero because a moving progress bar is extrapolated, not polled
        // — see the module note. Album art is the only large payload and is once per
        // track, so it lands in `active`, not `idle`.
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 48_000,
            laptop_rss_bytes: 256 * 1024, // dominated by the cached art
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Nothing on the laptop is required. "No sessions" is not a failure — nothing is
        // playing — so this stays Ready rather than inventing a degraded reason for the
        // normal case.
        if self.list().is_empty() {
            PluginState::Ready
        } else {
            PluginState::Active
        }
    }

    async fn snapshot(&self) -> serde_json::Value {
        let list = self.list();
        let enriched: Vec<serde_json::Value> = list
            .iter()
            .map(|s| {
                let mut v = serde_json::to_value(s).unwrap_or(serde_json::Value::Null);
                if let Some(obj) = v.as_object_mut() {
                    obj.insert(
                        "extrapolated_position_ms".into(),
                        serde_json::json!(s.extrapolated_position_ms()),
                    );
                    // Hand the art back from our cache; the phone only sends it once.
                    if obj.get("art_png_b64").is_none() {
                        if let Some(a) =
                            self.art.read().ok().and_then(|m| m.get(&s.key).cloned())
                        {
                            obj.insert("art_png_b64".into(), serde_json::json!(a));
                        }
                    }
                }
                v
            })
            .collect();
        serde_json::json!({
            "sessions": enriched,
            "active_key": self.active_key(),
            // #62: the phone's own output, so a laptop-side mute control can draw the state it is
            // about to change rather than a guess.
            "phone_audio": self.audio(),
            "mute_target": self.mute_target(),
        })
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("state");
        if op != "state" {
            tracing::debug!(%op, "media: ignoring op meant for the phone");
            return;
        }
        let incoming: Vec<MediaSession> = match body.get("sessions") {
            Some(v) => serde_json::from_value(v.clone()).unwrap_or_default(),
            None => return,
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        // Cache any art that arrived, then strip it from what we store: keeping a copy in
        // both places would double the memory for no benefit on a laptop that swaps
        // (RECON RISK 7).
        let mut cleaned = Vec::with_capacity(incoming.len());
        for mut s in incoming {
            if let Some(a) = s.art_png_b64.take() {
                if let Ok(mut m) = self.art.write() {
                    m.insert(s.key.clone(), a);
                }
            }
            cleaned.push(s);
        }

        // Replace only this device's sessions. A second phone's sessions must survive
        // this one's update.
        if let Ok(mut store) = self.sessions.write() {
            store.retain(|t| t.device_id != device_id);
            for s in cleaned {
                store.push(Tracked {
                    device_id: device_id.to_string(),
                    session: s,
                    updated_at: now,
                });
            }
            // Drop cached art for keys that no longer exist, or the map grows for the
            // lifetime of the daemon.
            let live: std::collections::HashSet<String> =
                store.iter().map(|t| t.session.key.clone()).collect();
            if let Ok(mut m) = self.art.write() {
                m.retain(|k, _| live.contains(k));
            }
        }

        // The phone's own music output, riding along on the state packet. Absent fields stay absent:
        // see [`PhoneAudio`] for why a missing mute flag must not become `false`.
        if let Ok(mut m) = self.phone_audio.write() {
            let e = m.entry(device_id.to_string()).or_default();
            if let Some(v) = body.get("music_muted").and_then(|v| v.as_bool()) {
                e.muted = Some(v);
            }
            if let Some(v) = body.get("music_volume").and_then(|v| v.as_i64()) {
                e.volume = Some(v);
            }
            if let Some(v) = body.get("music_volume_max").and_then(|v| v.as_i64()) {
                e.volume_max = Some(v);
            }
            // Replaced rather than merged, and cleared by its absence: an error is about the last
            // attempt, so keeping an old one alive would report a failure that has since succeeded.
            e.error = body
                .get("music_mute_error")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            if let Some(err) = e.error.as_deref() {
                tracing::warn!(device = %device_id, "the phone could not mute its music: {err}");
            }
        }

        let playing = self.list().into_iter().find(|s| s.playing);
        match playing {
            Some(s) => tracing::info!(
                device = %device_id,
                title = ?s.title, artist = ?s.artist, app = %s.app_name,
                "media playing"
            ),
            None => tracing::debug!(device = %device_id, "media state, nothing playing"),
        }
    }
}
