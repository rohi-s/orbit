//! Managing the speech-to-text sidecar.
//!
//! The model costs ~2 s to load and ~1.7 s to run (measured, `base` int8 on this CPU), so it is
//! loaded **once** in a long-lived Python process and kept resident. Spawning per utterance would
//! more than double the latency of every command.
//!
//! The sidecar speaks one JSON object per line in each direction — see `tools/orbit-transcribe.py`,
//! which can be run by hand with the same protocol when something looks wrong.

use std::process::Stdio;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;

pub struct Transcript {
    pub text: String,
    pub ms: u64,
    pub confidence: Option<f64>,
    pub no_speech: bool,
    /// Which decoder produced the text: `grammar` (constrained, exact command) or `whisper`.
    ///
    /// Worth reporting rather than hiding, because the two mean different things. A grammar result is
    /// an exact phrase from the command list, so it is evidence; a Whisper result is a guess that
    /// intent matching then scores.
    pub engine: String,
}

struct Inner {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

pub struct Transcriber {
    inner: Mutex<Option<Inner>>,
    script: std::path::PathBuf,
    model: String,
    /// Why it is unavailable, if it is. Kept so the reason can be reported rather than rediscovered.
    unavailable: Mutex<Option<String>>,
}

impl Transcriber {
    pub fn new(script: std::path::PathBuf, model: &str) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(None),
            script,
            model: model.to_string(),
            unavailable: Mutex::new(None),
        })
    }

    pub async fn unavailable_reason(&self) -> Option<String> {
        self.unavailable.lock().await.clone()
    }

    /// Start the sidecar if it is not already running, and wait for it to report ready.
    ///
    /// Started lazily rather than at daemon startup: it holds a few hundred MB of model in memory,
    /// which is not something to pay for on a laptop that swaps (RECON RISK 7) until voice is
    /// actually used.
    async fn ensure(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        // Reap a sidecar that died since last time, so a crash does not permanently disable voice.
        if let Some(i) = guard.as_mut() {
            match i.child.try_wait() {
                Ok(None) => return Ok(()),
                _ => {
                    tracing::warn!("transcription sidecar had exited; restarting");
                    *guard = None;
                }
            }
        }

        if !self.script.exists() {
            let why = format!("{} is missing", self.script.display());
            *self.unavailable.lock().await = Some(why.clone());
            return Err(why);
        }

        let mut child = tokio::process::Command::new("python3")
            .arg(&self.script)
            .env("ORBIT_WHISPER_MODEL", &self.model)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start the transcription sidecar: {e}"))?;

        let stdin = child.stdin.take().ok_or("sidecar has no stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().ok_or("sidecar has no stdout")?);

        // First line is the readiness report, or a fatal reason. Bounded: loading the model takes
        // ~2 s, and 60 s allows for a cold page cache without hanging forever.
        let mut line = String::new();
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            stdout.read_line(&mut line),
        )
        .await;
        let ready: serde_json::Value = match read {
            Ok(Ok(n)) if n > 0 => serde_json::from_str(line.trim()).unwrap_or_default(),
            _ => {
                let why = "the transcription sidecar did not report ready".to_string();
                *self.unavailable.lock().await = Some(why.clone());
                return Err(why);
            }
        };
        if !ready["ok"].as_bool().unwrap_or(false) {
            let why = ready["error"].as_str().unwrap_or("sidecar failed to start").to_string();
            *self.unavailable.lock().await = Some(why.clone());
            return Err(why);
        }
        tracing::info!(
            model = %self.model,
            load_ms = ready["load_ms"].as_u64().unwrap_or(0),
            "transcription sidecar ready"
        );
        *self.unavailable.lock().await = None;
        *guard = Some(Inner { child, stdin, stdout });
        Ok(())
    }

    pub async fn transcribe(&self, wav: &std::path::Path) -> Result<Transcript, String> {
        self.ensure().await?;
        let mut guard = self.inner.lock().await;
        let inner = guard.as_mut().ok_or("sidecar vanished")?;

        let req = serde_json::json!({"wav": wav.display().to_string()}).to_string();
        inner
            .stdin
            .write_all(format!("{req}\n").as_bytes())
            .await
            .map_err(|e| format!("cannot write to the sidecar: {e}"))?;
        inner.stdin.flush().await.map_err(|e| e.to_string())?;

        let mut line = String::new();
        // 30 s: transcription measures 1.5-2.1 s, so this only trips if the sidecar has wedged.
        match tokio::time::timeout(
            std::time::Duration::from_secs(30),
            inner.stdout.read_line(&mut line),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => {}
            Ok(_) => return Err("the sidecar closed its output".into()),
            Err(_) => return Err("the sidecar did not answer within 30s".into()),
        }
        let v: serde_json::Value =
            serde_json::from_str(line.trim()).map_err(|e| format!("unparseable reply: {e}"))?;
        if !v["ok"].as_bool().unwrap_or(false) {
            return Err(v["error"].as_str().unwrap_or("transcription failed").to_string());
        }
        Ok(Transcript {
            text: v["text"].as_str().unwrap_or("").to_string(),
            ms: v["ms"].as_u64().unwrap_or(0),
            confidence: v["avg_logprob"].as_f64(),
            no_speech: v["no_speech"].as_bool().unwrap_or(false),
            engine: v["engine"].as_str().unwrap_or("whisper").to_string(),
        })
    }

    pub async fn shutdown(&self) {
        if let Some(mut i) = self.inner.lock().await.take() {
            let _ = i.child.start_kill();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), i.child.wait()).await;
        }
    }
}

/// Record from the default source into a temporary 16 kHz mono WAV.
///
/// 16 kHz mono because that is what Whisper resamples to anyway; capturing at 48 kHz stereo would
/// mean moving four times the data and then throwing three quarters of it away.
///
/// `pw-record` rather than `parec`: this is a PipeWire system, and `pw-record` writes a proper WAV
/// header itself, so nothing here has to synthesise one.
pub async fn record(seconds: f32, out: &std::path::Path) -> Result<(), String> {
    let mut child = tokio::process::Command::new("pw-record")
        .args(["--rate=16000", "--channels=1", "--format=s16"])
        .arg(out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot start pw-record: {e}"))?;

    tokio::time::sleep(std::time::Duration::from_secs_f32(seconds)).await;
    // SIGTERM rather than SIGKILL: pw-record finalises the WAV header on a clean exit, and a
    // killed one leaves a file whose length field says zero — which Whisper reads as silence.
    let _ = child.start_kill();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), child.wait()).await;

    match tokio::fs::metadata(out).await {
        Ok(m) if m.len() > 1024 => Ok(()),
        Ok(m) => Err(format!("recording produced only {} bytes", m.len())),
        Err(e) => Err(format!("no recording was produced: {e}")),
    }
}

/// Where speech should sit after levelling, as RMS against full scale.
///
/// **RMS, not peak, and that is the whole change.** Peak normalisation sets the gain from the single
/// loudest sample in the capture, so one knock, one chair creak or one breath across the microphone
/// decides how loud the speech ends up. Measured over eight real captures it produced gains ranging
/// from **4.1x to 17.9x for the same voice in the same room** — and the 4.1x ones were the failures.
/// RMS is a measure of the speech itself, so it does not care what the loudest transient was.
///
/// 0.09 is a conventional target for speech: loud enough for recognition, quiet enough to leave room
/// for the peaks that a limiter would otherwise have to crush.
const TARGET_RMS: f32 = 0.09;

/// Never let a sample land above this after levelling. A clipped consonant is exactly what turns
/// "night" into nonsense, so the gain is reduced if honouring [`TARGET_RMS`] would clip.
const PEAK_CEILING: f32 = 0.95;

/// The most this will amplify. Beyond about 30x the only thing left to amplify is the room's own noise
/// floor, and handing Whisper amplified hiss produces confident nonsense rather than an empty string —
/// which is worse, because an empty string is at least obviously nothing.
const MAX_GAIN: f32 = 30.0;

/// Below this RMS the buffer is treated as silence and left alone.
const SILENCE_RMS: f32 = 8.0;

/// High-pass corner, in Hz.
///
/// The INMP441 carries a DC offset and the room carries rumble, and a wall-facing microphone hears
/// plenty of both — low frequencies reflect far better than speech does. None of it is speech: the
/// lowest useful voice energy is around 85 Hz and the information is far above that. Removing it makes
/// the level measurement mean what it should, and it stops the limiter spending headroom on inaudible
/// energy.
const HIGHPASS_HZ: f32 = 90.0;
const SAMPLE_RATE: f32 = 16000.0;

/// One-pole high-pass, in place. `y[n] = a * (y[n-1] + x[n] - x[n-1])`.
///
/// One pole rather than a biquad: this is removing rumble that is an octave or more below anything that
/// matters, so the gentle slope is plenty and the arithmetic stays obvious.
fn high_pass(samples: &mut [i16]) {
    let rc = 1.0 / (2.0 * std::f32::consts::PI * HIGHPASS_HZ);
    let dt = 1.0 / SAMPLE_RATE;
    let a = rc / (rc + dt);
    let mut prev_in = 0f32;
    let mut prev_out = 0f32;
    for s in samples.iter_mut() {
        let x = *s as f32;
        let y = a * (prev_out + x - prev_in);
        prev_in = x;
        prev_out = y;
        *s = y.clamp(i16::MIN as f32, i16::MAX as f32) as i16;
    }
}

/// RMS of the loudest part of the capture, which is where the speech is.
///
/// Taking the RMS of the *whole* buffer would be dragged down by the silence around the command — and
/// the quieter the speaker, the more silence there is relative to speech, so the gain would be lowest
/// exactly when it needs to be highest. The top 30% of 20 ms frames is a robust stand-in for "the bit
/// where somebody was talking".
fn speech_rms(samples: &[i16]) -> f32 {
    const FRAME: usize = 320; // 20 ms
    if samples.len() < FRAME {
        return rms_of(samples);
    }
    let mut frames: Vec<f32> = samples.chunks(FRAME).map(rms_of).collect();
    frames.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // The 95th percentile *frame*, not the loudest one and not a mean.
    //
    // Two failures shaped this. Selecting frames within 6 dB of the loudest let one transient drag the
    // estimate up — and worse, the high-pass smears an impulse into a decaying tail, so a single knock
    // raises a run of consecutive frames rather than one. Averaging the top fixed fraction failed the
    // other way: it assumes how much of the capture is speech, and that ranges from about 10% to 60%
    // depending on how long the command was.
    //
    // A high percentile of frame levels is insensitive to both. It sits inside the speech whenever
    // speech is more than a twentieth of the capture, and a handful of freak frames cannot move it.
    let idx = ((frames.len() as f32 - 1.0) * 0.95).round() as usize;
    frames[idx.min(frames.len() - 1)]
}

/// The level below which all but `frac` of the samples sit.
///
/// Used instead of the outright maximum for limiting. A single knock is one sample in eighty thousand;
/// letting it set the ceiling means the gain is decided by the loudest accident in the room, which is
/// the exact failure peak normalisation had. Clipping that one sample is inaudible; leaving the speech
/// 4x too quiet is not.
fn percentile_abs(samples: &[i16], frac: f32) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut v: Vec<i32> = samples.iter().map(|s| s.saturating_abs() as i32).collect();
    v.sort_unstable();
    let idx = ((v.len() as f32 - 1.0) * frac).round() as usize;
    v[idx.min(v.len() - 1)] as f32
}

fn rms_of(s: &[i16]) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    let sum: f64 = s.iter().map(|v| (*v as f64) * (*v as f64)).sum();
    (sum / s.len() as f64).sqrt() as f32
}

/// Bring a capture up to a level speech recognition can actually work with.
///
/// **The fix for commands transcribing as nothing or as garbage.** The INMP441 faces a wall and hears
/// the speaker by reflection, so the signal is both quiet and variable. Two things happen here:
///
/// 1. a high-pass at [`HIGHPASS_HZ`] removes DC and room rumble, which a wall-facing microphone picks up
///    generously and which carry no speech at all;
/// 2. the result is levelled by the **RMS of the speech**, not by the loudest sample, then held below
///    [`PEAK_CEILING`] so nothing clips.
///
/// Returns the gain applied, for the log. A capture that needed 25x is worth knowing about.
pub fn normalise_for_asr(pcm: &mut [u8]) -> f32 {
    let n = pcm.len() / 2;
    if n == 0 {
        return 1.0;
    }
    let mut samples: Vec<i16> = pcm
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();

    high_pass(&mut samples);

    let rms = speech_rms(&samples);
    if rms <= SILENCE_RMS {
        // Genuinely nothing. Amplifying it would invent a signal, and Whisper answers an invented
        // signal with an invented sentence.
        return 1.0;
    }
    let mut gain = (TARGET_RMS * i16::MAX as f32 / rms).min(MAX_GAIN);

    // The ceiling is set from the 99.5th percentile, not the maximum. Using the maximum put the
    // transient back in charge: a single 30,000-count knock in a capture of 900-count speech clamped
    // the gain to 1.04x and starved exactly the audio this exists to rescue. The handful of samples
    // above the percentile are clamped below — clipping a knock is inaudible, and it is the only way
    // the speech gets the level it needs.
    let ceiling_ref = percentile_abs(&samples, 0.995);
    if ceiling_ref > 0.0 {
        gain = gain.min(PEAK_CEILING * i16::MAX as f32 / ceiling_ref);
    }
    if gain <= 1.0 {
        // Already loud enough, or the peak forbids more. Still write back the high-passed audio —
        // removing the rumble helps recognition whether or not anything is amplified.
        write_back(pcm, &samples);
        return 1.0;
    }
    for s in samples.iter_mut() {
        *s = (*s as f32 * gain).clamp(i16::MIN as f32, i16::MAX as f32) as i16;
    }
    write_back(pcm, &samples);
    gain
}

fn write_back(pcm: &mut [u8], samples: &[i16]) {
    for (c, s) in pcm.chunks_exact_mut(2).zip(samples) {
        c.copy_from_slice(&s.to_le_bytes());
    }
}

/// Write raw 16 kHz mono s16le PCM out as a canonical 44-byte-header WAV.
///
/// Written by hand rather than pulled in as a dependency. §1.2a of the project's own rules — a
/// dependency has to earn its place — and a 44-byte header does not: every field is fixed except two
/// lengths. The layout is the standard one, and `ESP_I2S.cpp`'s `PCM_WAV_HEADER_DEFAULT` is a readable
/// second opinion on it if this ever needs checking.
///
/// A wrong header does not error, it transcribes as silence — which is indistinguishable from nobody
/// speaking, so this is worth a test rather than an eyeball.
pub async fn write_wav_16k_mono(pcm: &[u8], out: &std::path::Path) -> Result<(), String> {
    let data_len = pcm.len() as u32;
    let mut w: Vec<u8> = Vec::with_capacity(44 + pcm.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes()); // everything after this field
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());           // PCM fmt chunk size
    w.extend_from_slice(&1u16.to_le_bytes());            // PCM, uncompressed
    w.extend_from_slice(&1u16.to_le_bytes());            // mono
    w.extend_from_slice(&16000u32.to_le_bytes());        // sample rate
    w.extend_from_slice(&32000u32.to_le_bytes());        // byte rate = rate * channels * 2
    w.extend_from_slice(&2u16.to_le_bytes());            // block align = channels * 2
    w.extend_from_slice(&16u16.to_le_bytes());           // bits per sample
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    w.extend_from_slice(pcm);
    tokio::fs::write(out, &w)
        .await
        .map_err(|e| format!("cannot write {}: {e}", out.display()))
}

#[cfg(test)]
mod wav_tests {
    #[tokio::test]
    async fn the_header_says_what_whisper_needs_to_hear() {
        let pcm = vec![0u8; 640];
        let dir = std::env::temp_dir().join(format!("orbit-wav-test-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let p = dir.join("a.wav");
        super::write_wav_16k_mono(&pcm, &p).await.unwrap();
        let b = tokio::fs::read(&p).await.unwrap();

        assert_eq!(&b[0..4], b"RIFF");
        assert_eq!(&b[8..12], b"WAVE");
        assert_eq!(&b[12..16], b"fmt ");
        assert_eq!(&b[36..40], b"data");
        assert_eq!(b.len(), 44 + pcm.len(), "header must be exactly 44 bytes");

        let u32at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let u16at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        assert_eq!(u32at(4), 36 + pcm.len() as u32, "RIFF size counts everything after itself");
        assert_eq!(u16at(20), 1, "PCM");
        assert_eq!(u16at(22), 1, "mono");
        assert_eq!(u32at(24), 16000, "16 kHz — what faster-whisper wants");
        assert_eq!(u32at(28), 32000, "byte rate");
        assert_eq!(u16at(32), 2, "block align");
        assert_eq!(u16at(34), 16, "16-bit");
        assert_eq!(u32at(40), pcm.len() as u32, "data length");
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}

#[cfg(test)]
mod gain_tests {
    use super::*;

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|v| v.to_le_bytes()).collect()
    }
    fn back(b: &[u8]) -> Vec<i16> {
        b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
    }
    /// A second of 200 Hz "speech" at the given amplitude, plus a little silence either side.
    fn speechish(amp: f32, secs: f32) -> Vec<i16> {
        let n = (16000.0 * secs) as usize;
        let mut v = vec![0i16; 3200];
        for i in 0..n {
            let t = i as f32 / 16000.0;
            v.push((amp * (2.0 * std::f32::consts::PI * 200.0 * t).sin()) as i16);
        }
        v.extend(std::iter::repeat(0).take(3200));
        v
    }

    /// The headline. One loud transient must not decide how loud the speech ends up — that is what
    /// produced gains of 4.1x and 17.9x for the same voice in the same room.
    #[test]
    fn a_single_loud_transient_does_not_starve_the_speech() {
        let quiet = speechish(900.0, 1.0);
        let mut without = pcm(&quiet);
        let g1 = normalise_for_asr(&mut without);

        let mut with_bang = quiet.clone();
        with_bang[100] = 30000; // a knock
        let mut withb = pcm(&with_bang);
        let g2 = normalise_for_asr(&mut withb);

        // Peak normalisation would have collapsed the second gain to about 1x. RMS barely moves.
        assert!(g1 > 4.0, "quiet speech should be amplified, got {g1}");
        assert!(
            (g1 - g2).abs() / g1 < 0.35,
            "a transient changed the gain too much: {g1} vs {g2}"
        );
    }

    #[test]
    fn quiet_speech_reaches_the_target_level() {
        let mut b = pcm(&speechish(700.0, 1.0));
        normalise_for_asr(&mut b);
        let out = back(&b);
        let r = speech_rms(&out) / i16::MAX as f32;
        assert!(r > TARGET_RMS * 0.5, "ended at {r}, wanted near {TARGET_RMS}");
    }

    /// Amplifying an empty room produces confident nonsense, which is worse than an empty transcript.
    #[test]
    fn silence_is_left_alone() {
        let mut b = pcm(&[0, 1, -2, 3, 0, 1, -1, 0]);
        assert_eq!(normalise_for_asr(&mut b), 1.0);
    }

    #[test]
    fn already_loud_audio_is_never_amplified() {
        let mut b = pcm(&speechish(20000.0, 1.0));
        assert_eq!(normalise_for_asr(&mut b), 1.0);
    }

    /// Clipping a consonant is how a word becomes nonsense.
    /// Speech must not clip. The ceiling is a percentile, so a rare transient may be clamped on
    /// purpose — but the body of the signal has to stay clean, which is what recognition depends on.
    #[test]
    fn the_speech_body_never_clips() {
        for amp in [400.0f32, 900.0, 4000.0, 12000.0] {
            let mut b = pcm(&speechish(amp, 0.5));
            normalise_for_asr(&mut b);
            let out = back(&b);
            let p995 = percentile_abs(&out, 0.995);
            assert!(
                p995 <= PEAK_CEILING * i16::MAX as f32 + 1.0,
                "amp {amp}: the body of the signal clipped, 99.5th percentile {p995}"
            );
            let railed = out.iter().filter(|v| v.saturating_abs() >= i16::MAX - 1).count();
            assert!(
                railed * 200 < out.len(),
                "amp {amp}: {railed} of {} samples hit the rail",
                out.len()
            );
        }
    }

    #[test]
    fn the_gain_is_capped() {
        let mut b = pcm(&speechish(20.0, 1.0));
        let g = normalise_for_asr(&mut b);
        assert!(g <= MAX_GAIN + 0.01, "gain {g} exceeded the cap");
    }

    /// A wall-facing microphone hears plenty of rumble, and none of it is speech.
    #[test]
    fn the_high_pass_removes_low_frequency_energy() {
        // 30 Hz — well below anything in a voice.
        let mut rumble: Vec<i16> = (0..16000)
            .map(|i| {
                let t = i as f32 / 16000.0;
                (8000.0 * (2.0 * std::f32::consts::PI * 30.0 * t).sin()) as i16
            })
            .collect();
        let before = rms_of(&rumble);
        high_pass(&mut rumble);
        let after = rms_of(&rumble);
        assert!(after < before * 0.5, "30 Hz survived: {before} -> {after}");

        // 400 Hz — squarely speech, and must survive.
        let mut voice: Vec<i16> = (0..16000)
            .map(|i| {
                let t = i as f32 / 16000.0;
                (8000.0 * (2.0 * std::f32::consts::PI * 400.0 * t).sin()) as i16
            })
            .collect();
        let before = rms_of(&voice);
        high_pass(&mut voice);
        assert!(rms_of(&voice) > before * 0.85, "the high-pass ate the voice");
    }

    /// DC offset is what an INMP441 carries and what a naive peak measurement counts as signal.
    #[test]
    fn dc_offset_is_removed() {
        let mut dc = vec![5000i16; 16000];
        high_pass(&mut dc);
        assert!(rms_of(&dc[8000..]) < 200.0, "DC survived the high-pass");
    }

    /// A short command inside a long capture: the estimate must reflect the speech, not the silence
    /// around it. Selecting frames by level rather than by a fixed fraction is what makes this work
    /// whether the command was one second or three.
    #[test]
    fn speech_rms_ignores_the_surrounding_silence() {
        let mut v = vec![0i16; 16000];
        for i in 0..1600 {
            v[i] = if i % 2 == 0 { 6000 } else { -6000 };
        }
        let r = speech_rms(&v);
        assert!(r > 5000.0, "the burst is 6000 rms; got {r}");
    }

    /// The percentile is what keeps one accident from setting the ceiling.
    #[test]
    fn the_ceiling_ignores_a_lone_outlier() {
        let mut v = vec![1000i16; 10000];
        v[0] = 32000;
        let p = percentile_abs(&v, 0.995);
        assert!(p < 2000.0, "one outlier moved the 99.5th percentile to {p}");
        assert_eq!(percentile_abs(&[], 0.9), 0.0);
    }

    #[test]
    fn an_odd_trailing_byte_does_not_panic() {
        let mut b = vec![0u8, 10, 0, 20, 7];
        let _ = normalise_for_asr(&mut b);
    }
}

/// What a recording actually looks like, in numbers.
///
/// Built for the question "is the microphone any good?", which cannot be answered by listening alone —
/// a recording can sound perfectly intelligible to a person and still be hopeless for a recogniser,
/// because the two are sensitive to different things. A human hears through a 15 dB noise floor without
/// noticing; an acoustic model trained on clean speech does not.
#[derive(Debug, serde::Serialize)]
pub struct Levels {
    pub secs: f32,
    /// Loudest single sample, as a fraction of full scale.
    pub peak: f32,
    /// Typical level of the speech itself (95th percentile of frame RMS), as a fraction of full scale.
    pub speech: f32,
    /// The room with nobody talking (5th percentile of frame RMS).
    pub noise: f32,
    /// Speech over noise, in dB. **The number that matters.** Below ~15 dB a small acoustic model
    /// starts guessing; above ~25 dB the audio is not what is limiting accuracy.
    pub snr_db: f32,
    /// Samples at or beyond full scale. Any at all means the signal was clipped, and clipping cannot
    /// be undone by any amount of processing afterwards.
    pub clipped: usize,
    /// What `normalise_for_asr` would multiply this by. A large number is not a fix — it means the
    /// signal arrived far too quiet, and the noise is being amplified along with the voice.
    pub gain: f32,
}

/// Measure a recording without changing it.
pub fn levels(pcm: &[u8]) -> Levels {
    let samples: Vec<i16> = pcm
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    let frame = (SAMPLE_RATE as usize) / 50; // 20 ms
    let mut frames: Vec<f32> = samples
        .chunks(frame.max(1))
        .filter(|c| c.len() == frame)
        .map(rms_of)
        .collect();
    frames.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let pick = |f: f32| -> f32 {
        if frames.is_empty() {
            return 0.0;
        }
        let i = ((frames.len() as f32 - 1.0) * f).round() as usize;
        frames[i.min(frames.len() - 1)]
    };
    let speech = pick(0.95);
    let noise = pick(0.05);
    let peak = samples.iter().map(|s| s.unsigned_abs() as f32).fold(0.0, f32::max);
    // A floor on the divisor, not on the result: a digitally silent recording has a noise level of
    // exactly zero, and reporting an infinite signal-to-noise ratio for silence would be absurd.
    let snr_db = if speech <= 0.0 {
        0.0
    } else {
        20.0 * (speech / noise.max(1.0)).log10()
    };
    let mut copy = pcm.to_vec();
    let gain = normalise_for_asr(&mut copy);
    Levels {
        secs: samples.len() as f32 / SAMPLE_RATE,
        peak: peak / 32767.0,
        speech: speech / 32767.0,
        noise: noise / 32767.0,
        snr_db,
        clipped: samples.iter().filter(|s| s.unsigned_abs() >= 32767).count(),
        gain,
    }
}
