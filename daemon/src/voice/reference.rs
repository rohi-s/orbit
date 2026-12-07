//! What the laptop is playing, captured alongside what the microphone hears.
//!
//! This exists so echo cancellation is possible at all. The user's complaint was direct — with music
//! playing out loud, the assistant cannot hear them — and there is a second, worse version of the same
//! problem: the microphone hears the laptop's *own speech* and the recogniser transcribes it as a
//! command. A capture taken on 2026-08-31 has the recogniser confidently reporting "can you turn off
//! the main light please" from audio nobody in the room said. Nothing downstream can tell that apart
//! from a real command, because as far as the pipeline is concerned it *is* one.
//!
//! Echo cancellation fixes both, by subtracting what was played from what was heard. It needs one thing
//! this daemon did not have: the played signal, aligned with the microphone signal.
//!
//! ## Why alignment is the whole problem, measured rather than assumed
//!
//! The Wiener bound — the best any linear canceller could do — was computed on real data:
//!
//! | signals | best ERLE |
//! |---|---|
//! | real room impulse responses, alignment known exactly | **10.4 dB** with the echo 10 dB above speech |
//! | the real ESP capture, using the played *file* as reference | **0.2 dB** |
//!
//! 10.4 dB is not a modest result — it is the arithmetic maximum. If the echo carries ten times the
//! energy of the near speech, removing all of it and leaving the speech untouched reduces the total by
//! exactly 10.4 dB. The measurement matched that to 0.1 dB, so in the aligned case the echo is
//! cancelled essentially completely.
//!
//! The 0.2 dB was not a different acoustic situation. It was the same room, and it failed because the
//! reference was "the file that was played" with an unknown start offset and no shared clock. **An
//! adaptive filter cannot cancel what it cannot align**, and every dB of that gap is alignment.
//!
//! So this module captures the sink monitor — the actual samples the laptop sent to its speakers — and
//! estimates the offset between that and the microphone stream, which is not a constant: the audio
//! arrives from the ESP32-C3 over UDP, so the delay is whatever the network did, and it varies.

use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;

/// Sample rate everything in the voice path uses.
const RATE: usize = 16_000;

/// How much history to keep, in seconds.
///
/// Has to cover the worst-case ESP delay plus the longest capture, with room for the delay estimator to
/// search. A command capture is at most 6 s and the network delay has been seen in the hundreds of
/// milliseconds, so 12 s is comfortable at the cost of 384 KB.
const HISTORY_SECS: usize = 12;
const HISTORY_BYTES: usize = RATE * 2 * HISTORY_SECS;

/// Frame size for the envelope used in delay estimation: 20 ms.
const ENV_HOP: usize = RATE / 50;

/// Widest offset the estimator will consider, in envelope frames — 1 second either way.
///
/// Bounded on purpose. An unbounded search over a periodic signal (music has bars; speech has syllables)
/// finds spurious alignments far from the truth, and a confidently wrong delay is worse than no
/// cancellation: the filter then subtracts the played audio from a moment when it was not playing.
const MAX_LAG_FRAMES: usize = 50;

/// Reference energy below which no alignment is attempted, as RMS of 16-bit samples.
///
/// **There is no echo to align to when nothing is playing**, and attempting it anyway is how a spurious
/// lock happens: with a silent reference the correlation runs on noise and can still clear the
/// confidence threshold. Observed doing exactly that — a 980 ms lag at 0.41 confidence with the speakers
/// idle, where the real figure measured 80 ms during playback. A wrong alignment is worse than none,
/// because the filter then subtracts the played audio from a moment when it was not played.
///
/// 60 is a little above a quiet monitor's floor (measured at 8) and far below anything audible
/// (measured at 347 for ordinary playback).
const MIN_REFERENCE_RMS: f32 = 60.0;

/// Below this correlation the estimate is refused.
///
/// The honest failure mode for this module is "I do not know where these two streams line up", and it
/// has to be reportable, because acting on a bad alignment actively damages the audio.
const MIN_CONFIDENCE: f32 = 0.35;

pub struct Reference {
    ring: Mutex<VecDeque<u8>>,
    running: std::sync::atomic::AtomicBool,
    reason: Mutex<Option<String>>,
}

impl Reference {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            ring: Mutex::new(VecDeque::with_capacity(HISTORY_BYTES)),
            running: std::sync::atomic::AtomicBool::new(false),
            reason: Mutex::new(None),
        })
    }

    pub fn is_running(&self) -> bool {
        self.running.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub async fn unavailable_reason(&self) -> Option<String> {
        self.reason.lock().await.clone()
    }

    /// Start capturing the default sink's monitor.
    ///
    /// The *monitor*, not a device: it carries exactly the mix that went to the speakers, which is the
    /// signal the room heard and therefore the only correct reference. Reading a microphone or a single
    /// application's stream would miss everything else that was playing.
    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        if self.is_running() {
            return Ok(());
        }
        // `parecord`, not `pw-record`, and this is not a style preference — it is a measured bug.
        //
        // `pw-record --target=@DEFAULT_MONITOR@` produces a valid, correctly-formatted, **silent** file:
        // RMS 8 while audio was playing loudly enough for the microphone across the room to clip. It
        // does not error, it does not warn, it records the wrong node. Tried the sink's explicit monitor
        // name (`alsa_output...analog-stereo.monitor`) too — also silent. `parecord` on the same device
        // during the same playback gives RMS 347.
        //
        // The dangerous part was how convincing the first check looked: the file was the right length,
        // the right rate, the right channel count and the right sample width. Only its *contents* were
        // wrong, and nothing about "16 kHz mono s16, 5.9 seconds" reveals that. Verify a capture by its
        // energy, never by its header.
        let mut child = tokio::process::Command::new("parecord")
            .args([
                "--device=@DEFAULT_MONITOR@",
                "--rate=16000",
                "--channels=1",
                "--format=s16le",
                "--raw",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start the reference capture: {e}"))?;
        let mut out = child.stdout.take().ok_or("no stdout from parecord")?;
        self.running.store(true, std::sync::atomic::Ordering::Relaxed);
        let me = self.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match out.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => me.push(&buf[..n]).await,
                }
            }
            me.running.store(false, std::sync::atomic::Ordering::Relaxed);
            *me.reason.lock().await = Some("the reference capture stopped".into());
            let _ = child.kill().await;
            tracing::warn!("the playback reference capture ended; echo cancellation is unavailable");
        });
        tracing::info!("capturing the playback reference for echo cancellation");
        Ok(())
    }

    async fn push(&self, pcm: &[u8]) {
        let mut ring = self.ring.lock().await;
        ring.extend(pcm);
        while ring.len() > HISTORY_BYTES {
            ring.pop_front();
        }
    }

    /// The most recent `bytes` of played audio, oldest first. Shorter than asked for if that is all
    /// there is; empty when nothing is being captured.
    pub async fn recent(&self, bytes: usize) -> Vec<u8> {
        let ring = self.ring.lock().await;
        let take = bytes.min(ring.len());
        ring.iter().skip(ring.len() - take).copied().collect()
    }
}

/// Short-term energy envelope of s16le PCM, one value per [`ENV_HOP`] samples.
///
/// Delay is estimated on envelopes rather than on the waveform, and that choice is what makes it work
/// through a real room. The speaker's response and the room's reverberation change the waveform's phase
/// completely, so waveform correlation through a reverberant path is near zero — measured at 0.069 on a
/// real capture. The *envelope* — where the loud and quiet moments are — survives all of it, because
/// reverberation smears energy in time but does not move it.
pub fn envelope(pcm: &[u8]) -> Vec<f32> {
    let n = pcm.len() / 2 / ENV_HOP;
    (0..n)
        .map(|f| {
            let mut sum = 0f64;
            for i in 0..ENV_HOP {
                let j = (f * ENV_HOP + i) * 2;
                let s = i16::from_le_bytes([pcm[j], pcm[j + 1]]) as f64;
                sum += s * s;
            }
            ((sum / ENV_HOP as f64).sqrt()) as f32
        })
        .collect()
}

/// How far the microphone signal lags the reference, and how much to trust that.
///
/// Positive means the microphone is *behind* the reference, which is the only physically sensible
/// direction: sound has to be played, cross the room, be digitised by the ESP32-C3 and travel over
/// UDP before it arrives. Returns `None` when the two do not line up well enough to say — see
/// [`MIN_CONFIDENCE`], and note that refusing is the safe answer, because subtracting the played audio
/// at the wrong moment makes the recording worse rather than merely failing to improve it.
pub fn estimate_delay(reference: &[u8], mic: &[u8]) -> Option<(usize, f32)> {
    let env_a = envelope(reference);
    // Nothing playing means nothing to align to. Checked before correlating, not after.
    let energy = if env_a.is_empty() {
        0.0
    } else {
        (env_a.iter().map(|x| x * x).sum::<f32>() / env_a.len() as f32).sqrt()
    };
    if energy < MIN_REFERENCE_RMS {
        return None;
    }
    let a = normalise(&env_a);
    let b = normalise(&envelope(mic));
    if a.len() < MAX_LAG_FRAMES * 2 || b.len() < MAX_LAG_FRAMES * 2 {
        return None;
    }
    let mut best = (0usize, f32::MIN);
    for lag in 0..MAX_LAG_FRAMES.min(b.len().saturating_sub(1)) {
        let n = a.len().min(b.len() - lag);
        if n < MAX_LAG_FRAMES {
            break;
        }
        // `b` — the microphone — is advanced by `lag`, so a peak means the microphone caught up with
        // the reference after that many frames. The opposite indexing searches for the *reference*
        // lagging the microphone, which cannot physically happen: the audio has to be played before it
        // can be heard. Written the wrong way round first, and the tests caught it.
        let mut dot = 0f32;
        for i in 0..n {
            dot += a[i] * b[i + lag];
        }
        let r = dot / n as f32;
        if r > best.1 {
            best = (lag, r);
        }
    }
    if best.1 < MIN_CONFIDENCE {
        return None;
    }
    // A peak at the *top* of the search range is not a measurement, it is the search running out of
    // room — the true lag is probably outside the window, or there is no real correlation and the
    // maximum landed wherever the noise happened to be highest. Observed as a 980 ms lag against a
    // 1000 ms window with the speakers idle.
    //
    // The bottom of the range is **not** rejected. Zero lag is physically implausible for this system —
    // speaker, air, ESP converter and UDP cannot total nothing — but it is the correct answer whenever
    // the two signals genuinely coincide, and rejecting it broke exactly that case in the tests. A
    // spurious noise lock does not land preferentially at zero; it lands at the far edge, which is what
    // this guards.
    if best.0 >= MAX_LAG_FRAMES - 1 {
        return None;
    }
    Some((best.0 * ENV_HOP, best.1))
}

/// Zero mean, unit variance. Correlation has to be scale-free here: the reference is a digital signal at
/// whatever the volume slider says, and the microphone is that same audio after a speaker, a room and a
/// microphone whose gain we set ourselves. Their absolute levels have no relationship at all.
fn normalise(v: &[f32]) -> Vec<f32> {
    if v.is_empty() {
        return Vec::new();
    }
    let mean = v.iter().sum::<f32>() / v.len() as f32;
    let var = v.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / v.len() as f32;
    let sd = var.sqrt().max(1e-9);
    v.iter().map(|x| (x - mean) / sd).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    /// Speech-like: bursts of energy separated by quiet, which is what the envelope is measuring.
    fn bursty(frames: usize, seed: u64) -> Vec<i16> {
        let mut out = Vec::with_capacity(frames * ENV_HOP);
        let mut x = seed | 1;
        for f in 0..frames {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            let loud = (x >> 33) % 3 != 0;
            let amp = if loud { 6000.0 } else { 120.0 };
            for i in 0..ENV_HOP {
                let t = (f * ENV_HOP + i) as f32;
                out.push((amp * (t * 0.05).sin()) as i16);
            }
        }
        out
    }

    #[test]
    fn a_known_delay_is_recovered() {
        let signal = bursty(200, 7);
        let reference = pcm(&signal);
        // The microphone hears the same thing, 12 frames (240 ms) later.
        let lag_frames = 12;
        let mut delayed = vec![0i16; lag_frames * ENV_HOP];
        delayed.extend_from_slice(&signal);
        let mic = pcm(&delayed);
        let (samples, conf) = estimate_delay(&reference, &mic)
            .unwrap_or_else(|| panic!("no estimate at all"));
        // The estimator works in whole frames, so it can be one frame out either way.
        let got = samples / ENV_HOP;
        assert!(
            got.abs_diff(lag_frames) <= 1,
            "estimated {got} frames, expected {lag_frames} (confidence {conf:.2})"
        );
    }

    /// The reference and the microphone differ in level by a large, unknown factor — the volume slider
    /// on one side, our own firmware gain on the other. That must not affect the estimate.
    #[test]
    fn level_difference_does_not_affect_the_estimate() {
        let signal = bursty(200, 11);
        let reference = pcm(&signal);
        let lag_frames = 8;
        let mut delayed = vec![0i16; lag_frames * ENV_HOP];
        delayed.extend(signal.iter().map(|s| (*s as f32 * 0.02) as i16)); // 34 dB quieter
        let (samples, _) = estimate_delay(&reference, &pcm(&delayed)).expect("no estimate");
        assert!(samples / ENV_HOP <= lag_frames + 1);
    }

    /// **Refusing has to work.** Subtracting the played audio at the wrong offset damages the
    /// recording, so an unrelated microphone signal must produce no answer rather than a bad one.
    #[test]
    fn unrelated_signals_are_refused() {
        let reference = pcm(&bursty(200, 3));
        let mic = pcm(&bursty(200, 999_983));
        assert!(
            estimate_delay(&reference, &mic).is_none(),
            "two unrelated signals were given an alignment"
        );
    }

    #[test]
    fn silence_is_refused_rather_than_aligned_at_zero() {
        let reference = pcm(&bursty(200, 5));
        let mic = pcm(&vec![0i16; 200 * ENV_HOP]);
        assert!(estimate_delay(&reference, &mic).is_none());
    }

    #[test]
    fn too_little_audio_is_refused() {
        let short = pcm(&bursty(4, 1));
        assert!(estimate_delay(&short, &short).is_none());
    }

    #[test]
    fn the_envelope_tracks_loudness() {
        let quiet = envelope(&pcm(&vec![100i16; ENV_HOP * 3]));
        let loud = envelope(&pcm(&vec![10_000i16; ENV_HOP * 3]));
        assert_eq!(quiet.len(), 3);
        assert!(loud[0] > quiet[0] * 50.0, "{} vs {}", loud[0], quiet[0]);
    }
    /// **A silent reference must yield no alignment.** With the speakers idle there is no echo to align
    /// to, and correlating noise against noise produced a confident-looking 980 ms lag where playback
    /// measured 80 ms. A wrong alignment is worse than none: the filter subtracts audio from a moment it
    /// was never played.
    #[test]
    fn a_quiet_reference_is_refused_however_well_it_correlates() {
        // Identical signals — perfect correlation — but scaled to below the energy floor.
        let quiet: Vec<i16> = bursty(300, 4).iter().map(|s| (*s as f32 * 0.004) as i16).collect();
        let p = pcm(&quiet);
        assert!(
            estimate_delay(&p, &p).is_none(),
            "aligned to a reference quieter than the monitor's own noise floor"
        );
        // The same signal at a real playback level is accepted.
        assert!(estimate_delay(&pcm(&bursty(300, 4)), &pcm(&bursty(300, 4))).is_some());
    }

    /// A peak at the edge of the search window is the search running out of room, not a measurement.
    #[test]
    fn an_alignment_at_the_edge_of_the_range_is_refused() {
        let sig = bursty(300, 8);
        // Delay the microphone by more than the estimator can see.
        let mut far = vec![0i16; (MAX_LAG_FRAMES + 20) * ENV_HOP];
        far.extend_from_slice(&sig);
        assert!(
            estimate_delay(&pcm(&sig), &pcm(&far)).is_none(),
            "claimed an alignment for a lag outside its own search range"
        );
    }

    /// And a real, in-range delay still works — the guards must not block the case they exist for.
    #[test]
    fn an_in_range_delay_is_still_found() {
        let sig = bursty(300, 9);
        let mut delayed = vec![0i16; 10 * ENV_HOP];
        delayed.extend_from_slice(&sig);
        let (samples, _) = estimate_delay(&pcm(&sig), &pcm(&delayed)).expect("no estimate");
        assert!((samples / ENV_HOP).abs_diff(10) <= 1);
    }

}
