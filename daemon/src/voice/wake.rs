//! Always-listening wake word, on the laptop.
//!
//! ## Why the wake word is here and not on the node
//!
//! Asked for directly, and the reasoning was right: *"the wake command — that thing i do want, as that
//! thing is the actual thing that makes it reliable."* A push-to-talk voice assistant is one you have to
//! walk to.
//!
//! It cannot run on the ESP32-C3. `docs/PROJECT_PLAN.md` §9a.1: *"The ESP32-C3 is a single 160 MHz
//! RISC-V core already driving LEDs (RMT), Wi-Fi, I2S capture, and encoder interrupts. Adding FFT and
//! wake-word detection to that core is the tightest budget in the project."* The same document
//! pre-authorised this retreat — *"move the wake word to the laptop and have the node stream on a
//! transient/threshold trigger instead"* — so this is the planned shape, not a compromise discovered
//! late.
//!
//! The node still contributes the only part that is genuinely free there: it already computes an
//! envelope and a noise gate every frame, so "sound rose above the room's floor" costs it nothing.
//!
//! ## The pump is in Rust, and that is the whole design
//!
//! Capture is `pw-record`, detection is `tools/orbit-wake.py`, and **this module copies the bytes
//! between them** rather than letting the shell pipe them. Three things fall out of that, and each one
//! would be awkward otherwise:
//!
//!  1. **The mute switch is real.** Muting stops the pump *and* kills the capture process, so no audio
//!     is read at all. A switch that merely discarded frames would be a promise, not a mechanism, and
//!     this is a microphone in a room.
//!  2. **The source is swappable.** Today it is the laptop's own microphone. When the node streams
//!     PCM, only the producer half changes — the detector, the debounce and everything downstream stay
//!     exactly as they are.
//!  3. **A dead sidecar is noticed.** A shell pipe would silently carry on with a producer writing into
//!     nothing.
//!
//! ## The privacy posture changed, and it is written down here
//!
//! `voice/mod.rs` says, of the existing push-to-talk path: *"That is deliberately not a hidden
//! always-on microphone on the laptop."* **That sentence no longer describes the whole system**, and
//! pretending otherwise in a commit message would be the wrong place for it. What is true now:
//!
//! * the microphone is read continuously **only while wake listening is on**, which is off by default
//!   and persisted;
//! * audio is held in a rolling buffer in memory, never written to disk, and never leaves the machine;
//! * nothing downstream of the wake word runs unless the wake word fires;
//! * there is a hard mute — [`Wake::set_muted`] — which stops the capture process outright, and it was
//!   asked for as part of accepting this posture.

use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

/// 16 kHz mono s16 — what the sidecar wants and what `pw-record` is already asked for elsewhere.
const RATE: u32 = 16000;

/// Bytes per pump read. 80 ms, matching the sidecar's frame, so a frame boundary is never split
/// across two reads in the common case.
const CHUNK: usize = 1280 * 2;

/// How long the microphone may deliver nothing but digital zeros before that is reported as a fault.
///
/// This exists because of a real false-positive in this very feature: with the system microphone muted,
/// `pw-record` runs happily and delivers **peak 0, rms 0** forever, so the status said `listening` while
/// nothing could possibly be heard. Exactly the failure the audio streams already guard against — see
/// `bulk::AudioLevel`, where "bytes flowing with every frame silent" is the normal symptom of an opted-out
/// app. Same lesson, different pipe.
///
/// Three seconds is long enough that a genuinely quiet room does not trip it (a real microphone still
/// reports a noise floor of a few counts) and short enough to be noticed before anybody gives up.
const SILENCE_FAULT_SECS: f32 = 3.0;

/// How long a wake-triggered capture records for, in seconds.
///
/// Long enough for a sentence, short enough that a false wake does not hold the microphone open. The
/// existing push-to-talk default is 5 s and this is deliberately the same, so the two paths do not
/// behave differently for the same words.
pub const CAPTURE_SECS: f32 = 5.0;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct WakeConfig {
    /// Whether to listen for a wake word at all. **Off by default** — an always-on microphone is not
    /// something to switch on for somebody.
    #[serde(default)]
    pub enabled: bool,
    /// Which wake-word models to load. Several may be loaded at once; asked for as *"we can add
    /// multiple of them through barycentre"*.
    #[serde(default = "default_words")]
    pub words: Vec<String>,
    /// Detection threshold. Above openWakeWord's suggested 0.5 on purpose — see the sidecar's note.
    #[serde(default = "default_threshold")]
    pub threshold: f32,
    /// Silero VAD confidence below which the wake-word models are not consulted. This is the knob that
    /// makes media cheap to ignore: music raises the level without raising the VAD.
    #[serde(default = "default_vad")]
    pub vad: f32,
    /// Where the audio comes from: `node` (the ESP32-C3's INMP441) or `laptop` (`pw-record`).
    ///
    /// **`node` is the default, and that is not a preference — it is the only microphone that exists.**
    /// Measured 2026-08-30: this laptop's codec declares a `[Fixed] Mic at Int Top` pin which delivers
    /// bit-exact zeros at every ALSA and PipeWire setting, with capture enabled and boost raised. The
    /// `laptop` option is kept because a headset in the jack would work, and because it is the easier
    /// thing to debug against when something else is wrong.
    /// `node`, `laptop`, or a PipeWire source name to use a specific microphone.
    ///
    /// A name rather than only the two keywords, because a USB microphone on the desk is the obvious
    /// upgrade over a wall-facing one across the room — and the 3.5 mm jack is not: a laptop's analogue
    /// input shares a ground with the chassis and picks up the noise the machine itself makes. A USB
    /// microphone has its own converter and skips that stage entirely.
    #[serde(default = "default_source")]
    pub source: String,
    /// The node's address. Its mDNS name by default, for the reason `wled.rs` gives: the numeric
    /// address is a DHCP reservation, and hard-coding it is how an integration breaks on a reboot.
    #[serde(default = "default_node")]
    pub node_host: String,
    /// The port this daemon listens on for the node's audio.
    ///
    /// A **separate listener from the automation API**, deliberately and permanently. `http::serve`
    /// refuses to bind anything but loopback, and that refusal protects mains relays; this port has to
    /// be reachable from the LAN, so it must never be the same socket. It carries one thing in one
    /// direction — PCM in — and can cause exactly one effect: a WAV to exist and be transcribed. The
    /// auth boundary stays where `automation/mod.rs` puts it, at the point where text becomes an action.
    #[serde(default = "default_port")]
    pub port: u16,
    /// Subtract the laptop's own audio from the microphone before recognising it.
    ///
    /// **Off by default, and that is a statement about verification rather than about confidence.** The
    /// filter and the delay estimator are both tested — `voice/aec.rs` reaches the theoretical maximum
    /// cancellation on real room impulse responses, and the recogniser recovers a command from under an
    /// echo 10 dB louder than the speaker — but none of it has run against the live ESP32-C3 stream,
    /// because the microphone was unreachable when it was written. The network delay on that stream is
    /// the one quantity the offline validation could not include.
    ///
    /// What it fixes when switched on: a command spoken over music, and the worse case of the
    /// microphone hearing the laptop's *speech* and the recogniser reporting it as a command. Both were
    /// reproduced from real captures.
    #[serde(default)]
    pub cancel_echo: bool,
}

fn default_words() -> Vec<String> {
    // `hey_jarvis` rather than `hey_orbit`, and the difference is worth stating: "Hey Orbit" does not
    // exist as a prebuilt model and needs a training run through openWakeWord's `train.py`. The
    // sidecar accepts an absolute path, so swapping the trained model in later needs no code change.
    vec!["hey_jarvis".to_string()]
}
fn default_threshold() -> f32 {
    0.6
}
fn default_vad() -> f32 {
    0.5
}
fn default_source() -> String {
    "node".into()
}
fn default_node() -> String {
    std::env::var("ORBIT_WLED").unwrap_or_else(|_| "wled.local".into())
}
fn default_port() -> u16 {
    1800
}

impl Default for WakeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            words: default_words(),
            threshold: default_threshold(),
            vad: default_vad(),
            source: default_source(),
            node_host: default_node(),
            port: default_port(),
            cancel_echo: false,
        }
    }
}

fn config_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit/wake.json")
}

pub fn load_config() -> WakeConfig {
    match std::fs::read_to_string(config_path()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
            tracing::warn!("wake.json did not parse ({e}); wake listening stays off");
            WakeConfig::default()
        }),
        Err(_) => WakeConfig::default(),
    }
}

pub fn save_config(c: &WakeConfig) -> Result<(), String> {
    let p = config_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(c).map_err(|e| e.to_string())?)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("cannot replace {}: {e}", p.display()))
}

/// What the wake listener is doing, for status output.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WakeStatus {
    pub enabled: bool,
    pub muted: bool,
    /// True only when capture and the detector are both actually up.
    pub listening: bool,
    pub words: Vec<String>,
    pub threshold: f32,
    pub vad: f32,
    pub detections: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_word: Option<String>,
    /// Why it is not listening, when it is not. §3.2 — never a bare false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A request for the next few seconds of audio, parked for the pump to fill.
struct CaptureReq {
    /// The hard cap — the most audio this will ever collect.
    want: usize,
    /// Give up if nobody has started speaking by this many bytes. 0 means "wait for the hard cap".
    ///
    /// This is what makes a follow-up window cheap: after a reply the assistant listens again without
    /// the wake word, and if the room stays quiet it must stop within a couple of seconds rather than
    /// holding the microphone open for the full capture length every single time.
    give_up_silent: usize,
    got: Vec<u8>,
    /// The PCM, and every recogniser's transcript of it as `(language, text)` — one per installed
    /// language, because the sidecar runs them all over the same audio.
    done: Option<tokio::sync::oneshot::Sender<(Vec<u8>, Vec<(String, String)>)>>,
    /// Which request this is. A timing-out capture must only clear its *own* parked request — the
    /// first version cleared whatever was there, so a request that timed out took a newer one with it.
    id: u64,
    /// Endpointing state. See [`Endpoint`].
    end: Endpoint,
    /// The last partial transcript seen, and for how many chunks it has been unchanged. Together they
    /// are the evidence for ending on a *complete command* rather than on silence — see
    /// [`EARLY_STABLE_CHUNKS`].
    last_partial: String,
    stable_chunks: u32,
}

/// Decides when the speaker has finished, so a short command is not followed by a wait.
///
/// *"the command are being executed after hey jarvis 5 second window closes off. that adds delay that
/// is unnessasry."* — correct, and it was: the capture ran for a fixed five seconds whatever was said,
/// so "night light on" spent three and a half seconds recording silence before transcription even
/// started.
///
/// The floor is **learned from the room** rather than fixed. An absolute threshold would be wrong twice
/// over: this microphone's sensitivity in this enclosure has never been characterised, and a quiet room
/// and a room with a fan running are different by more than any constant could straddle.
/// It decides **retroactively**, over the whole capture, rather than committing as it goes. That is the
/// fix for the single largest delay in the system: every capture was running to its 5–6 s hard cap
/// instead of ending on silence, so the user waited seconds after finishing before anything happened.
///
/// The cause was learning the floor in a fixed ~320 ms window just after the wake tail. People speak
/// straight after the acknowledgement chime, so that window contained *their voice*; the floor was set
/// to a human voice, the threshold to 2.5× one, and `speech_seen` therefore never became true — after
/// which `observe` could only ever return false. In the trace: `captured a command secs="5.0"`,
/// utterance after utterance, never a shorter one.
///
/// Keeping every chunk's RMS and re-deciding each time removes the dependency on *when* the quiet
/// happens to arrive. A capture is at most ~75 chunks, so recomputing over all of them per chunk is
/// free, and the first genuinely quiet chunk retroactively reveals all the speech before it.
#[derive(Debug, Default)]
struct Endpoint {
    /// RMS of every chunk since the wake tail, oldest first.
    rms: Vec<f32>,
    /// Bytes in each of those chunks — a short final read must count as what it was, not a whole chunk.
    bytes: Vec<usize>,
    chunks: u32,
    /// Whether anything in this capture looked like speech. Read by the caller to distinguish "nobody
    /// said anything" from "the capture failed".
    speech_seen: bool,
    /// Last computed values, for the trace only.
    floor: f32,
    peak: f32,
    threshold: f32,
}

/// How much quiet ends a capture, once speech has been heard.
///
/// 550 ms, reduced from 700 when asked to make it react faster. It is the single largest fixed delay
/// between the user finishing and anything happening, and it is spent waiting to be sure they have.
/// Below about 500 ms normal speech rhythm starts cutting commands in half, so this is close to the
/// floor for a fixed hang — going lower needs the endpointer to understand phrasing rather than silence.
const ENDPOINT_HANG_MS: usize = 550;

/// Chunks ignored completely at the start of a capture — the wake word's own tail.
///
/// **This is the fix for "sometimes it hears me, sometimes not."** The capture begins the instant the
/// wake word is *detected*, which is while the speaker is still finishing saying it. Two things then
/// went wrong at once, and they compounded:
///
///  1. the floor was learned from the tail of "…jarvis", so it was set to the level of a human voice —
///     after which the actual command could not exceed 2.5x it and never registered as speech;
///  2. `speech_seen` was set by that same tail, so the natural pause between the wake word and the
///     command looked like the speaker stopping, and the capture closed after about a second.
///
/// Seen in the trace as `recorded 1.2s … heard ""` and `gain 30.0x`, which is the ceiling — the
/// capture was essentially silence, because it had already ended before the command began.
///
/// 6 chunks is ~480 ms, comfortably past the end of a two-syllable wake word without eating a command
/// that follows immediately.
const ENDPOINT_SKIP_CHUNKS: u32 = 6;

/// Chunks the old fixed learning window spanned, kept only because the tests describe the room in
/// these terms. Nothing learns from a window any more — see [`Endpoint`].
#[cfg(test)]
const ENDPOINT_LEARN_CHUNKS: u32 = 4;

/// How many chunks before the echo alignment is re-estimated. At 80 ms a chunk this is ~30 s.
///
/// The delay is a network figure and the network changes; and an alignment taken during an unlucky
/// moment must not persist for the life of the daemon. Refreshing costs one correlation every 30 s.
const REALIGN_CHUNKS: u64 = 375;

/// Peak-to-floor ratio above which a capture is judged to contain both speech and quiet.
///
/// Below it, the capture is all one level — silence, or steady noise — and the peak says nothing about
/// where speech would be, so the learned floor is left to set the threshold alone.
const ENDPOINT_DYNAMIC_RATIO: f32 = 1.8;

/// Where the threshold sits within a capture's dynamic range, once it has one. Half the peak is well
/// below conversational speech and well above room noise, and being wrong low costs only a slightly
/// late ending.
const ENDPOINT_PEAK_FRACTION: f32 = 0.5;

/// Speech must total at least this before the capture may end on silence.
///
/// Without it a single blip inside the wake tail's shadow can satisfy `speech_seen` and the next quiet
/// stretch closes the capture. A command is at least this long; a click is not.
const ENDPOINT_MIN_SPEECH_MS: usize = 350;

/// Speech is this many times the learned floor. Generous, because the cost of ending early is a
/// truncated command and the cost of ending late is a fraction of a second.
const ENDPOINT_SPEECH_RATIO: f32 = 2.5;

/// A floor this low means near-silence; below it, use an absolute threshold instead so a very quiet
/// room does not make the ratio trigger on nothing.
const ENDPOINT_MIN_SPEECH_RMS: f32 = 90.0;

/// How long a partial transcript must hold still before it may end a capture.
///
/// At 80 ms a chunk this is ~240 ms — well under the 550 ms silence hang it replaces, and enough that a
/// speaker drawing breath mid-sentence keeps the capture open, because their partial is still growing.
const EARLY_STABLE_CHUNKS: u32 = 3;

/// How well a partial must match before it counts as a complete command.
///
/// High on purpose. Ending early on a *wrong* reading truncates the command and there is no second
/// chance; ending late costs 300 ms. Anything below this waits for silence like before.
const EARLY_SCORE: f32 = 0.9;

/// Never finish before this much audio, however quiet. A door click must not end a capture.
const ENDPOINT_MIN_BYTES: usize = (RATE as usize) * 2 * 6 / 10; // 600 ms

impl Endpoint {
    /// Feed one chunk's RMS. Returns true when the capture should finish now.
    fn observe(&mut self, rms: f32, bytes: usize, collected: usize) -> bool {
        self.chunks += 1;
        // The wake word's own tail. Not measured, not counted as speech, not allowed to end anything.
        // The capture starts the instant the word is *detected*, which is while it is still being said.
        if self.chunks <= ENDPOINT_SKIP_CHUNKS {
            return false;
        }
        self.rms.push(rms);
        self.bytes.push(bytes);

        self.floor = self.rms.iter().copied().fold(f32::INFINITY, f32::min);
        self.peak = self.rms.iter().copied().fold(0.0, f32::max);
        let mut threshold = (self.floor * ENDPOINT_SPEECH_RATIO).max(ENDPOINT_MIN_SPEECH_RMS);
        // If the capture has real dynamic range, the threshold must sit *inside* it. Without this, a
        // capture whose quietest moment is still fairly loud — someone speaking from the first chunk,
        // a fan, music that has only just been ducked — puts the threshold above everything present
        // and the whole utterance reads as silence. `ENDPOINT_DYNAMIC_RATIO` is the test for "there is
        // both speech and quiet in here"; without that test a silent capture, whose peak and floor are
        // the same small number, would have its threshold dragged below its own noise and every chunk
        // would count as speech.
        if self.peak > self.floor * ENDPOINT_DYNAMIC_RATIO {
            threshold = threshold.min(self.peak * ENDPOINT_PEAK_FRACTION);
        }
        self.threshold = threshold;

        // Recomputed over the whole history, so quiet arriving late still reveals the speech before it.
        let mut speech_bytes = 0usize;
        for (r, b) in self.rms.iter().zip(&self.bytes) {
            if *r >= threshold {
                speech_bytes += *b;
            }
        }
        self.speech_seen = speech_bytes > 0;

        // Trailing quiet only — the run since the last chunk that looked like speech.
        let mut quiet_bytes = 0usize;
        for (r, b) in self.rms.iter().zip(&self.bytes).rev() {
            if *r >= threshold {
                break;
            }
            quiet_bytes += *b;
        }

        let min_speech = (RATE as usize) * 2 * ENDPOINT_MIN_SPEECH_MS / 1000;
        let hang = (RATE as usize) * 2 * ENDPOINT_HANG_MS / 1000;
        speech_bytes >= min_speech && quiet_bytes >= hang && collected >= ENDPOINT_MIN_BYTES
    }

    /// What the endpointer thought, for the trace. The user asked to be able to watch this live.
    fn report(&self) -> String {
        format!(
            "floor={:.0} peak={:.0} threshold={:.0} chunks={} speech={}",
            self.floor, self.peak, self.threshold, self.chunks, self.speech_seen
        )
    }
}

/// RMS of a little-endian s16 buffer, as a 0..32767-ish figure.
fn rms_s16(buf: &[u8]) -> f32 {
    if buf.len() < 2 {
        return 0.0;
    }
    let mut sum = 0f64;
    let n = buf.len() / 2;
    for c in buf.chunks_exact(2) {
        let v = i16::from_le_bytes([c[0], c[1]]) as f64;
        sum += v * v;
    }
    ((sum / n as f64).sqrt()) as f32
}

pub struct Wake {
    script: std::path::PathBuf,
    cfg: Mutex<WakeConfig>,
    /// The hard mute. Separate from `enabled` on purpose: `enabled` is a preference the user set once,
    /// `muted` is "not right now", and conflating them would mean un-muting silently forgot whether
    /// wake listening had ever been wanted.
    muted: AtomicBool,
    running: AtomicBool,
    detections: AtomicU64,
    last_word: Mutex<Option<String>>,
    reason: Mutex<Option<String>>,
    /// Set when a supervisor loop is live, so two `start`s cannot race into two loops.
    supervising: AtomicBool,
    /// True while a command capture is running, so the command is not itself heard as a wake word.
    capturing: AtomicBool,
    capture_seq: AtomicU64,
    /// An in-flight request for raw PCM, served by the pump.
    ///
    /// **This is why the command capture reads the same stream as the wake word.** The first version
    /// had `listen()` call `pw-record` after a detection — the laptop microphone, which on this machine
    /// delivers bit-exact zeros. So the wake word fired perfectly and every command transcribed as
    /// nothing: `heard=""`, ten times in a row. Opening a second reader would also mean two things
    /// competing for one microphone across a network, which is a worse idea than it looks.
    capture: Mutex<Option<CaptureReq>>,
    /// Streaming recognition, when it is available. A `OnceLock` rather than a `Mutex` because the pump
    /// reads it on every 80 ms chunk and it is written exactly once, at startup — see
    /// [`Wake::attach_stream`].
    stream: std::sync::OnceLock<Arc<super::stream::Streamer>>,
    /// What the laptop is playing, for echo cancellation. Attached once, like `stream`.
    reference: std::sync::OnceLock<Arc<super::reference::Reference>>,
    /// The cancellation filter. Long-lived rather than per-utterance, so a filter is already fitted by
    /// the time anyone speaks — and so the **wake detector** sees cancelled audio too, which is what
    /// stops the laptop's own speech triggering the wake word.
    canceller: Mutex<super::aec::Canceller>,
    /// Current microphone-behind-reference delay, in samples. Re-estimated periodically rather than per
    /// chunk: it is stable within an utterance and the estimate needs a second of audio to be reliable.
    echo_delay: AtomicU64,
    /// Chunks since the alignment was last estimated, so it is refreshed rather than latched.
    echo_delay_age: AtomicU64,
    /// Recent microphone audio, kept solely so the delay estimator has something to correlate.
    ///
    /// **This exists because the first version could never have worked.** It passed the current 80 ms
    /// chunk as the microphone signal, and `estimate_delay` needs at least `MAX_LAG_FRAMES * 2` envelope
    /// frames on *both* sides — 100 frames, where an 80 ms chunk is 4. It returned `None` every time,
    /// silently, and the only symptom was an alignment line that never appeared in the log. Caught on
    /// real hardware; no offline test would have shown it, because the offline tests call
    /// `estimate_delay` directly with whole recordings.
    mic_recent: Mutex<std::collections::VecDeque<u8>>,
}

impl Wake {
    pub fn new(script: std::path::PathBuf) -> Arc<Self> {
        Arc::new(Self {
            script,
            cfg: Mutex::new(load_config()),
            muted: AtomicBool::new(false),
            running: AtomicBool::new(false),
            detections: AtomicU64::new(0),
            last_word: Mutex::new(None),
            reason: Mutex::new(None),
            supervising: AtomicBool::new(false),
            capturing: AtomicBool::new(false),
            capture_seq: AtomicU64::new(0),
            capture: Mutex::new(None),
            stream: std::sync::OnceLock::new(),
            reference: std::sync::OnceLock::new(),
            canceller: Mutex::new(super::aec::Canceller::new()),
            echo_delay: AtomicU64::new(u64::MAX), // unknown until estimated
            echo_delay_age: AtomicU64::new(0),
            mic_recent: Mutex::new(std::collections::VecDeque::new()),
        })
    }

    /// Hand the pump a streaming recogniser to feed. Called once, at startup; ignored afterwards.
    pub fn attach_stream(&self, s: Arc<super::stream::Streamer>) {
        let _ = self.stream.set(s);
    }

    /// Whether wake listening is switched on at all.
    ///
    /// Read at startup to decide whether to start the voice sidecars. They are worth several gigabytes
    /// between them and are useless without a microphone.
    pub async fn is_enabled(&self) -> bool {
        self.cfg.lock().await.enabled
    }

    /// Whether the user has switched echo cancellation on. Read before starting the reference capture,
    /// so a recording of everything the machine plays is only ever made when something will read it.
    pub async fn echo_cancellation_wanted(&self) -> bool {
        self.cfg.lock().await.cancel_echo
    }

    /// Hand the pump the playback reference, so echo cancellation becomes possible. Called once.
    pub fn attach_reference(&self, r: Arc<super::reference::Reference>) {
        let _ = self.reference.set(r);
    }

    /// Cancel the laptop's own audio out of one chunk, if that is switched on and possible.
    ///
    /// Returns the chunk unchanged whenever anything is missing — the feature off, no reference
    /// capture, not enough audio to align, or an alignment the estimator refuses. That is the same
    /// posture as the rest of the voice path: a missing accelerator degrades to the previous behaviour
    /// rather than to an error.
    async fn cancel_echo(&self, chunk: &[u8]) -> Option<Vec<u8>> {
        if !self.cfg.lock().await.cancel_echo {
            return None;
        }
        let reference = self.reference.get()?;
        if !reference.is_running() {
            return None;
        }
        // **Three** seconds either side, not one. `estimate_delay` needs at least `MAX_LAG_FRAMES * 2`
        // envelope frames — 100 frames at 20 ms each, so 2 s — on *both* signals. The first version
        // asked for `RATE * 2` bytes, which is 32000 bytes and therefore **one** second of 16-bit audio,
        // giving 54 frames. It failed the estimator's own minimum every single time and returned `None`
        // silently. Bytes-per-second and frames-per-second are not the same unit and this conflated
        // them.
        let want = (RATE as usize) * 2 * 3 + chunk.len();
        let recent = reference.recent(want).await;
        if recent.len() < want / 2 {
            return None;
        }
        // Keep enough microphone history to correlate against. Two seconds, matching the reference
        // window — the estimator needs comparable spans on both sides.
        let mic_history = {
            let mut ring = self.mic_recent.lock().await;
            ring.extend(chunk);
            let cap = (RATE as usize) * 2 * 3; // 3 s of s16, matching the reference window
            while ring.len() > cap {
                ring.pop_front();
            }
            ring.iter().copied().collect::<Vec<u8>>()
        };

        // Re-estimated periodically rather than latched for the daemon's lifetime. The delay depends on
        // the network, which changes; and a lock taken in unlucky conditions should not be permanent.
        if self.echo_delay_age.fetch_add(1, Ordering::Relaxed) > REALIGN_CHUNKS {
            self.echo_delay_age.store(0, Ordering::Relaxed);
            self.echo_delay.store(u64::MAX, Ordering::Relaxed);
        }

        let delay = self.echo_delay.load(Ordering::Relaxed);
        if delay == u64::MAX {
            // Both spans have to be long enough, which is why the microphone history exists at all.
            // 2.5 s of each: comfortably past the estimator's 2 s minimum, so a marginally short ring
            // does not silently disable the whole feature the way the previous figure did.
            let need = (RATE as usize) * 2 * 5 / 2;
            if mic_history.len() >= need && recent.len() >= need {
                match super::reference::estimate_delay(&recent, &mic_history) {
                    Some((samples, conf)) => {
                        tracing::info!(
                            delay_ms = samples * 1000 / RATE as usize,
                            confidence = format!("{conf:.2}"),
                            "aligned the playback reference with the microphone"
                        );
                        self.echo_delay.store(samples as u64, Ordering::Relaxed);
                    }
                    None => {
                        // Reported once in a while rather than twelve times a second. Refusing is the
                        // correct answer when nothing is playing — there is no echo to align to — so
                        // this is only interesting while debugging.
                        tracing::trace!("no confident alignment between playback and microphone yet");
                    }
                }
            }
            return None; // nothing cancelled until an alignment exists
        }
        // The reference window that lines up with this chunk: `delay` samples further back than its end.
        let back = (delay as usize + chunk.len() / 2) * 2;
        if recent.len() < back {
            return None;
        }
        let start = recent.len() - back;
        let end = (start + chunk.len()).min(recent.len());
        let aligned = &recent[start..end];
        let to_i16 = |b: &[u8]| -> Vec<i16> {
            b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
        };
        let cleaned = self
            .canceller
            .lock()
            .await
            .process(&to_i16(chunk), &to_i16(aligned));
        if cleaned.is_empty() {
            return None;
        }
        Some(cleaned.iter().flat_map(|s| s.to_le_bytes()).collect())
    }

    pub async fn config(&self) -> WakeConfig {
        self.cfg.lock().await.clone()
    }

    pub async fn status(&self) -> WakeStatus {
        let c = self.cfg.lock().await.clone();
        WakeStatus {
            enabled: c.enabled,
            muted: self.muted.load(Ordering::Relaxed),
            listening: self.running.load(Ordering::Relaxed),
            words: c.words.clone(),
            threshold: c.threshold,
            vad: c.vad,
            detections: self.detections.load(Ordering::Relaxed),
            last_word: self.last_word.lock().await.clone(),
            reason: self.reason.lock().await.clone(),
        }
    }

    /// Take the next `secs` of audio off whatever stream is already running.
    ///
    /// Returns raw 16 kHz mono s16le PCM. Fails rather than waiting for ever if the stream stops —
    /// a caller blocked on a microphone that has gone away is worse than a refusal.
    pub async fn capture_pcm(&self, secs: f32) -> Result<Vec<u8>, String> {
        // Callers of this one want audio, not a transcript — the microphone test, for instance.
        self.capture_pcm_until(secs, 0.0).await.map(|(pcm, _)| pcm)
    }

    /// As [`Self::capture_pcm`], but gives up early if nobody speaks.
    ///
    /// `give_up_after` of 0 waits for the full capture. Anything else returns an **empty** vector when
    /// the room stayed quiet, which the caller reads as "nothing was said" rather than as a failure.
    pub async fn capture_pcm_until(
        &self,
        secs: f32,
        give_up_after: f32,
    ) -> Result<(Vec<u8>, Vec<(String, String)>), String> {
        if !self.running.load(Ordering::Relaxed) {
            return Err("the wake listener is not running, so there is no audio to capture".into());
        }
        let want = ((RATE as f32) * 2.0 * secs) as usize;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let id = self.capture_seq.fetch_add(1, Ordering::Relaxed) + 1;
        *self.capture.lock().await = Some(CaptureReq {
            want,
            got: Vec::with_capacity(want),
            done: Some(tx),
            id,
            give_up_silent: ((RATE as f32) * 2.0 * give_up_after) as usize,
            end: Endpoint::default(),
            last_partial: String::new(),
            stable_chunks: 0,
        });

        // Generous: `secs` plus a margin for the stream's own jitter. If it expires the request is
        // cleared so a later capture is not served stale audio.
        let limit = std::time::Duration::from_secs_f32(secs + 3.0);
        match tokio::time::timeout(limit, rx).await {
            Ok(Ok(both)) => Ok(both),
            _ => {
                let mut held = self.capture.lock().await;
                if held.as_ref().is_some_and(|r| r.id == id) {
                    *held = None;
                }
                // Close the utterance on the way out. The pump only finalises a capture it completes
                // itself, so a request abandoned here would leave the recogniser mid-sentence — and
                // its leftover partial would be read by the *next* capture as a complete command and
                // end it before a word had been said. The final is discarded; the reset is the point.
                if let Some(st) = self.stream.get() {
                    let _ = st.finish().await;
                }
                Err("the audio stream did not deliver a full capture in time".into())
            }
        }
    }

    /// The hard mute. Stops reading the microphone entirely; does not forget [`WakeConfig::enabled`].
    pub fn set_muted(&self, muted: bool) {
        let was = self.muted.swap(muted, Ordering::Relaxed);
        if was != muted {
            tracing::info!(muted, "wake microphone mute changed");
        }
    }

    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// Whether the pump should be running right now.
    fn should_listen(cfg: &WakeConfig, muted: bool) -> bool {
        cfg.enabled && !muted && !cfg.words.is_empty()
    }

    /// Replace the configuration, persist it, and let the supervisor pick the change up.
    ///
    /// The supervisor is not signalled directly: it re-reads on every cycle, so a change takes effect
    /// within one cycle without this needing a channel. One less thing to leak.
    pub async fn set_config(&self, c: WakeConfig) -> Result<(), String> {
        if c.threshold <= 0.0 || c.threshold > 1.0 {
            return Err("threshold must be between 0 and 1".into());
        }
        if c.vad < 0.0 || c.vad > 1.0 {
            return Err("vad must be between 0 and 1".into());
        }
        save_config(&c)?;
        *self.cfg.lock().await = c;
        Ok(())
    }
}

/// Run the wake listener for as long as it is wanted, restarting it if it dies.
///
/// `on_wake` is called with the model name that fired. It is given the whole job of what to do next —
/// showing the listening indication, recording, transcribing, acting, replying — because this module's
/// concern ends at "the word was said", and mixing the two would make neither testable.
pub async fn supervise<F, Fut>(wake: Arc<Wake>, on_wake: F)
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let on_wake = Arc::new(on_wake);
    if wake.supervising.swap(true, Ordering::SeqCst) {
        // Already supervising. Two loops would mean two capture processes fighting over the microphone
        // and every wake word handled twice.
        return;
    }
    loop {
        let cfg = wake.config().await;
        if !Wake::should_listen(&cfg, wake.muted()) {
            wake.running.store(false, Ordering::Relaxed);
            // Polled rather than signalled. A second is imperceptible for a switch a human just
            // flicked, and it means no channel to keep alive across a config reload.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            continue;
        }
        if let Err(e) = run_once(&wake, &cfg, &on_wake).await {
            wake.running.store(false, Ordering::Relaxed);
            *wake.reason.lock().await = Some(e.clone());
            tracing::warn!("wake listener stopped: {e}");
            // Backed off, because the common causes — no microphone, a missing model, openwakeword not
            // installed — do not fix themselves in a second, and a tight retry loop would fill the
            // journal with the same line.
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        }
    }
}

/// One capture-plus-detector session. Returns when it should be restarted or has been turned off.
async fn run_once<F, Fut>(
    wake: &Arc<Wake>,
    cfg: &WakeConfig,
    on_wake: &Arc<F>,
) -> Result<(), String>
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let mut detector = tokio::process::Command::new("python3")
        .arg(&wake.script)
        .args(&cfg.words)
        .arg(format!("--threshold={}", cfg.threshold))
        .arg(format!("--vad={}", cfg.vad))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Both children die with this future. A leaked `pw-record` holds the microphone open, and a
        // leaked detector holds a model in memory; neither has any way to notice it is orphaned.
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot start the wake sidecar: {e}"))?;

    let mut det_in = detector.stdin.take().ok_or("no stdin on the wake sidecar")?;
    let det_out = detector.stdout.take().ok_or("no stdout on the wake sidecar")?;

    // The producer. This is the swap the pump was built for: everything below is identical whether the
    // bytes come from a local process or from a microphone across the room.
    let mut capture: Option<tokio::process::Child> = None;
    // Held, not just spawned. Dropping this aborts the task on every exit path.
    let mut udp_pump: Option<AbortOnDrop> = None;
    // "node" is the ESP; anything else is a local PipeWire source, named or default.
    let mut mic: Box<dyn tokio::io::AsyncRead + Send + Unpin> = if cfg.source != "node" {
        // A specific source is passed through to `pw-record`; `laptop` means "whatever the default
        // is". Naming one is what makes an external microphone usable without changing the system
        // default, which would move every other recording on the machine too.
        let mut args = vec![
            format!("--rate={RATE}"),
            "--channels=1".to_string(),
            "--format=s16".to_string(),
        ];
        if cfg.source != "laptop" {
            args.push(format!("--target={}", cfg.source));
        }
        args.push("--raw".to_string());
        args.push("-".to_string());
        let mut child = tokio::process::Command::new("pw-record")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start pw-record: {e}"))?;
        let out = child.stdout.take().ok_or("no stdout on pw-record")?;
        capture = Some(child);
        Box::new(out)
    } else {
        let (reader, pump) = node_stream(wake, cfg).await?;
        udp_pump = Some(AbortOnDrop(pump));
        Box::new(reader)
    };

    wake.running.store(true, Ordering::Relaxed);
    *wake.reason.lock().await = None;
    tracing::info!(words = ?cfg.words, "wake listening started");

    // Reading the detector's lines and pumping audio have to happen at the same time, so the reader is
    // its own task. Without that, a detection sitting unread in the pipe would block nothing here but
    // would be handled only when the pump next happened to yield.
    let w = wake.clone();
    let mut lines = BufReader::new(det_out).lines();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let reader = AbortOnDrop(tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            let v: serde_json::Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if let Some(err) = v.get("error").and_then(|x| x.as_str()) {
                *w.reason.lock().await = Some(err.to_string());
                tracing::warn!("wake sidecar: {err}");
                continue;
            }
            if let Some(word) = v.get("wake").and_then(|x| x.as_str()) {
                let score = v.get("score").and_then(|x| x.as_f64()).unwrap_or(0.0);
                // **Debug, not info.** This fires for every detection, including the ones the pump is
                // about to discard because an exchange is already in progress — and logging them all at
                // info made `orbitctl trace` show four wake lines for one command, which reads exactly
                // like four instances starting. Reported as a real question: *"saying wake command
                // multiple times, start multiple instance?"* It never did. The log said it did.
                tracing::debug!(word, score, "wake word detected");
                w.detections.fetch_add(1, Ordering::Relaxed);
                *w.last_word.lock().await = Some(word.to_string());
                let _ = tx.send(format!("{word}|{score:.4}"));
            }
        }
    }));

    let mut buf = vec![0u8; CHUNK];
    let mut silent_bytes: usize = 0;
    let mut warned_silent = false;
    loop {
        // **Spawned, never awaited here.** The handler now captures the command from *this* stream, so
        // awaiting it inside the pump deadlocks: the handler waits for audio the pump would deliver,
        // and the pump waits for the handler to return. Observed exactly that way — `wake word
        // accepted` and then complete silence, no outcome logged at all, because nothing downstream
        // ever ran.
        //
        // The comment this replaces said a detection must be handled before more audio is pumped,
        // because `on_wake` "wants the microphone". That was true when it opened its own recorder. It
        // became the bug the moment the audio started coming from here.
        // The capture guard is checked **before** `try_recv`, not after. Checked after, a detection
        // arriving on the next iteration was picked up and started a second capture before the drain
        // ever ran — and the second request overwrote the first, so both timed out with "the audio
        // stream did not deliver a full capture in time". Two wakes 2.2 s apart did exactly that.
        if wake.capturing.load(Ordering::Relaxed) {
            // Speech during a capture is the *command*, not a wake word. Discarded rather than queued,
            // because acting on it after the capture finishes would fire a command the user thought
            // they were still dictating. Said out loud in the log, so the trace explains why a wake
            // word you know you said produced nothing.
            let mut ignored = 0;
            while rx.try_recv().is_ok() {
                ignored += 1;
            }
            if ignored > 0 {
                tracing::info!(ignored, "ignored a wake word — still handling the last one");
            }
        } else if let Ok(msg) = rx.try_recv() {
            let (word, score) = msg.split_once('|').unwrap_or((msg.as_str(), "0"));
            tracing::info!(word, score, "wake word heard");
            let word = word.to_string();
            wake.capturing.store(true, Ordering::Relaxed);
            let f = on_wake.clone();
            let w = wake.clone();
            tokio::spawn(async move {
                f(word).await;
                w.capturing.store(false, Ordering::Relaxed);
            });
        }

        // Re-checked every chunk, so the mute switch and a config change take effect in ~80 ms rather
        // than at the end of a session.
        let cfg_now = wake.config().await;
        if !Wake::should_listen(&cfg_now, wake.muted()) || cfg_now.words != cfg.words {
            tracing::info!("wake listening stopping (switched off, muted, or reconfigured)");
            break;
        }

        let n = match mic.read(&mut buf).await {
            // Named by source, because the two have completely different causes and the wrong one
            // sends the reader to the wrong machine.
            Ok(0) if cfg.source == "laptop" => {
                return Err("pw-record ended; is a microphone present?".into())
            }
            Ok(0) => {
                return Err(format!(
                    "the node closed the audio stream. Check `curl http://{}/api/status` — \
                     `tcp_connected` false with `sent_bytes` climbing means it wrote and then lost \
                     the socket; `dropped_samples` climbing with `sent_bytes` flat means it captured \
                     audio it could not send.",
                    cfg.node_host
                ))
            }
            Ok(n) => n,
            Err(e) => return Err(format!("microphone read failed: {e}")),
        };

        // ── Subtract the laptop's own audio ─────────────────────────────────────────────────
        //
        // Applied here, at the top, so **everything downstream sees cleaned audio** — the wake detector
        // as well as the command capture. That ordering is the point: the microphone hearing the
        // laptop's own speech is not only a recognition problem, it is a *false wake* problem, and a
        // detector fed the raw stream would still trigger on a podcast saying "hey jarvis".
        //
        // The silence check below deliberately runs on the **original** bytes. Cancellation can drive a
        // chunk to near-zero, which is success, and reading that as "the microphone is muted" would
        // turn a working canceller into a fault report.
        let cleaned = wake.cancel_echo(&buf[..n]).await;
        let audio: &[u8] = cleaned.as_deref().unwrap_or(&buf[..n]);

        // Digital silence is not quiet — it is *nothing*, and it means the microphone is muted rather
        // than the room being still. Checked here, on the bytes, rather than by asking PipeWire: this
        // works for any source, so the node's stream gets the same guard for free when it arrives.
        if all_zero(&buf[..n]) {
            silent_bytes += n;
            if silent_bytes as f32 >= RATE as f32 * 2.0 * SILENCE_FAULT_SECS {
                let msg = "the microphone is delivering digital silence, so nothing can ever be \
                           heard. It is probably muted: check `pactl get-source-mute @DEFAULT_SOURCE@` \
                           and its input volume.";
                *wake.reason.lock().await = Some(msg.to_string());
                // Logged once per session, not per chunk — this is reached 12 times a second.
                if !warned_silent {
                    tracing::warn!("{msg}");
                    warned_silent = true;
                }
            }
        } else {
            silent_bytes = 0;
            if warned_silent {
                tracing::info!("the microphone is delivering audio again");
                warned_silent = false;
            }
            // Cleared only on real audio, so the reason survives until the fault actually goes away.
            if wake.reason.lock().await.is_some() {
                *wake.reason.lock().await = None;
            }
        }

        // Serve an in-flight capture from the same bytes. Done before the detector so a capture is
        // never short because the detector's pipe was momentarily full.
        {
            let mut held = wake.capture.lock().await;
            if let Some(req) = held.as_mut() {
                req.got.extend_from_slice(audio);
                // Finish on whichever comes first: the speaker stopping, or the hard cap. Endpointing
                // is what makes a short command feel immediate instead of waiting out the window.
                let ended = req.end.observe(rms_s16(audio), n, req.got.len());

                // ── Recognise it while it is still being said ────────────────────────────
                //
                // Fed the same bytes, from the same point the endpointer starts measuring — the wake
                // word's own tail is skipped, so "hey jarvis" does not end up in the transcript.
                let mut complete = false;
                if let Some(st) = wake.stream.get() {
                    if req.end.chunks > ENDPOINT_SKIP_CHUNKS {
                        st.feed(audio).await;
                        // A partial that already forms a complete command means there is nothing left
                        // to wait for. This is the second half of the latency fix: the 550 ms silence
                        // hang exists only because silence used to be the only evidence available.
                        let p = st.partial().await;
                        if p == req.last_partial {
                            req.stable_chunks += 1;
                        } else {
                            req.last_partial = p.clone();
                            req.stable_chunks = 0;
                        }
                        // Stability is required as well as a match, and that is what stops a prefix
                        // being acted on: "turn off the main light" is a complete command, but if the
                        // sentence was "turn off the main light and the night light" the partial is
                        // still changing, so it never holds still long enough to count.
                        if req.stable_chunks >= EARLY_STABLE_CHUNKS && !p.is_empty() {
                            if let super::intent::Outcome::Matched(m) =
                                super::intent::match_intent(&p, None)
                            {
                                if m.score >= EARLY_SCORE {
                                    complete = true;
                                    tracing::debug!(
                                        partial = ?p,
                                        intent = m.name,
                                        score = format!("{:.2}", m.score),
                                        "ended the capture on a complete command"
                                    );
                                }
                            }
                        }
                    }
                }
                let ended = ended || complete;
                // Nobody started speaking in the window we were prepared to wait. Completed with what
                // little there is, which is silence, so the caller stops rather than holding the
                // microphone open.
                let gave_up = req.give_up_silent > 0
                    && !req.end.speech_seen
                    && req.got.len() >= req.give_up_silent;
                if ended || gave_up || req.got.len() >= req.want {
                    if let Some(req) = held.take() {
                        let mut pcm = req.got;
                        pcm.truncate(req.want);
                        // Closed here rather than by the caller, so the recogniser is always reset for
                        // the next utterance even when nobody is waiting for this one.
                        let streamed = match wake.stream.get() {
                            Some(st) => st.finish().await,
                            None => Vec::new(),
                        };
                        tracing::info!(
                            bytes = pcm.len(),
                            secs = format!("{:.1}", pcm.len() as f32 / (RATE as f32 * 2.0)),
                            reason = if complete {
                                "command complete"
                            } else if ended {
                                "speaker stopped"
                            } else if gave_up {
                                "nobody spoke"
                            } else {
                                "hit the cap"
                            },
                            // The endpointer's own numbers. A capture that "hit the cap" is the
                            // symptom of a threshold in the wrong place, and without these there is
                            // nothing in the log that says where it was.
                            endpoint = %req.end.report(),
                            "command capture finished"
                        );
                        if let Some(tx) = req.done {
                            let _ = tx.send((pcm, streamed));
                        }
                    }
                }
            }
        }

        if det_in.write_all(audio).await.is_err() {
            return Err("the wake sidecar closed its input".into());
        }
    }

    drop(reader);
    // Explicit here as well as on drop, so the socket is released before `tell_node` asks the node to
    // stop rather than after — the node's next datagram then has nowhere to go, which is what we want.
    drop(udp_pump.take());
    wake.running.store(false, Ordering::Relaxed);
    if let Some(mut c) = capture {
        let _ = c.start_kill();
    }
    // Told to stop, best effort. If this does not land the node's own stall timeout closes the socket
    // within MIC_TX_STALL_MS, so a missed stop costs a few seconds of streaming rather than a
    // microphone left open indefinitely — but it is still worth asking.
    if cfg.source != "laptop" {
        let _ = tell_node(cfg, false).await;
    }
    let _ = detector.start_kill();
    Ok(())
}

/// Ask the node to start or stop streaming its microphone here.
///
/// The node defaults its destination to the address this request arrives from, which is both the useful
/// answer and the safer one — it streams back to whoever asked rather than to an address a passer-by
/// named. So no host is sent; only the port.
/// Retried three times, and that is not defensive — it is the documented behaviour of this device.
///
/// `docs/GOTCHAS.md`: while the pixel stream is running at ~35 frames a second, the C3 "cannot assemble
/// a response while keeping up with that, so an HTTP probe times out precisely when the device is most
/// alive", and roughly one request in three stalls. Observed here exactly that way: `/api/status`
/// answered from a shell while this call failed, because screen-following had just been switched back
/// on. `Light::wled_reachable_with_retries` already exists for the same reason and takes the same
/// approach; three attempts takes a ~33% chance of spurious failure to under 4%.
async fn tell_node(cfg: &WakeConfig, on: bool) -> Result<(), String> {
    let url = format!(
        "http://{}/api/mic?on={}&port={}",
        cfg.node_host,
        if on { 1 } else { 0 },
        cfg.port
    );
    let mut last = String::new();
    for attempt in 1..=3 {
        let out = tokio::process::Command::new("curl")
            .args(["-s", "-m", "6", "-X", "POST", &url])
            .output()
            .await
            .map_err(|e| format!("cannot run curl: {e}"))?;
        if out.status.success() {
            let body = String::from_utf8_lossy(&out.stdout);
            if body.contains("\"ok\":false") {
                // The node's own message, verbatim — it knows things this side does not, such as I2S
                // having failed to initialise, which from here is indistinguishable from a silent room.
                // Not retried: a refusal is an answer, and repeating it will get the same one.
                return Err(format!("the node refused: {body}"));
            }
            if attempt > 1 {
                tracing::info!(attempt, "the node answered on retry");
            }
            return Ok(());
        }
        last = format!("the node did not answer at {} (attempt {attempt}/3)", cfg.node_host);
        if attempt < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        }
    }
    Err(format!(
        "{last}. Its HTTP server stalls while the pixel stream runs — see docs/GOTCHAS.md."
    ))
}

/// Bind the audio port, ask the node to stream to it, and hand back a reader over the PCM.
///
/// **UDP, and the reader is a duplex pipe.** The node sends datagrams — see the firmware note for why
/// TCP was abandoned — but the pump above wants a byte stream, and rewriting it for datagrams would
/// mean two producers with two shapes. So a task strips the headers, checks the sequence, and writes
/// the audio into an in-memory pipe whose read half looks exactly like `pw-record`'s stdout.
///
/// Gaps are counted rather than concealed. A lost datagram is 32 ms of missing audio, which is a glitch
/// openWakeWord absorbs — but if they are frequent that is the single most useful fact about why
/// nothing is being recognised, and it would otherwise be indistinguishable from nobody speaking.
async fn node_stream(
    wake: &Arc<Wake>,
    cfg: &WakeConfig,
) -> Result<(tokio::io::DuplexStream, tokio::task::JoinHandle<()>), String> {
    let sock = tokio::net::UdpSocket::bind(("0.0.0.0", cfg.port))
        .await
        .map_err(|e| format!("cannot bind the audio port {}: {e}", cfg.port))?;

    tell_node(cfg, true).await?;

    // 64 KB of slack: two seconds of audio. Enough that a busy moment in the pump does not drop
    // datagrams, small enough that a stalled pump cannot hoard memory.
    let (writer, reader) = tokio::io::duplex(64 * 1024);
    let w = wake.clone();
    let node = cfg.node_host.clone();
    let port = cfg.port;
    // The handle is returned and aborted by the caller. Without that the task outlives the session
    // **and keeps the socket bound**: every subsequent attempt then failed with "Address already in
    // use", the listener never recovered, and the node went on sending into a port nothing was
    // reading. Measured exactly that way — the node showed `sent_bytes: 748384, dropped_samples: 0`
    // while the daemon reported the stream closed.
    let pump = tokio::spawn(async move {
        let mut writer = writer;
        let mut buf = vec![0u8; 2048];
        let mut expect: Option<u32> = None;
        let mut lost: u64 = 0;
        let mut reordered: u64 = 0;
        let mut total: u64 = 0;
        let mut first = true;
        loop {
            let n = match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                sock.recv(&mut buf),
            )
            .await
            {
                Err(_) => {
                    *w.reason.lock().await = Some(format!(
                        "no audio from the node for 5s on port {port}. Check `curl \
                         http://{node}/api/status` — if `streaming` is false it stopped or rebooted."
                    ));
                    return;
                }
                Ok(Err(e)) => {
                    tracing::warn!("audio socket failed: {e}");
                    return;
                }
                Ok(Ok(n)) => n,
            };
            if n < 5 {
                continue; // not a payload; a stray datagram, ignored rather than fed to the detector
            }
            let seq = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
            if first {
                tracing::info!(%seq, bytes = n - 4, "the node's microphone stream started arriving");
                first = false;
            }
            if let Some(want) = expect {
                // Loss and reordering are different faults and must not be added together. A first
                // version counted any mismatch as a gap and reported 5% loss on a link that was
                // mostly just delivering datagrams out of order — `expected=10126 got=10125` is the
                // *previous* datagram arriving late, and no audio is missing at all.
                if seq > want {
                    let missing = (seq - want) as u64;
                    lost += missing;
                    if lost.is_power_of_two() {
                        tracing::warn!(
                            expected = want,
                            got = seq,
                            lost,
                            "datagrams lost from the node's audio"
                        );
                    }
                } else if seq < want {
                    reordered += 1;
                }
            }
            // Only advanced forwards, so a late datagram does not rewind the expectation and cause
            // every subsequent one to look lost.
            if expect.map_or(true, |w| seq >= w) {
                expect = Some(seq.wrapping_add(1));
            }

            // Reported as a ratio, because 20 lost out of 40 matters and 20 out of 40,000 does not.
            total += 1;
            if total % 200 == 0 {
                let pct = 100.0 * lost as f64 / total as f64;
                *w.reason.lock().await = if pct >= 2.0 {
                    Some(format!(
                        "{pct:.1}% of the node's audio datagrams are being lost ({lost} of {total}), \
                         so speech arrives with holes in it. {reordered} arrived out of order, which \
                         is harmless."
                    ))
                } else {
                    None
                };
            }
            if writer.write_all(&buf[4..n]).await.is_err() {
                return; // the pump went away
            }
        }
    });

    Ok((reader, pump))
}

/// Aborts a task when it goes out of scope, however that happens.
///
/// `run_once` has several `return Err(...)` paths — a read failure, the detector closing its input, the
/// node going quiet — and a manual `abort()` at the end of the function is reached by none of them. The
/// task in question owns the UDP socket, so leaking it holds port 1800 and every retry then fails to
/// bind. That is not a hypothetical: it happened, and the listener never recovered because the fix and
/// the failure were the same resource.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// True when every sample in `buf` is exactly zero.
///
/// Exactly zero, not "below a threshold" — the same distinction `AudioLevel::SILENT` makes and for the
/// same reason. A muted source produces bit-exact zeros; a quiet room does not, it produces a noise
/// floor. A threshold here would report a working microphone in a silent room as broken.
fn all_zero(buf: &[u8]) -> bool {
    buf.iter().all(|b| *b == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_listening_is_off_until_somebody_asks_for_it() {
        let c = WakeConfig::default();
        assert!(!c.enabled, "an always-on microphone must never be the default");
        assert!(!Wake::should_listen(&c, false));
    }

    #[test]
    fn the_mute_overrides_the_preference_without_erasing_it() {
        let c = WakeConfig { enabled: true, ..Default::default() };
        assert!(Wake::should_listen(&c, false));
        assert!(!Wake::should_listen(&c, true), "mute must win");
        // And the preference is untouched, so un-muting resumes rather than needing to be re-enabled.
        assert!(c.enabled);
    }

    /// With no words loaded there is nothing to detect, so reading the microphone would be pure cost
    /// with no possible benefit.
    #[test]
    fn no_wake_words_means_no_listening() {
        let c = WakeConfig { enabled: true, words: vec![], ..Default::default() };
        assert!(!Wake::should_listen(&c, false));
    }

    #[test]
    fn the_default_word_is_a_model_that_actually_exists() {
        // "hey_orbit" is not prebuilt; defaulting to it would ship a feature that cannot start.
        let c = WakeConfig::default();
        assert_eq!(c.words, vec!["hey_jarvis".to_string()]);
    }

    /// The default source is the node, because it is the only microphone that exists on this machine.
    #[test]
    fn the_default_source_is_the_node() {
        assert_eq!(WakeConfig::default().source, "node");
        assert_eq!(WakeConfig::default().port, 1800);
    }

    #[test]
    fn an_empty_config_file_is_identity_and_stays_off() {
        let c: WakeConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c, WakeConfig::default());
        assert!(!c.enabled);
    }

    /// The bug this guard was written for: a muted microphone delivers bit-exact zeros for ever while
    /// everything reports healthy.
    #[test]
    fn digital_silence_is_recognised_but_a_noise_floor_is_not() {
        assert!(all_zero(&[0u8; 2560]));
        // A real microphone in a silent room still reports a few counts, and that must not be a fault.
        let mut floor = [0u8; 2560];
        floor[7] = 2;
        assert!(!all_zero(&floor), "a noise floor is a working microphone");
        assert!(!all_zero(&[0, 0, 1, 0]));
        // An empty read is vacuously all-zero; the caller never reaches this with n == 0.
        assert!(all_zero(&[]));
    }

    #[test]
    fn config_round_trips() {
        let c = WakeConfig {
            enabled: true,
            words: vec!["hey_jarvis".into(), "alexa".into()],
            threshold: 0.75,
            vad: 0.4,
            source: "node".into(),
            node_host: "wled.local".into(),
            port: 1800,
            cancel_echo: true,
        };
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<WakeConfig>(&s).unwrap(), c);
    }

    /// Echo cancellation must be **off** in a default config. It is unverified against the live ESP32-C3
    /// stream, and the one quantity the offline validation could not include is that stream's network
    /// delay — so switching it on for somebody, rather than letting them switch it on, would be wrong.
    #[test]
    fn echo_cancellation_is_off_by_default() {
        let c: WakeConfig = serde_json::from_str("{}").unwrap();
        assert!(!c.cancel_echo);
        assert!(!WakeConfig::default().cancel_echo);
    }
    // ── Endpointing ──────────────────────────────────────────────────────────

    const CH: usize = 2560;          // 80 ms at 16 kHz, s16
    /// **The regression this endpointer was rewritten for.** Someone who starts talking the instant the
    /// chime fires fills the old fixed learning window with their own voice. Every capture then ran to
    /// its hard cap — seconds of dead air after the user had finished, which is the delay they felt.
    #[test]
    fn speaking_immediately_still_ends_on_silence() {
        let mut e = Endpoint::default();
        let mut collected = 0;
        // The wake tail, then speech with no quiet at all in between — nothing for a window to learn.
        for _ in 0..ENDPOINT_SKIP_CHUNKS {
            collected += CH;
            e.observe(9000.0, CH, collected);
        }
        for _ in 0..14 {
            collected += CH;
            assert!(!e.observe(3000.0, CH, collected), "must not end mid-speech");
        }
        let mut at = 0;
        for i in 1..=(hang_chunks() + 6) {
            collected += CH;
            if e.observe(20.0, CH, collected) {
                at = i;
                break;
            }
        }
        assert!(at > 0, "never ended: {}", e.report());
        assert!(e.speech_seen, "the speech was not recognised at all: {}", e.report());
        assert!(at <= hang_chunks() + 3, "ended {at} quiet chunks late: {}", e.report());
    }

    /// The retroactive part, stated on its own: quiet arriving *after* speech must reveal that speech,
    /// not merely be measured against a floor fixed before it.
    #[test]
    fn quiet_arriving_late_reveals_the_speech_before_it() {
        let mut e = Endpoint::default();
        let mut collected = 0;
        for _ in 0..ENDPOINT_SKIP_CHUNKS {
            collected += CH;
            e.observe(9000.0, CH, collected);
        }
        for _ in 0..10 {
            collected += CH;
            e.observe(2500.0, CH, collected);
        }
        assert!(
            !e.speech_seen,
            "with nothing quiet yet there is no evidence which level is speech: {}",
            e.report()
        );
        collected += CH;
        e.observe(20.0, CH, collected);
        assert!(e.speech_seen, "the first quiet chunk should have revealed it: {}", e.report());
    }

    /// And the guard on that: a capture of pure silence must never have its threshold dragged down
    /// under its own noise floor and start reporting speech.
    #[test]
    fn a_silent_capture_never_invents_speech() {
        let mut e = Endpoint::default();
        let mut collected = 0;
        for _ in 0..ENDPOINT_SKIP_CHUNKS {
            collected += CH;
            e.observe(9000.0, CH, collected);
        }
        // A real microphone's floor wobbles; none of this is speech.
        for i in 0..40 {
            collected += CH;
            let rms = 18.0 + (i % 5) as f32 * 3.0;
            assert!(!e.observe(rms, CH, collected), "ended on silence alone");
        }
        assert!(!e.speech_seen, "reported speech in a silent room: {}", e.report());
    }

    fn hang_chunks() -> usize {
        ((RATE as usize) * 2 * ENDPOINT_HANG_MS / 1000 + CH - 1) / CH
    }

    #[test]
    fn rms_is_zero_for_silence_and_large_for_a_tone() {
        assert_eq!(rms_s16(&[0u8; 64]), 0.0);
        let mut buf = Vec::new();
        for i in 0..512 {
            let v: i16 = if i % 2 == 0 { 8000 } else { -8000 };
            buf.extend_from_slice(&v.to_le_bytes());
        }
        assert!(rms_s16(&buf) > 7000.0, "got {}", rms_s16(&buf));
        assert_eq!(rms_s16(&[]), 0.0);
        assert_eq!(rms_s16(&[1]), 0.0, "a half sample is not a sample");
    }

    /// The headline: a short command finishes as soon as the speaker stops, not at the cap.
    #[test]
    fn a_short_command_ends_early() {
        let mut e = Endpoint::default();
        let mut collected = 0usize;
        // The wake tail, then a quiet room.
        for _ in 0..ENDPOINT_SKIP_CHUNKS {
            collected += CH;
            e.observe(4000.0, CH, collected);
        }
        for _ in 0..ENDPOINT_LEARN_CHUNKS {
            collected += CH;
            assert!(!e.observe(20.0, CH, collected));
        }
        // ~1 s of speech.
        for _ in 0..12 {
            collected += CH;
            assert!(!e.observe(3000.0, CH, collected), "must not end mid-speech");
        }
        // Then quiet. It should end once the hang window passes, and not before.
        let mut ended_at = None;
        for i in 1..=(hang_chunks() + 4) {
            collected += CH;
            if e.observe(20.0, CH, collected) {
                ended_at = Some(i);
                break;
            }
        }
        let at = ended_at.expect("should have ended after the speaker stopped");
        assert!(at >= hang_chunks(), "ended too early, after {at} quiet chunks");
        assert!(at <= hang_chunks() + 2, "ended too late, after {at} quiet chunks");
    }

    /// Silence before anything is said must not end the capture — otherwise a slow start truncates to
    /// nothing and the command is lost.
    #[test]
    fn quiet_before_speech_never_ends_the_capture() {
        let mut e = Endpoint::default();
        let mut collected = 0usize;
        for _ in 0..80 {
            collected += CH;
            assert!(!e.observe(15.0, CH, collected), "ended without any speech at all");
        }
        assert!(!e.speech_seen);
    }

    /// A click or a single loud chunk must not satisfy the minimum and end the capture immediately.
    #[test]
    fn a_click_does_not_end_a_capture() {
        let mut e = Endpoint::default();
        let mut collected = 0usize;
        for _ in 0..(ENDPOINT_SKIP_CHUNKS + ENDPOINT_LEARN_CHUNKS) {
            collected += CH;
            e.observe(20.0, CH, collected);
        }
        collected += CH;
        e.observe(6000.0, CH, collected);          // the click
        // Immediately quiet: the hang window must still elapse *and* the minimum must be met.
        let mut ended = false;
        for _ in 0..2 {
            collected += CH;
            ended |= e.observe(20.0, CH, collected);
        }
        assert!(!ended, "two quiet chunks after a click should not be enough");
    }

    /// The bug this was all for: the wake word's tail must not end the capture during the pause
    /// before the command, and must not set the noise floor to the level of a human voice.
    #[test]
    fn the_wake_words_tail_neither_ends_the_capture_nor_sets_the_floor() {
        let mut e = Endpoint::default();
        let mut collected = 0usize;
        // "…jarvis" still arriving: loud.
        for _ in 0..ENDPOINT_SKIP_CHUNKS {
            collected += CH;
            assert!(!e.observe(9000.0, CH, collected), "the tail must not end anything");
        }
        assert!(!e.speech_seen, "the wake tail is not the command");
        // A quiet room while the speaker draws breath.
        for _ in 0..(ENDPOINT_LEARN_CHUNKS + 12) {
            collected += CH;
            assert!(!e.observe(25.0, CH, collected), "the pause before speaking must not end it");
        }
        assert!(e.floor < 100.0, "the floor was learned from the voice: {}", e.floor);
        // Then the command, and only then may it end.
        for _ in 0..8 {
            collected += CH;
            e.observe(3000.0, CH, collected);
        }
        let mut ended = false;
        for _ in 0..(hang_chunks() + 3) {
            collected += CH;
            ended |= e.observe(25.0, CH, collected);
        }
        assert!(ended, "it should end once the command finishes");
    }

    /// A noisy room raises the floor, so the ratio adapts instead of hearing the fan as speech.
    #[test]
    fn the_floor_is_learned_from_the_room() {
        let mut e = Endpoint::default();
        let mut collected = 0usize;
        for _ in 0..(ENDPOINT_SKIP_CHUNKS + ENDPOINT_LEARN_CHUNKS) {
            collected += CH;
            e.observe(400.0, CH, collected);       // a fan
        }
        assert!((e.floor - 400.0).abs() < 1.0, "floor {}", e.floor);
        // The fan itself must not read as speech.
        collected += CH;
        assert!(!e.observe(420.0, CH, collected));
        assert!(!e.speech_seen, "the room's own noise is not speech");
        // A real voice over it does.
        collected += CH;
        e.observe(3000.0, CH, collected);
        assert!(e.speech_seen);
    }

    /// The floor takes the minimum, not a mean: a word spoken during the learning window must not drag
    /// the floor up and make the rest of the sentence look like silence.
    #[test]
    fn an_early_word_does_not_raise_the_floor() {
        let mut e = Endpoint::default();
        let mut collected = 0usize;
        for _ in 0..ENDPOINT_SKIP_CHUNKS {
            collected += CH;
            e.observe(9000.0, CH, collected);      // the wake tail, which must not set the floor
        }
        for rms in [30.0f32, 5000.0, 28.0, 31.0] {
            collected += CH;
            e.observe(rms, CH, collected);
        }
        assert!(e.floor < 40.0, "floor should be the quiet part, got {}", e.floor);
    }

}
