//! Streaming: phone-as-webcam, and mirroring in both directions.
//!
//! Phase 5. The mechanisms were all de-risked in Phase 0 and re-verified here on 18 Aug 2026,
//! so what this module contains is integration rather than discovery:
//!
//! * `v4l2loopback` accepts frames on `/dev/video9` and a consumer reads them back — proven
//!   by writing an SMPTE pattern in and pulling a PNG out.
//! * `vah264lpenc` encodes 720×1600 at 64.5 fps and 1080p at 37.8 fps; `vah264dec` decodes at
//!   508 fps. Both endpoints clear 30 fps comfortably, which leaves the phone's Wi-Fi link as
//!   the only real constraint (RECON: ~13 Mbps at home against 4–8 Mbps needed).
//! * `RecordVirtual` negotiates 720×1600, provided `framerate` never appears in the caps.
//!
//! ## Shape
//!
//! One [`Manager`] owns every live stream. Video arrives on the **bulk plane**
//! (`protocol::bulk`) rather than the control session, and each stream is a `gst-launch-1.0`
//! child process fed through a pipe. A stream is therefore three things that can each fail
//! independently — a TLS connection, a child process, and a device — and [`Status`] reports
//! which one broke rather than a single boolean.
//!
//! ## Audio is here rather than in a module of its own
//!
//! Both audio directions (`StreamKind::AudioIn`, the phone's playback on this laptop, and
//! `StreamKind::AudioOut`, this laptop's output on the phone) are bulk streams attached to a child
//! process exactly like the video kinds, so they belong to the same manager and get the same
//! reporting, the same one-per-kind slot and the same `stop-stream` verb. Only two things about
//! audio are different, and both are visible below: it has **no geometry** (a sample rate and a
//! channel count instead), and its health cannot be read from the byte counter — playback capture
//! delivers full buffers of digital silence when there is nothing it is permitted to hear, and an
//! idle sink monitor does the same. That is what `bulk::AudioLevel` is for, and why [`Status`]
//! carries a level.
//!
//! Neither shares a slot with mirroring, so audio and screen can run at once — which is the normal
//! case, since `audio-in` and `mirror-in` both borrow the phone's single `MediaProjection`.
//!
//! ## The two audio directions do not run at once, and that is enforced here
//!
//! Together they are a feedback loop with no attenuation: `audio-in` plays the phone into this
//! laptop's default sink, `audio-out` captures that sink's monitor and sends it back, and Android's
//! playback capture is permitted to record this app's own output. `StreamKind::opposite_audio`
//! names the pair and `handle_bulk` refuses the second one, because there is no filter that makes
//! a unity-gain loop with a variable delay safe.
//!
//! Nothing else is mutually exclusive. `audio-out` alongside `mirror-out` is the useful
//! combination — the laptop's screen and its sound on the phone — and it costs 6 Mbps plus
//! 1.536 Mbps, which the measured 158 Mbps USB tether carries without noticing.

pub mod input;
pub mod pipeline;
pub mod screencast;

use std::collections::HashMap;
use std::sync::Arc;

use serde::Serialize;
use tokio::sync::RwLock;

use crate::protocol::bulk::{self, StreamKind};
use crate::protocol::discovery::{BulkRequest, BulkStream};
use pipeline::{Pipeline, Spec};
use screencast::{CursorMode, Session, Target};

/// Sane bounds. A peer asking for something outside these is either confused or hostile, and
/// either way handing the numbers straight to a pipeline would be unwise.
const MIN_DIM: u32 = 64;
const MAX_DIM: u32 = 4096;
const DEFAULT_FPS: u32 = 30;

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub kind: &'static str,
    pub device_id: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub started_at: u64,
    /// Bytes the pump has moved. **Read `bytes_are_output` before treating this as health.**
    ///
    /// For `mirror-out` and `audio-out` this is counted on the far side of the pipeline and a
    /// climbing figure really does mean media is leaving. For `webcam`, `mirror-in` and `audio-in`
    /// it is counted going *into* the child's stdin, so it means only that the pipeline is
    /// accepting input — the claim that was mistaken for health while the virtual camera delivered
    /// one frame and hung. See `StreamKind::counts_output`.
    pub bytes: u64,
    /// Whether [`Self::bytes`] is measured after the pipeline or before it.
    pub bytes_are_output: bool,
    /// What is actually known about this stream, in a sentence, including what is *not* known.
    ///
    /// Exists because every other field here can be individually true and still add up to a false
    /// impression. A caller that prints one line about a stream should print this one.
    pub health: String,
    /// Audio only. Omitted for video rather than reported as zero, so a consumer can tell "this
    /// stream has no sample rate" from "its sample rate is broken".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<u32>,
    /// Audio only: what the samples actually contain. See `bulk::AudioLevel` for why the byte
    /// count is not enough — a phone call or an opted-out app produces a perfectly healthy
    /// 1.536 Mbps of zeros.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rms: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_frames: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silent_frames: Option<u64>,
    /// Is the child pipeline still alive? A stream can have a healthy socket and a dead
    /// pipeline, which looks identical from the network side.
    pub pipeline_running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

struct Active {
    kind: StreamKind,
    device_id: String,
    width: u32,
    height: u32,
    fps: u32,
    /// Zero for video. Audio has no geometry, so these carry its shape instead of `width`/`fps`
    /// being reinterpreted — putting 48000 in a field called `width` would print a 48000x2 stream.
    sample_rate: u32,
    channels: u32,
    started_at: u64,
    pipeline: Arc<Pipeline>,
    bytes: Arc<std::sync::atomic::AtomicU64>,
    /// Present for `audio-in` only, and the reason it is an `Option` rather than always allocated:
    /// `Status` uses its presence to decide whether to report a level at all, so a video stream
    /// cannot accidentally publish a meaningless 0.0 RMS.
    level: Option<Arc<bulk::AudioLevel>>,
    /// Held for `mirror-out` only. Dropping this tears down the virtual monitor, so it must
    /// live exactly as long as the stream does — hence it is owned here rather than by the
    /// function that created it.
    screencast: Option<Session>,
}

impl Active {
    /// Tell Mutter to stop capturing, and wait until it has.
    ///
    /// Explicit rather than left to `Session`'s `Drop`, which cannot await and so can only
    /// `tokio::spawn` the `Stop` call. A spawned task is not guaranteed to run — during runtime
    /// shutdown it never does — and a ScreenCast session that outlives its stream is exactly the
    /// failure the user sees: the phone has stopped looking, `orbitctl streams` is empty, and
    /// GNOME still shows the screen-sharing indicator because Mutter is still recording.
    async fn stop_capture(&self) {
        if let Some(sc) = &self.screencast {
            sc.stop().await;
        }
    }
}

pub struct Manager {
    /// For Mutter's ScreenCast, which is how laptop-side capture happens.
    conn: zbus::Connection,
    /// Connector names from the capability manifest. Used to validate a mirror target, so a
    /// wrong name is refused with the real list rather than starting a session that never
    /// delivers a frame — `RecordMonitor` accepts a bad connector and then simply says nothing.
    monitors: Vec<String>,
    /// Keyed by stream kind: at most one of each at a time.
    ///
    /// Deliberate. Two pipelines writing `/dev/video9` produce interleaved garbage, and two
    /// mirror windows is not a feature anyone asked for. A second open of the same kind
    /// replaces the first, which is what "start mirroring" should do when it is already
    /// running.
    active: RwLock<HashMap<&'static str, Active>>,
    virtual_camera: Option<String>,
    /// The virtual-input session, so its ScreenCast association can follow the mirror.
    ///
    /// Streaming reaching into input looks like a layering violation and is not one: absolute
    /// coordinates are in the *stream's* pixel space, so the two features share a screen whether
    /// or not they share a module. Owning the association here is what lets it exist exactly while
    /// a screen is being mirrored — see `input::rebind` for what that costs and why the permanent
    /// alternative was worse.
    input: input::Handle,
}

/// Is a program on PATH?
///
/// Spelled out rather than shelling out to `which`: this is read from the limitations report, which
/// a user consults when something is *already* not working, and spawning a process to answer "does
/// this process exist" adds a second way for the answer to be wrong.
pub(crate) fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
        .unwrap_or(false)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Manager {
    pub fn new(
        conn: zbus::Connection,
        virtual_camera: Option<String>,
        monitors: Vec<String>,
        input: input::Handle,
    ) -> Arc<Self> {
        Arc::new(Self {
            conn,
            monitors,
            active: RwLock::new(HashMap::new()),
            virtual_camera,
            input,
        })
    }

    pub async fn status(&self) -> Vec<Status> {
        let a = self.active.read().await;
        let mut out = Vec::new();
        for act in a.values() {
            out.push(Status {
                kind: act.kind.label(),
                device_id: act.device_id.clone(),
                width: act.width,
                height: act.height,
                fps: act.fps,
                started_at: act.started_at,
                bytes: act.bytes.load(std::sync::atomic::Ordering::Relaxed),
                bytes_are_output: act.kind.counts_output(),
                health: health_line(
                    act.kind,
                    act.bytes.load(std::sync::atomic::Ordering::Relaxed),
                    act.pipeline.is_running().await,
                    act.level.as_ref(),
                ),
                sample_rate: act.level.is_some().then_some(act.sample_rate),
                channels: act.level.is_some().then_some(act.channels),
                rms: act.level.as_ref().map(|l| l.rms()),
                peak: act.level.as_ref().map(|l| l.peak()),
                audio_frames: act.level.as_ref().map(|l| l.frames()),
                silent_frames: act.level.as_ref().map(|l| l.silent_frames()),
                pipeline_running: act.pipeline.is_running().await,
                last_error: act.pipeline.last_error().await,
            });
        }
        out.sort_by_key(|s| s.kind);
        out
    }

    pub async fn stop(&self, kind: StreamKind) -> bool {
        // Taken out under the lock and torn down outside it, for the reason the `displaced` note
        // in `handle_bulk` gives at length: `Pipeline::stop` can wait three seconds, and holding
        // the write lock for that blocks every `orbitctl streams`.
        let gone = self.active.write().await.remove(kind.label());
        match gone {
            Some(a) => {
                a.pipeline.stop().await;
                a.stop_capture().await;
                self.release_capture_binding().await;
                true
            }
            None => false,
        }
    }

    pub async fn stop_all(&self) {
        let kinds: Vec<&'static str> = self.active.read().await.keys().copied().collect();
        for k in kinds {
            let gone = self.active.write().await.remove(k);
            if let Some(a) = gone {
                a.pipeline.stop().await;
                a.stop_capture().await;
            }
        }
        self.release_capture_binding().await;
    }

    /// Give the input session's ScreenCast association back once nothing is being mirrored.
    ///
    /// Called from every path that ends a `mirror-out` stream rather than only from the one that
    /// noticed the socket die, because the association is what keeps GNOME's screen-sharing
    /// indicator lit and a three-second wait for the bulk plane's keep-alive is three seconds of
    /// the indicator saying something untrue.
    ///
    /// Guarded on the slot still being empty: `stop_all` and a replacement stream can both be in
    /// flight, and releasing the binding out from under a mirror that is still running would leave
    /// its touches with nowhere to land.
    async fn release_capture_binding(&self) {
        if self.active.read().await.contains_key(StreamKind::MirrorOut.label()) {
            return;
        }
        input::rebind(&self.input, &self.conn, input::Bound::Relative).await;
    }

    /// Validate a peer's requested geometry, substituting defaults rather than failing where a
    /// sensible default exists.
    fn geometry(&self, req: &BulkRequest) -> Result<(u32, u32, u32), String> {
        // 720×1600 is the phone's actual panel (RECON §Display), so it is the right default
        // for anything the phone originates.
        let w = if req.width == 0 { 720 } else { req.width };
        let h = if req.height == 0 { 1600 } else { req.height };
        let fps = if req.fps == 0 { DEFAULT_FPS } else { req.fps };
        if !(MIN_DIM..=MAX_DIM).contains(&w) || !(MIN_DIM..=MAX_DIM).contains(&h) {
            return Err(format!(
                "{w}x{h} is outside the {MIN_DIM}-{MAX_DIM} range this accepts"
            ));
        }
        if !(1..=120).contains(&fps) {
            return Err(format!("{fps} fps is outside 1-120"));
        }
        // The panel is 60 Hz with exactly one mode; `mDefaultPeakRefreshRate: 120.0` in
        // dumpsys is a framework default, not a capability (RECON). Asking for more than 60
        // therefore cannot help and costs encode time, so it is clamped rather than honoured.
        Ok((w, h, fps.min(60)))
    }

    /// Open a screencast session and a matching pipeline, retrying once.
    ///
    /// ## Why a retry rather than a longer wait
    ///
    /// Starting a screencast immediately after a previous one tore down fails reproducibly:
    /// whichever session runs *second* gets either `error set output format: -22` (virtual) or
    /// `Internal data stream error` (physical) from `pipewiresrc`. Neither message mentions the
    /// real cause, which is that Mutter reuses PipeWire node ids and the new node is not
    /// serviceable until the previous one has finished going away.
    ///
    /// A 700 ms settle inside `Session::open` fixes the common case. It does not fix
    /// back-to-back sessions, and no fixed delay reliably does — the teardown is not bounded by
    /// anything we can observe. So instead: start it, check whether the pipeline actually
    /// survived, and if not, tear the whole thing down and do it once more. Verified against
    /// the sequence that reproduces it (virtual immediately after monitor, and the reverse).
    ///
    /// Bounded at one retry on purpose. If the second attempt fails, something is wrong that
    /// retrying will not fix, and looping would turn a clear failure into a hang.
    async fn start_mirror_out(
        &self,
        target: Target,
        is_virtual: bool,
        w: u32,
        h: u32,
        bitrate: u32,
    ) -> Option<(Session, Arc<Pipeline>)> {
        for attempt in 1..=2 {
            let sc = match Session::open(&self.conn, target.clone(), CursorMode::Embedded).await {
                Ok(s) => s,
                Err(e) => {
                    // The phone only ever sees "the laptop refused the stream, the reason is in
                    // its journal", so this line is the whole explanation. One refusal is worth
                    // translating: "Monitor not active" reads like a misconfigured connector and
                    // is not one — Mutter will not record a panel that DPMS has switched off,
                    // which is exactly what an idle laptop does while the phone is the only thing
                    // looking at it.
                    // "Session creation inhibited" means exactly one thing: the lock shield is up.
                    // Mutter's `meta_remote_access_controller_inhibit_remote_access` is its only
                    // source. This is where a remote mirror of a locked laptop actually fails —
                    // several layers below the request handshake, which is why checking the lock
                    // when a `request` packet arrives did nothing for the real flow: the viewer
                    // opens the bulk stream directly and never sends one.
                    //
                    // So the recovery belongs here. Wake the greeter, which starts the PAM
                    // conversation that puts a fingerprint prompt on the phone, and wait for the
                    // person to answer it. If they do, the capture starts and the lock is invisible
                    // to them. If they do not, this fails exactly as it did before.
                    if e.to_string().contains("Session creation inhibited") && attempt == 1 {
                        tracing::info!(
                            "screencast refused because the screen is locked; raising the unlock prompt"
                        );
                        if crate::integration::greeter::wake_and_wait(
                            std::time::Duration::from_secs(45),
                        )
                        .await
                        {
                            continue;
                        }
                        tracing::error!("could not start screencast: the screen is still locked");
                        return None;
                    }
                    let hint = match e.to_string().contains("Monitor not active") {
                        true => " — the laptop's panel is asleep, and Mutter will not record a \
                                 monitor that is off. Wake the screen and ask again.",
                        false => "",
                    };
                    tracing::error!(attempt, "could not start screencast: {e}{hint}");
                    return None;
                }
            };
            let pl = match Pipeline::spawn(pipeline::mirror_out(
                sc.node_id, w, h, bitrate, is_virtual,
            )) {
                Ok(p) => p,
                Err(e) => {
                    tracing::error!(attempt, "could not start the mirror-out pipeline: {e}");
                    sc.stop().await;
                    return None;
                }
            };

            // Long enough for `pipewiresrc` to have negotiated and failed if it is going to.
            // The failures above all surface within a few hundred ms of PLAYING.
            tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
            if pl.is_running().await {
                return Some((sc, pl));
            }

            let why = pl.last_error().await.unwrap_or_else(|| "no output".into());
            pl.stop().await;
            sc.stop().await;
            if attempt == 1 {
                tracing::warn!(
                    "mirror-out pipeline died immediately ({why}); retrying once after \
                     letting the previous screencast finish tearing down"
                );
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            } else {
                tracing::error!(
                    "mirror-out failed twice: {why}. This is not the teardown race — check \
                     that the VA-API encoder is present (`orbitctl caps`) and that no other \
                     application holds an exclusive screencast."
                );
            }
        }
        None
    }

    /// Validate a peer's requested audio format.
    ///
    /// Narrow on purpose. The wire contract in `protocol::bulk` is 16-bit little-endian PCM, and
    /// the *only* thing negotiable is the rate and the channel count — there is no format byte on
    /// the wire, so a peer sending 8-bit or float samples would be played as noise at full volume,
    /// which is the worst possible failure for an audio feature. Anything outside this list is
    /// refused rather than resampled: `pw-play` would happily resample, but a rate that is not what
    /// the phone is actually sending means the phone and the laptop disagree about the contract,
    /// and playing it slightly wrong hides that.
    fn audio_format(&self, req: &BulkRequest) -> Result<(u32, u32), String> {
        // 48 kHz stereo: Android's mixer output rate on this device, and PipeWire's default rate
        // here. Matching both means no resampler in the path at either end.
        let rate = if req.sample_rate == 0 { 48_000 } else { req.sample_rate };
        let ch = if req.channels == 0 { 2 } else { req.channels };
        // The rates Android's playback capture actually produces. Not an arbitrary allow-list: a
        // value outside it means the peer is guessing, and guessing about a sample rate is audible.
        const RATES: &[u32] = &[16_000, 22_050, 24_000, 32_000, 44_100, 48_000];
        if !RATES.contains(&rate) {
            return Err(format!(
                "{rate} Hz is not one of the rates this accepts ({RATES:?}). The wire format is \
                 16-bit little-endian PCM and has no format field, so an unexpected rate cannot be \
                 detected downstream — it would simply play at the wrong speed."
            ));
        }
        if !(1..=2).contains(&ch) {
            return Err(format!("{ch} channels is not 1 or 2"));
        }
        Ok((rate, ch))
    }

    /// Handle a peer opening the bulk plane. Owns the connection until the stream ends.
    pub async fn handle_bulk(self: Arc<Self>, req: BulkRequest, stream: BulkStream) {
        // Already refused with a reason in the handshake (`discovery::handle_incoming`), so this is
        // belt-and-braces rather than the user-visible path — but a manager that matched on kind and
        // fell through to a video default would start a pipeline for a stream nobody asked for.
        if req.kind == StreamKind::Unknown {
            tracing::warn!("refusing a bulk stream of an unknown kind");
            return;
        }

        // Geometry is meaningless for audio and validating it anyway would substitute the phone's
        // panel size as a default, so `orbitctl streams` would report the audio stream as
        // 720x1600@30.
        let (w, h, fps) = if req.kind.is_audio() {
            (0, 0, 0)
        } else {
            match self.geometry(&req) {
                Ok(v) => v,
                Err(reason) => {
                    tracing::warn!(device = %req.device_id, "refusing bulk stream: {reason}");
                    return;
                }
            }
        };
        let (rate, channels) = if req.kind.is_audio() {
            match self.audio_format(&req) {
                Ok(v) => v,
                Err(reason) => {
                    tracing::warn!(device = %req.device_id, "refusing audio stream: {reason}");
                    return;
                }
            }
        } else {
            (0, 0)
        };

        // Refuse the second audio direction. See the module note for why this is a real loop rather
        // than a theoretical one.
        //
        // Refused here rather than in the handshake, which means the phone sees the socket close
        // instead of a reason — the same as every other refusal in this function. The log line is
        // the explanation, and `orbitctl streams` already shows the direction that is holding the
        // slot, which is the question anyone hitting this will actually be asking.
        if let Some(other) = req.kind.opposite_audio() {
            if self.active.read().await.contains_key(other.label()) {
                tracing::warn!(
                    device = %req.device_id,
                    holding = other.label(),
                    "refusing {}: {} is running, and the two together are an audio feedback loop \
                     (the laptop plays the phone, captures its own sink, and sends it back). Stop \
                     the other direction first.",
                    req.kind.label(),
                    other.label(),
                );
                return;
            }
        }

        let mut screencast_session: Option<Session> = None;
        let mut prebuilt: Option<Arc<Pipeline>> = None;
        // What the input session should be bound to for this stream. `None` for every kind that has
        // no screen of its own to point at, which is all of them except `mirror-out`.
        let mut capture_binding: Option<input::Bound> = None;
        let spec: Spec = match req.kind {
            StreamKind::Webcam => {
                let Some(dev) = self.virtual_camera.clone() else {
                    // The reason matters: this is the capability most likely to break
                    // invisibly, because it depends on Secure Boot staying off (§9 risk
                    // register) and on the akmod surviving a kernel update.
                    tracing::warn!(
                        "refusing webcam stream: no v4l2loopback device. The module is not \
                         loaded — check `lsmod | grep v4l2loopback` and that Secure Boot is \
                         still disabled, since the akmod signature is what breaks first."
                    );
                    return;
                };
                // Only right angles are honoured; anything else is treated as no rotation, because
                // `videoflip` cannot express it and a nearest-angle guess would silently produce a
                // wrong picture. The phone only ever sends multiples of 90.
                let rot = match req.rotation % 360 {
                    r @ (90 | 180 | 270) => r,
                    other => {
                        if other != 0 {
                            tracing::warn!(
                                rotation = other,
                                "ignoring a rotation that is not a right angle"
                            );
                        }
                        0
                    }
                };
                // `fps` is deliberately not passed on. It is what the phone asked for and it is
                // reported by `orbitctl streams`, but imposing it on the pipeline is the bug that
                // made the virtual camera hold a single frozen frame — see `pipeline::webcam`.
                pipeline::webcam(&dev, w, h, rot)
            }
            StreamKind::MirrorIn => pipeline::mirror_in(),
            StreamKind::AudioIn => pipeline::audio_in(rate, channels),
            // 20 ms, and `pipeline::audio_out` is where the whole argument for that number lives:
            // `parec`'s default record buffer is around two seconds, which would put the phone two
            // seconds behind the laptop.
            StreamKind::AudioOut => pipeline::audio_out(rate, channels, 20),
            // Refused above, before anything was opened.
            StreamKind::Unknown => return,
            StreamKind::MirrorOut => {
                // Validate the target before opening anything. RecordMonitor accepts an
                // unknown connector and then never emits a stream, which surfaces ten seconds
                // later as a timeout that names Mutter rather than the typo.
                //
                // **Re-probed here rather than trusting the boot-time list.** Monitors come and
                // go — a dock, a lid, a cable — and the manifest's snapshot is only true for as
                // long as nothing moves. On 2026-08-24 a daemon that had probed
                // `["HDMI-1", "eDP-1"]` at 07:57 with an external display attached kept resolving
                // `"primary"` to `HDMI-1` for three hours after the machine was unplugged, and
                // every mirror failed with `Unknown monitor` while the transport worked perfectly
                // — `mirror-in` was carrying 606 frames over the same link. One D-Bus round trip
                // on a button press is a cheap way never to have that class of bug again.
                //
                // Falls back to the snapshot if the probe fails, because a stale answer beats no
                // answer: the snapshot is right far more often than it is wrong.
                let live = crate::capability::compositor::probe_monitors(&self.conn).await;
                let monitors: &Vec<String> = live.as_ref().unwrap_or(&self.monitors);
                if live.as_ref().is_some_and(|m| m != &self.monitors) {
                    tracing::info!(
                        was = ?self.monitors, now = ?monitors,
                        "the monitor layout changed since start-up; using the live list"
                    );
                }

                let (target, is_virtual) = if req.target == "primary" {
                    // `"primary"` means "whatever screen the user is actually looking at", resolved here
                    // because only this end knows its connector names.
                    //
                    // It exists because the empty-target default was a trap. An empty target creates a new
                    // *virtual* monitor, which is blank: nothing is composited on it, PipeWire delivers no
                    // buffers, and the result is a stream that reports `pipeline=running` and `0 KiB`
                    // for ever. That is the correct behaviour for a second-display feature and completely
                    // wrong for "show me your screen", which is what a phone asking for a mirror means.
                    match monitors.first() {
                        Some(m) => (Target::Monitor(m.clone()), false),
                        None => {
                            tracing::warn!(
                                "refusing mirror-out: this machine reports no monitors, so there is \
                                 nothing to mirror"
                            );
                            return;
                        }
                    }
                } else if req.target.is_empty() {
                    (Target::Virtual, true)
                } else if monitors.iter().any(|m| m == &req.target) {
                    (Target::Monitor(req.target.clone()), false)
                } else {
                    tracing::warn!(
                        "refusing mirror-out: no monitor named {:?}. This machine has: {}. \
                         Use \"primary\" for the current screen, or leave it empty for a new virtual \
                         monitor (which will be blank until a window is moved onto it).",
                        req.target,
                        monitors.join(", ")
                    );
                    return;
                };

                // ── Record the monitor's *area*, and bind the pointer to the monitor ──────────
                //
                // `RecordMonitor` delivers **no frames at all** while a fullscreen window is scanned
                // out directly — measured at 0.0 fps on 2026-08-25, and the reason the ambient engine
                // records an area instead (see [`Target::Area`]). Mirroring kept `RecordMonitor` and
                // hit exactly that on 2026-09-30: *"that delay happened because youtube was on full
                // screen, i changed the screen then only it took over"* — 82 s of "Waiting for the
                // first frame", streaming the moment the fullscreen video stopped being on top.
                //
                // Mutter's source says why, in `meta-stream-source-monitor.c`: a scanned-out frame is
                // only recorded in the pre-paint hook, and only for DMA-BUF streams; our pipeline
                // negotiates plain `video/x-raw`, and with no stage paint the idle recorder never runs.
                // An area stream paints its own rectangle of the stage, so it has frames regardless.
                //
                // The pointer is a separate matter and stays exactly as it was. Absolute positioning
                // belongs to the input session's own binding to the *connector*, not to this video
                // stream, so the binding is kept as `Monitor(m)` even though the pixels now come from
                // an area. A monitor with no reported rectangle falls back to `RecordMonitor`, which
                // works everywhere except fullscreen — worse, but not a refusal.
                let (target, bind_to) = match target {
                    Target::Monitor(m) => {
                        let rect = crate::capability::compositor::probe_monitor_details(&self.conn)
                            .await
                            .and_then(|d| d.into_iter().find(|i| i.connector == m))
                            .and_then(|i| i.logical);
                        match rect {
                            Some(r) if r.width > 0 && r.height > 0 => {
                                tracing::info!(
                                    monitor = %m, x = r.x, y = r.y, width = r.width, height = r.height,
                                    "mirroring the monitor's area, so a fullscreen window cannot stall it"
                                );
                                (
                                    Target::Area { x: r.x, y: r.y, width: r.width, height: r.height },
                                    input::Bound::Monitor(m),
                                )
                            }
                            _ => {
                                tracing::warn!(
                                    monitor = %m,
                                    "Mutter reported no rectangle for this monitor; mirroring the \
                                     monitor itself, which delivers nothing while a window is fullscreen"
                                );
                                (Target::Monitor(m.clone()), input::Bound::Monitor(m))
                            }
                        }
                    }
                    other => (other, input::Bound::Virtual),
                };

                // 6 Mbps: RECON measured ~13 Mbps on home Wi-Fi, and a watchable 720×1600
                // stream needs 4-8. Half the measured link is the most that leaves room for
                // everything else.
                match self.start_mirror_out(target.clone(), is_virtual, w, h, 6000).await {
                    Some((sc, pl)) => {
                        // Applied once the stream is registered, not here. See where it is used.
                        capture_binding = Some(bind_to);
                        screencast_session = Some(sc);
                        prebuilt = Some(pl);
                        // Spec is unused on this path; the helper already spawned.
                        pipeline::mirror_out(0, w, h, 6000, is_virtual)
                    }
                    None => return,
                }
            }
        };

        let pl = match prebuilt {
            Some(p) => p,
            None => match Pipeline::spawn(spec) {
                Ok(p) => p,
                Err(e) => {
                    tracing::error!("could not start the {} pipeline: {e}", req.kind.label());
                    return;
                }
            },
        };

        let bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        // Allocated only for audio: `Status` reads its presence as "this stream has a level", so a
        // video stream must not have one at all rather than have an idle one reading 0.0.
        let level = req
            .kind
            .is_audio()
            .then(|| Arc::new(bulk::AudioLevel::default()));
        // Replace any existing stream of this kind — see the `active` field note.
        //
        // The displaced entry is taken out and the guard dropped *before* stopping it. `Pipeline::stop`
        // waits up to three seconds for a child that ignores SIGTERM, and holding the write lock across
        // that made every `status`, `stop` and `stop_all` — so every `orbitctl streams` — block for the
        // duration. Tokio's RwLock is write-preferring, so even readers queued behind it.
        let displaced = {
            let mut map = self.active.write().await;
            map.insert(
                req.kind.label(),
                Active {
                    kind: req.kind,
                    device_id: req.device_id.clone(),
                    width: w,
                    height: h,
                    fps,
                    sample_rate: rate,
                    channels,
                    started_at: now(),
                    pipeline: pl.clone(),
                    bytes: bytes.clone(),
                    level: level.clone(),
                    screencast: screencast_session,
                },
            )
        };
        if let Some(old) = displaced {
            tracing::info!(kind = req.kind.label(), "replacing an existing stream");
            old.pipeline.stop().await;
            // The displaced stream's capture, not this one's. Two live ScreenCast sessions on the
            // same monitor are two screen-sharing indicators, and the one nobody is reading never
            // goes away on its own.
            old.stop_capture().await;
        }

        // Point the input session at the screen the phone is now looking at, so a tap lands on the
        // pixel that was tapped.
        //
        // Deliberately here, after the stream is in `active` and after the pipeline is up:
        //
        // * Before the registration, an outgoing stream still tearing down could run
        //   `release_capture_binding`, find the slot empty, and undo this binding under a mirror
        //   that had only just acquired it.
        // * Before the pipeline, this would be a second ScreenCast session opened immediately
        //   before another one, which is exactly the node-reuse race `start_mirror_out` documents.
        //
        // Still comfortably before the first touch, which cannot arrive until the phone has decoded
        // and drawn a frame.
        if let Some(bound) = capture_binding {
            input::rebind(&self.input, &self.conn, bound).await;
        }

        let label = req.kind.label();
        if let Some(level) = level.clone() {
            // Audio gets its own pumps, in both directions, so the samples can be measured on the
            // way past. See `bulk::pump_audio_to_raw` for why that is not an option on the video
            // pumps.
            if req.kind.opener_sends() {
                match pl.take_stdin().await {
                    Some(stdin) => {
                        bulk::pump_audio_to_raw(stream, stdin, label, bytes.clone(), level).await;
                    }
                    None => tracing::error!(%label, "the audio player has no stdin to feed"),
                }
            } else {
                match pl.take_stdout().await {
                    // `channels * 2` is the wire's bytes-per-sample: the pump must not cut a frame
                    // mid-sample, because the phone hands each frame straight to `AudioTrack`.
                    Some(stdout) => {
                        bulk::pump_pcm_to_frames(
                            stdout,
                            stream,
                            label,
                            bytes.clone(),
                            level,
                            channels as usize * 2,
                        )
                        .await;
                    }
                    None => tracing::error!(%label, "the audio capture produces no stdout to read"),
                }
            }
        } else if req.kind.opener_sends() {
            // Peer produces: network frames → pipeline stdin.
            match pl.take_stdin().await {
                Some(stdin) => {
                    bulk::pump_frames_to_raw(stream, stdin, label, bytes.clone()).await;
                }
                None => tracing::error!(%label, "pipeline has no stdin to feed"),
            }
        } else {
            // We produce: pipeline stdout → framed network writes. The raw side has no
            // framing of its own, so access-unit boundaries are recovered by scanning for
            // start codes — see `bulk::pump_raw_to_frames`.
            match pl.take_stdout().await {
                Some(stdout) => {
                    bulk::pump_raw_to_frames(stdout, stream, label, bytes.clone()).await;
                }
                None => tracing::error!(%label, "pipeline produces no stdout to read"),
            }
        }

        // The stream ended: tear the pipeline down rather than leaving a child holding
        // /dev/video9, which would make the webcam unavailable with no visible cause.
        pl.stop().await;

        // Unregister only if the entry is still *this* stream.
        //
        // The removal used to be unconditional, and that deleted a live replacement. When a second stream
        // of the same kind opens, it displaces this one and stops its pipeline; this handler then notices
        // its socket die and removed the map entry — which by then belonged to the newcomer. The newcomer
        // kept streaming while being invisible to `status`, unstoppable by `stop`, and skipped by
        // `stop_all`, so shutdown left a `gst-launch` holding /dev/video9. A third start would then find an
        // empty slot and not stop it either, putting two pipelines on the same device — the interleaved
        // garbage the `active` note says must be impossible.
        //
        // Identity is by pipeline pointer, which is unique per spawn.
        let ours = {
            let mut map = self.active.write().await;
            let mine = map
                .get(label)
                .is_some_and(|a| Arc::ptr_eq(&a.pipeline, &pl));
            match mine {
                true => map.remove(label),
                false => {
                    tracing::debug!(
                        %label,
                        "not unregistering: this slot now belongs to a newer stream"
                    );
                    None
                }
            }
        };
        // Outside the lock, and awaited rather than left to `Drop` — see `Active::stop_capture`.
        // This is the path a phone that simply walked away takes, so it is the one that decides
        // whether Mutter is still recording a screen nobody is watching.
        if let Some(a) = ours {
            a.stop_capture().await;
        }
        if req.kind == StreamKind::MirrorOut {
            self.release_capture_binding().await;
        }
        tracing::info!(%label, "bulk stream closed");
    }

    /// Why streaming might not work, for the limitations list (§3.2).
    pub fn limitations(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.virtual_camera.is_none() {
            v.push(
                "phone-as-webcam: no v4l2loopback device. Check `lsmod | grep v4l2loopback`; \
                 the akmod is locally signed, so a Secure Boot change or a kernel update is \
                 what usually breaks it."
                    .to_string(),
            );
        }
        if !on_path("pw-play") {
            v.push(
                "phone audio on this laptop: `pw-play` is not on PATH, so there is nothing to play \
                 the PCM into. It ships with pipewire-utils. `paplay` is deliberately not used as a \
                 fallback — it would put the pipewire-pulse shim and a second buffer into a path \
                 whose only real constraint is latency."
                    .to_string(),
            );
        }
        if !on_path("parec") {
            v.push(
                "laptop audio on the phone: `parec` is not on PATH, so this machine's output cannot \
                 be captured. It ships with pulseaudio-utils, which is installed alongside PipeWire \
                 for exactly this reason. `pw-record` is deliberately not used as a fallback — \
                 measured against `parec` on the same playing tone, `pw-record --target=<sink>.\
                 monitor` recorded 0 non-zero bytes to `parec`'s 22,931, so the fallback would be a \
                 stream that is perfectly healthy and silent."
                    .to_string(),
            );
        }
        v
    }
}

/// One honest sentence about a stream, including the part that is not measured.
///
/// The rule this encodes: **never let a figure imply a claim it does not support.** `bytes` climbing
/// on a stdin-fed pipeline says the pipeline accepts input and says nothing at all about what comes
/// out the other side, and for weeks the virtual camera reported exactly that while delivering one
/// frame. So a stream whose counter is on the input side says so, in words, every time it is asked.
///
/// Audio is the one stdin-fed kind with a real end-to-end signal: `AudioLevel` measures the samples
/// themselves, which is why a phone call or an opted-out app producing 1.536 Mbps of zeros is
/// distinguishable from music. Where that signal exists it is reported instead of the caveat.
fn health_line(
    kind: bulk::StreamKind,
    bytes: u64,
    running: bool,
    level: Option<&Arc<bulk::AudioLevel>>,
) -> String {
    if !running {
        return "the pipeline is not running; nothing is being produced".to_string();
    }
    if bytes == 0 {
        return "the pipeline is running but no bytes have moved yet".to_string();
    }
    let kib = bytes / 1024;
    if let Some(l) = level {
        let frames = l.frames();
        let silent = l.silent_frames();
        // Content, not transport. A silent-frame ratio is the whole reason this is trustworthy where
        // the byte count is not.
        return if frames == 0 {
            format!("{kib} KiB accepted, but no audio frame has been measured yet")
        } else if silent == frames {
            format!(
                "{kib} KiB accepted and every one of {frames} frames was silent — the sender is                  producing digital zeros, which is what a call or an opted-out app looks like"
            )
        } else {
            format!(
                "{kib} KiB, {} of {frames} frames silent, peak {:.3} — measured from the samples,                  not the byte count",
                silent,
                l.peak()
            )
        };
    }
    if kind.counts_output() {
        format!("{kib} KiB have left the pipeline; this count is measured after it")
    } else {
        format!(
            "{kib} KiB have been accepted *into* the pipeline. {}",
            OUTPUT_UNVERIFIED
        )
    }
}

/// The caveat, once, so every message carrying it says the same thing — and so the one place to
/// change when an output-side probe finally exists is here.
///
/// What would remove it: a per-buffer count taken after the last element. `identity silent=false`
/// and `GST_DEBUG=identity:5` were both tried on this machine's GStreamer and neither emits
/// anything, so the cheap route is not available in this build; the honest interim is to say the
/// output is unmeasured rather than to imply it is fine.
pub const OUTPUT_UNVERIFIED: &str =
    "What reaches the far end is not measured — a pipeline can accept input and emit nothing,      which is exactly how the virtual camera looked healthy while delivering one frame.";

#[cfg(test)]
mod tests {
    use super::*;
    use bulk::StreamKind;

    /// The distinction the whole change exists for. Getting this table wrong would put the caveat on
    /// the streams that do not need it and drop it from the one that does.
    #[test]
    fn only_the_stdout_fed_kinds_count_output() {
        assert!(StreamKind::MirrorOut.counts_output());
        assert!(StreamKind::AudioOut.counts_output());
        // These three are fed by writing to the child's stdin, so the counter is on the near side.
        assert!(!StreamKind::Webcam.counts_output());
        assert!(!StreamKind::MirrorIn.counts_output());
        assert!(!StreamKind::AudioIn.counts_output());
        assert!(!StreamKind::Unknown.counts_output());
    }

    #[test]
    fn a_dead_pipeline_says_so_before_anything_else() {
        let h = health_line(StreamKind::Webcam, 9_000_000, false, None);
        assert!(h.contains("not running"), "{h}");
        // And a large byte count must not soften it: bytes moved before it died are not health.
        assert!(!h.contains("KiB"), "{h}");
    }

    #[test]
    fn a_running_pipeline_with_no_bytes_is_reported_as_such() {
        let h = health_line(StreamKind::MirrorOut, 0, true, None);
        assert!(h.contains("no bytes have moved yet"), "{h}");
    }

    /// The regression that matters: a healthy-looking webcam must carry the caveat, every time.
    #[test]
    fn a_stdin_fed_video_stream_always_admits_the_output_is_unmeasured() {
        let h = health_line(StreamKind::Webcam, 45 * 1024 * 1024, true, None);
        assert!(h.contains("into"), "{h}");
        assert!(h.contains("not measured"), "{h}");
        assert!(h.contains("one frame"), "the sentence should name the failure it saw: {h}");
    }

    #[test]
    fn an_output_side_count_makes_the_stronger_claim_and_only_then() {
        let h = health_line(StreamKind::MirrorOut, 2 * 1024 * 1024, true, None);
        assert!(h.contains("left the pipeline"), "{h}");
        assert!(!h.contains("not measured"), "an output-side count needs no caveat: {h}");
    }

    /// Audio has a real end-to-end signal, so it reports that instead of the caveat — including the
    /// case the caveat could never have caught: bytes flowing, every sample zero.
    #[test]
    fn audio_reports_its_samples_rather_than_its_bytes() {
        let level = Arc::new(bulk::AudioLevel::default());
        // Two frames of digital silence: exactly what an opted-out app or a phone call produces.
        for _ in 0..2 {
            level.observe(&[0u8; 960]);
        }
        let h = health_line(StreamKind::AudioIn, 100 * 1024, true, Some(&level));
        assert!(h.contains("every one of 2 frames was silent"), "{h}");
        assert!(h.contains("zeros"), "{h}");
        assert!(!h.contains("not measured"), "the samples *were* measured: {h}");

        // Now something audible, and the sentence has to change.
        let mut pcm = [0u8; 960];
        for (i, b) in pcm.iter_mut().enumerate() {
            *b = if i % 2 == 0 { 0x00 } else { 0x40 };
        }
        level.observe(&pcm);
        let h = health_line(StreamKind::AudioIn, 100 * 1024, true, Some(&level));
        assert!(h.contains("2 of 3 frames silent"), "{h}");
        assert!(h.contains("peak"), "{h}");
    }

    #[test]
    fn audio_with_bytes_but_no_measured_frame_yet_says_that() {
        let level = Arc::new(bulk::AudioLevel::default());
        let h = health_line(StreamKind::AudioIn, 4096, true, Some(&level));
        assert!(h.contains("no audio frame has been measured yet"), "{h}");
    }
}
