//! The laptop's own sound, played on the phone — the control half of the `audio-out` stream.
//!
//! ## Why there is a plugin at all, when the stream does the work
//!
//! The bulk plane is **always dialled by the phone** (`protocol::bulk`), for every kind, including
//! the ones where the laptop is the producer. That is not an accident of implementation: the phone
//! is the side that moves between networks and the side whose address changes, so one listener on
//! the laptop and one dialler on the phone is the arrangement that needs no second listener and no
//! hole punching. `mirror-out` works the same way — the four-message handshake in
//! [`crate::plugin::screenmirror`] ends with "now open a bulk stream", and the phone opens it.
//!
//! So "start playing my laptop's audio on my phone" cannot be done by the laptop alone. It is a
//! request sent over the control session, and this plugin is what sends it and what the phone
//! answers to. Three messages, and none of them carries audio:
//!
//! ```text
//!   laptop --> start { stream: "audio-out", sample_rate, channels }
//!   phone  --> playing | stopped { reason }
//!   laptop --> stop                                   (from `orbitctl audio-out off`)
//! ```
//!
//! ## No passphrase here, unlike screen mirroring
//!
//! Deliberate, and the asymmetry is the point. A screen shows documents, messages and passwords, so
//! `screenguard` makes the *captured* side hold a secret and decide. This sends the laptop's audio
//! to a phone that is already TLS-paired with it and physically in the room — the same phone whose
//! notifications and clipboard already flow over this link. The thing worth protecting against here
//! is the feature running when nobody meant it to, which is what `orbitctl audio-out status`, the
//! `orbitctl streams` line and the phone's own ongoing notification are for.
//!
//! ## What it costs while nothing is playing
//!
//! Almost nothing, and that is a measured property rather than a design intention. `parec` on an
//! idle sink monitor delivers digital silence at the full 1.536 Mbps rather than going quiet
//! (measured: 2.94 s of zeros in 3.02 s of wall time), so `bulk::pump_pcm_to_frames` drops
//! bit-exactly silent frames after `bulk::SILENCE_HOLD` and sends a keep-alive instead. Leaving the
//! feature on therefore costs the keep-alive — four bytes every three seconds — until the laptop
//! actually makes a sound.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::bulk::StreamKind;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::PHONE_SPEAKER;

/// The format asked for, which is the one contract both ends already speak.
///
/// 48 kHz because it is PipeWire's rate here and Android's mixer rate on this device, so nothing
/// resamples at either end; stereo because the laptop's sink is stereo and downmixing would be a
/// decision made in the wrong place. The phone may of course refuse — `audio_format` in
/// `crate::stream` is the authority — and then says so in its `stopped` reason.
const RATE: u32 = 48_000;
const CHANNELS: u32 = 2;

pub struct DeskAudioPlugin {
    peers: Arc<Sessions>,
    /// So `stop` ends the capture here rather than only asking the phone to stop listening, and so
    /// `start` can see whether the other audio direction is holding the loop open.
    ///
    /// Same reasoning as `screenmirror`'s: a stop that depends on a message reaching a phone with a
    /// flaky link is not a stop, and what holds `parec` open is this side.
    streams: Arc<crate::stream::Manager>,
    /// Has the phone been asked to play? Not the same as "audio is flowing" — the phone may not have
    /// answered yet, may have refused, or may have gone away since. `snapshot` reports both.
    wanted: AtomicBool,
    /// The phone's last word on it, verbatim, because "the phone said no and here is why" is the
    /// only thing that explains a stream that never appeared.
    last_word: tokio::sync::RwLock<Option<String>>,
    /// The phone's last progress report, and when it arrived.
    ///
    /// This is the only end-to-end health signal there is, and it exists because of a failure in the
    /// neighbouring feature that this design would otherwise have repeated exactly: the webcam
    /// stream reported `pipeline=running` with a climbing byte count for weeks while nothing came
    /// out the far end, because both of those numbers describe what *this* machine did. Bytes into a
    /// socket are not sound out of a speaker. So the phone counts what it handed to its own mixer
    /// and measures how far behind it is, and says so every ten seconds while audio is flowing.
    phone: tokio::sync::RwLock<Option<(serde_json::Value, std::time::Instant)>>,
    starts: AtomicU64,
    refusals: AtomicU64,
}

impl DeskAudioPlugin {
    pub fn new(peers: Arc<Sessions>, streams: Arc<crate::stream::Manager>) -> Self {
        Self {
            peers,
            streams,
            wanted: AtomicBool::new(false),
            last_word: tokio::sync::RwLock::new(None),
            phone: tokio::sync::RwLock::new(None),
            starts: AtomicU64::new(0),
            refusals: AtomicU64::new(0),
        }
    }

    async fn send(&self, device_id: &str, body: serde_json::Value) -> bool {
        self.peers
            .send_to(device_id, Packet::Plugin { plugin: "deskaudio".into(), body })
            .await
    }

    /// Is a stream of this kind registered right now?
    async fn live(&self, kind: StreamKind) -> bool {
        self.streams.status().await.iter().any(|s| s.kind == kind.label())
    }

    /// Ask the phone to start playing this laptop's audio.
    ///
    /// Returns once the request is sent, not once sound comes out: the phone still has to dial the
    /// bulk plane, and `orbitctl streams` is where that becomes visible.
    pub async fn start(&self) -> Result<String, String> {
        // Refused here as well as in `stream::Manager::handle_bulk`, and the duplication is the
        // point. The refusal in the manager is a log line the phone experiences as a closed socket;
        // this one is a sentence in front of the person who typed the command, before anything is
        // asked of the phone at all.
        if self.live(StreamKind::AudioIn).await {
            return Err(
                "`audio-in` is running — the phone's audio is playing on this laptop. Running both \
                 directions at once is an audio feedback loop: this laptop would capture the sound \
                 it is playing and send it back. Stop it with `orbitctl stop-stream audio-in`."
                    .into(),
            );
        }
        if !crate::stream::on_path("parec") {
            return Err(
                "`parec` is not on PATH, so this laptop's output cannot be captured. It ships with \
                 pulseaudio-utils."
                    .into(),
            );
        }
        let Some(device) = self.peers.any_device_id().await else {
            return Err("no phone is connected".into());
        };
        let already = self.live(StreamKind::AudioOut).await;
        if !self
            .send(
                &device,
                serde_json::json!({
                    "op": "start",
                    "stream": "audio-out",
                    "sample_rate": RATE,
                    "channels": CHANNELS,
                }),
            )
            .await
        {
            return Err("could not reach the phone".into());
        }
        self.wanted.store(true, Ordering::Relaxed);
        self.starts.fetch_add(1, Ordering::Relaxed);
        // Cleared, so the previous stream's last report cannot be read as this one's confirmation.
        // Its `age_secs` would eventually give it away, but only to someone who thought to look.
        *self.phone.write().await = None;
        Ok(match already {
            true => "already playing; the phone was asked again anyway".into(),
            false => format!("asked the phone to play this laptop's audio at {RATE} Hz x{CHANNELS}"),
        })
    }

    /// Stop it, at both ends.
    ///
    /// The local stream is stopped first and unconditionally, for the reason `screenmirror::stop`
    /// gives at length: what holds `parec` open and keeps charging the wire is this side, and a
    /// message to a phone that never receives it must not be the only thing that ends it.
    pub async fn stop(&self) -> bool {
        self.wanted.store(false, Ordering::Relaxed);
        let stopped = self.streams.stop(StreamKind::AudioOut).await;
        if let Some(device) = self.peers.any_device_id().await {
            self.send(&device, serde_json::json!({"op": "stop"})).await;
        }
        stopped
    }

    pub async fn snapshot_value(&self) -> serde_json::Value {
        let live = self.live(StreamKind::AudioOut).await;
        // Aged here rather than sent as a timestamp: the two clocks are not synchronised, and "12
        // seconds ago" is both truthful and the thing a reader actually wants to know.
        let phone_report = self.phone.read().await.as_ref().map(|(v, at)| {
            let mut v = v.clone();
            if let Some(o) = v.as_object_mut() {
                o.insert("age_secs".into(), serde_json::json!(at.elapsed().as_secs()));
            }
            v
        });
        serde_json::json!({
            "phone_report": phone_report,
            "requested": self.wanted.load(Ordering::Relaxed),
            "streaming": live,
            "phone_said": self.last_word.read().await.clone(),
            "starts": self.starts.load(Ordering::Relaxed),
            "refusals": self.refusals.load(Ordering::Relaxed),
            "format": format!("{RATE} Hz x{CHANNELS}, 16-bit little-endian PCM, uncompressed"),
            "why_uncompressed": "latency. Opus or AAC would save ~1.4 Mbps of a link measured at \
                                 158 Mbps over USB tethering, and pay for it in codec delay plus a \
                                 decoder on the phone — and delay is the only part of this a \
                                 listener notices.",
            "silence": "digitally silent frames are counted and then not sent, so leaving this on \
                        costs a 4-byte keep-alive every 3s until the laptop actually plays \
                        something. `orbitctl streams` shows the silent-frame count.",
            "exclusive_with": "audio-in. Both at once is a feedback loop with no attenuation.",
        })
    }

    async fn handle(&self, device_id: &str, body: serde_json::Value) {
        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("");
        match op {
            // Every ten seconds while sound is actually being written to the phone's mixer. Not
            // logged per report — that would be six lines a minute saying nothing changed — but kept
            // so `orbitctl streams` and `audio-out status` can answer "is the far end really
            // playing this" with the far end's own numbers.
            "progress" => {
                *self.phone.write().await = Some((
                    serde_json::json!({
                        "frames_played": body.get("frames_played").and_then(|v| v.as_u64()),
                        "frames_dropped": body.get("frames_dropped").and_then(|v| v.as_u64()),
                        "delay_ms": body.get("delay_ms").and_then(|v| v.as_f64()),
                    }),
                    std::time::Instant::now(),
                ));
            }
            "playing" => {
                tracing::info!(from = %device_id, "the phone is playing this laptop's audio");
                *self.last_word.write().await = Some("playing".into());
            }
            // The phone stopped, for its own reasons: audio focus lost to a call, the user tapped
            // its notification, the link dropped. Recorded rather than acted on — the capture here
            // ends by itself when the socket closes, and re-asking automatically would fight
            // whatever took the focus.
            "stopped" => {
                let reason = body
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("no reason given");
                tracing::info!(from = %device_id, %reason, "the phone stopped playing");
                *self.last_word.write().await = Some(format!("stopped: {reason}"));
                self.wanted.store(false, Ordering::Relaxed);
            }
            "failed" => {
                let reason = body
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("no reason given");
                tracing::warn!(from = %device_id, %reason, "the phone could not play the audio");
                *self.last_word.write().await = Some(format!("failed: {reason}"));
                self.refusals.fetch_add(1, Ordering::Relaxed);
                self.wanted.store(false, Ordering::Relaxed);
            }
            // ── the phone asking, rather than answering ──────────────────────────────────────
            //
            // Everything above is a *report*: this plugin was built laptop-initiated, because the
            // laptop is the side that owns the sound. That left the feature reachable only from
            // `AudioOutStart` and `orbitctl audio-out on`, both laptop-side — the wrong side for
            // something whose user is by definition not at the laptop.
            //
            // Named `request`/`release` and deliberately NOT `start`/`stop`: those are the *outbound*
            // names this plugin already sends to the phone, and reusing them inbound would make a
            // packet's meaning depend on which way it was travelling.
            "request" => {
                match self.start().await {
                    Ok(msg) => tracing::info!(from = %device_id, %msg, "the phone asked for this laptop's audio"),
                    Err(e) => {
                        tracing::warn!(from = %device_id, error = %e, "could not start audio for the phone");
                        self.send(device_id, serde_json::json!({"op": "failed", "reason": e})).await;
                    }
                }
            }
            "release" => {
                let stopped = self.stop().await;
                tracing::info!(from = %device_id, stopped, "the phone released this laptop's audio");
            }
            other => tracing::debug!("deskaudio: ignoring op '{other}'"),
        }
    }
}

#[async_trait::async_trait]
impl Plugin for DeskAudioPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "deskaudio",
            display_name: "Laptop audio on the phone",
            description: "Plays this laptop's output on the phone, so the phone is a speaker for it. \
                          Uncompressed PCM, because the delay a codec costs is the only thing a \
                          listener would notice.",
            link_requirement: Some(&PHONE_SPEAKER),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        PluginCost {
            // Not zero and not the streaming figure: while nothing is playing this is the
            // keep-alive alone — 4 bytes plus a 4-byte header every 3 s, both directions of the TCP
            // ack included, so ~10 KB/hour. Rounded up rather than computed to the byte.
            idle_bytes_per_hour: 16 * 1024,
            // 48000 x 2 channels x 2 bytes = 192,000 B/s while something is actually playing.
            active_bytes_per_hour: 192_000 * 3600,
            // Measured, not guessed: see `docs/archive/TASKS.md`. This is `parec`'s own RSS while capturing,
            // which is what this plugin's cost really is — the daemon side is one pump.
            laptop_rss_bytes: 9_600 * 1024,
            laptop_cpu_pct: 1.0,
            // A stream that ends because the lid closed is correct behaviour. Holding suspend open
            // would turn "I forgot to turn it off" into a flat battery.
            inhibits_suspend: false,
            // `None`, honestly. The phone's cost here is an `AudioTrack` plus a continuous socket
            // read, and neither has been measured on this device yet.
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        if !crate::stream::on_path("parec") {
            return PluginState::Unavailable {
                reason: "`parec` is not on PATH, so this laptop's output cannot be captured. It \
                         ships with pulseaudio-utils, which PipeWire installs alongside itself."
                    .into(),
            };
        }
        if self.live(StreamKind::AudioIn).await {
            return PluginState::Degraded {
                reason: "`audio-in` is running, and the two audio directions cannot both run: \
                         together they are a feedback loop. Stop it first."
                    .into(),
            };
        }
        PluginState::Ready
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        self.handle(device_id, body).await;
    }

    async fn snapshot(&self) -> serde_json::Value {
        self.snapshot_value().await
    }
}
