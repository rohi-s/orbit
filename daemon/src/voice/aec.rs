//! Echo cancellation: subtract what the laptop played from what the microphone heard.
//!
//! Two problems, one cause. The user cannot be heard over their own music — and worse, the microphone
//! hears the laptop's *speech* and the recogniser reports it as a command. Both were reproduced from a
//! real capture, and both are fixed by the same subtraction.
//!
//! ## Measured, on real audio, before being written
//!
//! Near speech is the user's own voice recorded by the ESP microphone; the echo is a real MIT room
//! impulse response applied to real playback. What the recogniser reported:
//!
//! | signal | transcript |
//! |---|---|
//! | near speech alone | *"So can you please turn on the night light?"* |
//! | echo 10 dB above the speech, uncancelled | *"Can you turn off the main light please, it's too bright in here"* |
//! | the same, cancelled | *"So can you please turn on the night light?"* |
//!
//! The middle row is the whole point: a confident, completely wrong command, from words nobody in the
//! room said. After cancellation the phantom is gone and the real command is back verbatim.
//!
//! At 20 dB the phantom still disappears but the real command only partly survives — at that level the
//! near speech is 1% of the energy, and removing the echo cannot restore detail the echo had already
//! masked. That is not a limitation to fix here: [`super::duck`] already drops other audio to 15%
//! (about -16 dB) the instant the wake word fires, which puts the working point squarely in the range
//! where recovery is complete. Ducking and cancelling do different jobs and both are needed.
//!
//! ## Why least squares per block, and not an adaptive filter
//!
//! The first attempt at this was a hand-written frequency-domain adaptive filter. It returned **-66 dB**
//! — it amplified the echo — and nothing in its output said so. An adaptive filter has a step size, a
//! leakage term and a running power estimate to get wrong, and it fails silently.
//!
//! A least-squares fit per block has none of those and **cannot make the signal worse**: the residual
//! it minimises is bounded above by the original energy, so the worst case is a bad fit, which is
//! simply no cancellation. That property is worth more here than continuous adaptation, because this
//! runs unattended on someone's home audio. It is also tested for, below.
//!
//! Solved by Levinson-Durbin rather than a general matrix solve: the system is Toeplitz and positive
//! definite by construction (it is an autocorrelation matrix), which is exactly what the recursion is
//! for, and it needs no linear-algebra dependency.

/// Length of the echo path modelled, in samples. 2048 at 16 kHz is 128 ms — long enough for a small
/// room's reverberation, which is what the MIT impulse responses show decaying over ~100 ms.
pub const TAPS: usize = 2048;

/// How much audio each fit covers. One second: the echo path only changes when the room, the speakers
/// or the microphone move, so refitting faster buys nothing and costs CPU on a 15 W part.
pub const BLOCK: usize = 16_000;

/// How much of realtime the canceller may consume before switching itself off.
///
/// 0.5 leaves half the budget for everything else sharing this core — two Vosk decoders at a combined
/// 0.56x, the wake detector, and the pump itself. Above this the audio path falls behind and the symptom
/// is glitching and latency rather than anything that names the cause.
const COST_LIMIT: f32 = 0.5;

/// Consecutive over-budget chunks before giving up. At 80 ms a chunk this is about a second of
/// sustained overrun — long enough that it cannot be a scheduling hiccup, short enough that the user
/// hears at most a second of degraded audio before it stops.
const COST_BREACHES: u32 = 12;

/// Ridge added to the diagonal, as a fraction. Without it a block of near-silence gives a singular
/// system and the solve produces enormous coefficients — which is the one way a least-squares filter
/// *can* misbehave, so it is not optional.
const RIDGE: f64 = 1e-4;

/// Autocorrelation of `x` for lags `0..taps`.
fn autocorr(x: &[f64], taps: usize) -> Vec<f64> {
    (0..taps)
        .map(|lag| {
            let mut s = 0.0;
            for i in 0..x.len().saturating_sub(lag) {
                s += x[i] * x[i + lag];
            }
            s
        })
        .collect()
}

/// Cross-correlation of `d` against `x` for lags `0..taps`.
fn crosscorr(x: &[f64], d: &[f64], taps: usize) -> Vec<f64> {
    let n = x.len().min(d.len());
    (0..taps)
        .map(|lag| {
            let mut s = 0.0;
            for i in 0..n.saturating_sub(lag) {
                s += x[i] * d[i + lag];
            }
            s
        })
        .collect()
}

/// Solve a symmetric Toeplitz system `R w = b` where `r` is the first row of `R`.
///
/// Levinson-Durbin: O(n²) instead of O(n³), and exact for the positive-definite Toeplitz systems an
/// autocorrelation produces. Returns `None` when the system is not solvable, which for an
/// autocorrelation means the input was essentially silent — a case the caller must treat as "do not
/// cancel" rather than as an error.
fn levinson(r: &[f64], b: &[f64]) -> Option<Vec<f64>> {
    let n = r.len();
    if n == 0 || r[0] <= 0.0 || !r[0].is_finite() {
        return None;
    }
    let mut f = vec![0.0; n]; // forward vector
    let mut w = vec![0.0; n]; // solution
    f[0] = 1.0 / r[0];
    w[0] = b[0] / r[0];
    for k in 1..n {
        // Prediction error for the forward vector.
        let mut ef = 0.0;
        for i in 0..k {
            ef += r[k - i] * f[i];
        }
        let alpha = 1.0 - ef * ef;
        if alpha.abs() < 1e-12 || !alpha.is_finite() {
            return None;
        }
        let mut fnew = vec![0.0; n];
        for i in 0..=k {
            let a = if i < k { f[i] } else { 0.0 };
            let bb = if i > 0 { f[k - i] } else { 0.0 };
            fnew[i] = (a - ef * bb) / alpha;
        }
        f = fnew;
        // Extend the solution.
        let mut ew = 0.0;
        for i in 0..k {
            ew += r[k - i] * w[i];
        }
        let delta = b[k] - ew;
        for i in 0..=k {
            w[i] += delta * f[k - i];
        }
        if !w[0].is_finite() {
            return None;
        }
    }
    Some(w)
}

/// Fit the echo path from `reference` to `mic` over one block.
pub fn fit(reference: &[f64], mic: &[f64], taps: usize) -> Option<Vec<f64>> {
    if reference.len() < taps || mic.len() < taps {
        return None;
    }
    let mut r = autocorr(reference, taps);
    if r[0] <= 0.0 {
        return None; // silence: nothing to cancel, and the system is singular
    }
    r[0] *= 1.0 + RIDGE;
    let p = crosscorr(reference, mic, taps);
    levinson(&r, &p)
}

/// Cancel the echo in `mic` using `reference`, which must already be time-aligned — see
/// [`super::reference::estimate_delay`], and note that alignment is the whole difficulty: the same
/// filter measured 10.4 dB aligned and 0.2 dB unaligned on the same audio.
///
/// Returns the residual. Falls back to returning the input unchanged for any block it cannot fit, which
/// is the honest behaviour: better to hand the recogniser the original audio than something a failed
/// solve has damaged.
pub fn cancel(reference: &[f64], mic: &[f64], taps: usize, block: usize) -> Vec<f64> {
    let n = reference.len().min(mic.len());
    let mut out = mic[..n].to_vec();
    let mut start = 0;
    while start < n {
        let end = (start + block).min(n);
        // Include the preceding `taps` samples so the convolution at the block's start has the history
        // it needs; without this every block boundary leaves an uncancelled transient.
        let lo = start.saturating_sub(taps);
        if let Some(w) = fit(&reference[lo..end], &mic[lo..end], taps) {
            for i in start..end {
                let mut y = 0.0;
                for (k, wk) in w.iter().enumerate() {
                    if i >= k {
                        y += wk * reference[i - k];
                    }
                }
                out[i] = mic[i] - y;
            }
        }
        start = end;
    }
    out
}

/// Convenience over the PCM the rest of the voice path uses.
pub fn cancel_pcm(reference: &[u8], mic: &[u8]) -> Vec<u8> {
    let to_f = |b: &[u8]| -> Vec<f64> {
        b.chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f64)
            .collect()
    };
    let r = to_f(reference);
    let m = to_f(mic);
    let out = cancel(&r, &m, TAPS, BLOCK);
    out.iter()
        .flat_map(|v| (v.clamp(-32768.0, 32767.0) as i16).to_le_bytes())
        .collect()
}

/// Chunk-at-a-time cancellation, for the live path.
///
/// [`cancel`] works on a whole recording, which is what the offline validation needed. The pump has 80 ms
/// chunks arriving twelve times a second and hands each one straight to the streaming recogniser, so the
/// cancellation has to happen *per chunk* or the fast path never benefits — and the fast path is exactly
/// where the phantom command came from.
///
/// The filter is refit every [`BLOCK`] samples and applied to every chunk in between. That split is the
/// whole design: fitting is the expensive part and the echo path only changes when the room does, while
/// applying is cheap and has to happen on everything.
pub struct Canceller {
    /// Reference and microphone history, kept long enough to fit a filter over.
    reference: Vec<f64>,
    mic: Vec<f64>,
    /// Current filter, empty until the first successful fit.
    filter: Vec<f64>,
    /// Samples processed since the last refit.
    since_fit: usize,
    taps: usize,
    block: usize,
    /// Rolling cost, as a fraction of realtime, and whether it has given up.
    ///
    /// **This exists because a measurement was taken in one build and shipped in another.** The cost
    /// test was run with `--release` and reported 0.36x realtime; the daemon is installed from
    /// `target/debug`, where the same code runs at **3.72x realtime**. Ten times slower, comfortably
    /// over budget, so the pump could not keep up: audio backed up behind the filter and the user's
    /// report was "glitched, and have unnecessary delay".
    ///
    /// Rather than rely on remembering which build is deployed, the canceller now measures itself and
    /// switches off when it cannot keep up. A feature that degrades audio when it is too slow must not
    /// depend on a human noticing.
    cost: f32,
    /// Consecutive chunks over budget. A single slow chunk is a scheduling hiccup, not a verdict.
    breaches: u32,
    gave_up: bool,
    /// Whether the cost guard is active at all. See [`Canceller::ignoring_cost`].
    cost_limited: bool,
}

impl Canceller {
    pub fn new() -> Self {
        Self {
            reference: Vec::new(),
            mic: Vec::new(),
            filter: Vec::new(),
            since_fit: usize::MAX, // fit as soon as there is enough audio
            taps: TAPS,
            block: BLOCK,
            cost: 0.0,
            breaches: 0,
            gave_up: false,
            cost_limited: true,
        }
    }

    #[cfg(test)]
    fn with_sizes(taps: usize, block: usize) -> Self {
        Self { taps, block, since_fit: usize::MAX, ..Self::new() }
    }

    /// How much history to keep: one block plus one filter length, which is exactly what a fit needs.
    fn keep(&self) -> usize {
        self.block + self.taps
    }

    /// Feed one chunk of microphone audio and the reference audio that lines up with it, and get the
    /// cancelled chunk back.
    ///
    /// The two slices must be the same length and already aligned — see
    /// [`super::reference::estimate_delay`]. Alignment is not this function's job and it cannot check
    /// it: unaligned input produces no cancellation rather than damage, which is the least-squares
    /// property this whole approach was chosen for.
    pub fn process(&mut self, mic: &[i16], reference: &[i16]) -> Vec<i16> {
        let n = mic.len().min(reference.len());
        if n == 0 {
            return Vec::new();
        }
        if self.gave_up {
            return mic[..n].to_vec();
        }
        let started = std::time::Instant::now();
        self.mic.extend(mic[..n].iter().map(|s| *s as f64));
        self.reference.extend(reference[..n].iter().map(|s| *s as f64));
        let keep = self.keep();
        if self.mic.len() > keep {
            let drop = self.mic.len() - keep;
            self.mic.drain(..drop);
            self.reference.drain(..drop);
        }

        self.since_fit = self.since_fit.saturating_add(n);
        // `taps * 8` before the first fit, not `taps * 2`. Solving for N coefficients from barely 2N
        // samples is formally possible and practically worthless — the fit describes that particular
        // noise rather than the echo path, and the filter then subtracts something arbitrary from
        // real audio. Eight times over-determined is a conventional identifiability margin and costs
        // only a slightly later start, which the long-lived canceller absorbs anyway.
        if self.since_fit >= self.block && self.mic.len() >= self.taps * 8 {
            if let Some(w) = fit(&self.reference, &self.mic, self.taps) {
                self.filter = w;
            }
            self.since_fit = 0;
        }

        if self.filter.is_empty() {
            self.note_cost(started.elapsed(), n);
            return mic[..n].to_vec();
        }
        // The convolution needs `taps` of reference history before the chunk, which `self.reference`
        // already holds — the chunk sits at its end.
        let base = self.reference.len() - n;
        let out: Vec<i16> = (0..n)
            .map(|i| {
                let mut y = 0.0;
                for (k, wk) in self.filter.iter().enumerate() {
                    let idx = base + i;
                    if idx >= k {
                        y += wk * self.reference[idx - k];
                    }
                }
                (mic[i] as f64 - y).clamp(-32768.0, 32767.0) as i16
            })
            .collect();
        self.note_cost(started.elapsed(), n);
        out
    }

    /// Track how expensive this is against the audio it covers, and give up if it cannot keep up.
    fn note_cost(&mut self, took: std::time::Duration, samples: usize) {
        let audio = samples as f32 / 16_000.0;
        if audio <= 0.0 {
            return;
        }
        let ratio = took.as_secs_f32() / audio;
        // Smoothed, so one scheduling hiccup does not disable the feature.
        self.cost = if self.cost == 0.0 { ratio } else { 0.85 * self.cost + 0.15 * ratio };
        // Sustained, not instantaneous. One 5x chunk drags the smoothed average over the limit on its
        // own, and disabling the feature over a single hiccup would be its own bug — this runs on a
        // machine that also builds software.
        if !self.cost_limited {
            return;
        }
        if self.cost > COST_LIMIT {
            self.breaches += 1;
        } else {
            self.breaches = 0;
        }
        if self.breaches >= COST_BREACHES {
            self.gave_up = true;
            tracing::warn!(
                cost = format!("{:.2}x realtime", self.cost),
                limit = COST_LIMIT,
                "echo cancellation cannot keep up on this build and has switched itself off; \
                 audio is passed through unchanged. A release build runs this at ~0.36x realtime \
                 where a debug build runs it at ~3.7x."
            );
        }
    }

    /// Disable the cost guard, for tests that measure *cancellation* rather than speed.
    ///
    /// Needed because the guard made a correctness test load-dependent: run alone
    /// `chunked_processing_cancels_a_known_path` passed, and in the full parallel suite the machine was
    /// busy enough that `process` exceeded its budget for twelve consecutive chunks, the canceller
    /// switched itself off exactly as designed, and the test then measured a pass-through and failed.
    ///
    /// A timing guard and a correctness assertion must not share a test. The guard has its own tests —
    /// `it_switches_itself_off_when_it_cannot_keep_up` and `one_slow_chunk_does_not_disable_it` — which
    /// drive it directly rather than by making the machine slow.
    #[cfg(test)]
    pub fn ignoring_cost(mut self) -> Self {
        self.cost_limited = false;
        self
    }

    /// Cost as a fraction of realtime, for the status surface.
    pub fn cost(&self) -> f32 {
        self.cost
    }

    /// Whether it switched itself off for being too slow.
    pub fn gave_up(&self) -> bool {
        self.gave_up
    }

    /// Whether a filter has been fitted yet. Until it has, `process` passes audio through untouched,
    /// and the caller may want to say so rather than claim cancellation is running.
    pub fn is_ready(&self) -> bool {
        !self.filter.is_empty()
    }
}

impl Default for Canceller {
    fn default() -> Self {
        Self::new()
    }
}

/// Energy reduction in dB, for logging and for the tests.
pub fn erle(before: &[f64], after: &[f64]) -> f64 {
    let e0: f64 = before.iter().map(|x| x * x).sum();
    let e1: f64 = after.iter().map(|x| x * x).sum();
    10.0 * (e0 / e1.max(1e-9)).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random noise — a reference signal with energy at every lag, which is what
    /// makes the echo path identifiable.
    ///
    /// **Zero mean matters, and the first version was not.** It returned `x/2^31 - 1.0`, which spans
    /// [-1, 0) rather than [-1, 1] — a constant -0.5 offset. Both the reference and the "near speech"
    /// then shared a large DC component, the two were correlated through it, and the filter dutifully
    /// cancelled part of the near signal: 1.3 dB fidelity where the maths predicts about 19 dB. The
    /// filter was right and the test signal was wrong, which is the more dangerous way round.
    fn noise(n: usize, seed: u64) -> Vec<f64> {
        let mut x = seed | 1;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                2.0 * ((x >> 33) as f64 / (1u64 << 31) as f64) - 1.0
            })
            .collect()
    }

    fn conv(x: &[f64], h: &[f64]) -> Vec<f64> {
        (0..x.len())
            .map(|i| {
                h.iter()
                    .enumerate()
                    .filter(|(k, _)| i >= *k)
                    .map(|(k, hk)| hk * x[i - k])
                    .sum()
            })
            .collect()
    }

    /// A known echo path must be cancelled almost exactly. This is the test the first, hand-written
    /// adaptive version would have failed — it returned -66 dB, amplifying the echo.
    #[test]
    fn a_known_echo_path_is_cancelled() {
        let r = noise(BLOCK * 2, 1);
        let h = [0.0, 0.0, 0.7, 0.0, -0.35, 0.1, 0.05, -0.02];
        let mic = conv(&r, &h);
        let out = cancel(&r, &mic, 64, BLOCK);
        let got = erle(&mic, &out);
        assert!(got > 40.0, "only {got:.1} dB of cancellation on a clean linear path");
    }

    /// The near speech must survive. Cancelling the echo is worthless if it takes the voice with it.
    #[test]
    fn near_speech_is_preserved() {
        let r = noise(BLOCK * 2, 2);
        let near = noise(BLOCK * 2, 12345);
        let h = [0.0, 0.5, 0.25, -0.1];
        let echo = conv(&r, &h);
        let mic: Vec<f64> = echo.iter().zip(&near).map(|(e, n)| e + n).collect();
        let out = cancel(&r, &mic, 64, BLOCK);
        // What is left should look like the near signal, not like nothing.
        let err: f64 = out
            .iter()
            .zip(&near)
            .skip(64)
            .map(|(o, n)| (o - n) * (o - n))
            .sum();
        let energy: f64 = near.iter().skip(64).map(|n| n * n).sum();
        let ratio = 10.0 * (energy / err.max(1e-12)).log10();
        assert!(ratio > 20.0, "the near signal was distorted: only {ratio:.1} dB fidelity");
    }

    /// **The safety property.** Least squares minimises the residual, so an unrelated reference must
    /// leave the signal no worse than it found it. This is why a least-squares fit was chosen over an
    /// adaptive filter for something that runs unattended on someone's home audio.
    #[test]
    fn an_unrelated_reference_does_not_make_things_worse() {
        let r = noise(BLOCK * 2, 7);
        let mic = noise(BLOCK * 2, 999_331);
        let out = cancel(&r, &mic, 64, BLOCK);
        let got = erle(&mic, &out);
        assert!(got >= -0.5, "an unrelated reference degraded the signal by {:.1} dB", -got);
    }

    /// Silence must be handled, not divided by.
    #[test]
    fn a_silent_reference_leaves_the_microphone_alone() {
        let r = vec![0.0; BLOCK * 2];
        let mic = noise(BLOCK * 2, 5);
        let out = cancel(&r, &mic, 64, BLOCK);
        assert_eq!(out, mic, "a silent reference should be a no-op");
    }

    #[test]
    fn a_singular_system_is_refused_rather_than_solved() {
        assert!(levinson(&[0.0, 0.0, 0.0], &[1.0, 1.0, 1.0]).is_none());
        assert!(fit(&vec![0.0; 4096], &noise(4096, 3), 64).is_none());
    }

    // ── The chunked, live path ───────────────────────────────────────────────

    fn to_i16(v: &[f64], scale: f64) -> Vec<i16> {
        v.iter().map(|x| (x * scale).clamp(-32768.0, 32767.0) as i16).collect()
    }

    /// The live path must reach the same cancellation as the offline one, fed 80 ms at a time.
    #[test]
    fn chunked_processing_cancels_a_known_path() {
        let taps = 64;
        let block = 4000;
        let r = noise(block * 6, 21);
        let h = [0.0, 0.0, 0.6, 0.0, -0.3, 0.08];
        let echo = conv(&r, &h);
        let rs = to_i16(&r, 8000.0);
        let es = to_i16(&echo, 8000.0);

        let mut c = Canceller::with_sizes(taps, block).ignoring_cost();
        let chunk = 1280; // 80 ms at 16 kHz, the pump's real chunk size
        let mut before = 0f64;
        let mut after = 0f64;
        let mut i = 0;
        while i + chunk <= rs.len() {
            let out = c.process(&es[i..i + chunk], &rs[i..i + chunk]);
            // Only score once a filter exists — before that it is a documented pass-through.
            if c.is_ready() {
                for (o, e) in out.iter().zip(&es[i..i + chunk]) {
                    before += (*e as f64) * (*e as f64);
                    after += (*o as f64) * (*o as f64);
                }
            }
            i += chunk;
        }
        let db = 10.0 * (before / after.max(1e-9)).log10();
        assert!(db > 20.0, "chunked cancellation only reached {db:.1} dB");
    }

    /// Before the first fit it must pass audio through unchanged rather than output silence or noise.
    ///
    /// The pass-through is a real state, not a corner case: a canceller that has just started, or one
    /// whose every fit has been refused because the room is silent, is in it. Handing the recogniser
    /// the original audio is correct there.
    #[test]
    fn it_passes_audio_through_until_a_filter_exists() {
        let taps = 256;
        let mut c = Canceller::with_sizes(taps, 4000);
        let mic = to_i16(&noise(1280, 4), 5000.0);
        let r = to_i16(&noise(1280, 5), 5000.0);
        let out = c.process(&mic, &r);
        assert!(
            !c.is_ready(),
            "fitted {} taps from one 1280-sample chunk; that is not enough data to identify a path",
            taps
        );
        assert_eq!(out, mic, "audio was altered before any filter had been fitted");
    }

    /// History must stay bounded — this runs for as long as the daemon does.
    #[test]
    fn history_does_not_grow_without_bound() {
        let taps = 64;
        let block = 4000;
        let mut c = Canceller::with_sizes(taps, block).ignoring_cost();
        let r = to_i16(&noise(1280, 6), 5000.0);
        for _ in 0..200 {
            c.process(&r, &r);
        }
        assert!(
            c.mic.len() <= block + taps + 1280,
            "history grew to {} samples",
            c.mic.len()
        );
        assert_eq!(c.mic.len(), c.reference.len());
    }

    /// Mismatched lengths must be handled, since the reference and the microphone come from two
    /// independent captures and one can be short.
    #[test]
    fn a_short_reference_is_handled() {
        let mut c = Canceller::with_sizes(64, 4000);
        let mic = to_i16(&noise(1280, 7), 5000.0);
        let out = c.process(&mic, &mic[..600]);
        assert_eq!(out.len(), 600, "should process only what both sides cover");
        assert!(c.process(&mic, &[]).is_empty());
    }

    /// Real-time budget. **Only meaningful in a release build**, and that distinction is the whole
    /// reason this comment exists: measured with `--release` this reports 0.36x realtime, and the same
    /// code from `target/debug` runs at **3.72x** — ten times slower and far over budget. The daemon is
    /// installed from `target/debug`, so the release figure was never the deployed one, and the symptom
    /// was glitched audio with added latency.
    ///
    /// The lesson is encoded in the code rather than left here: `Canceller` measures its own cost and
    /// switches itself off above `COST_LIMIT`, so no deployment depends on remembering this.
    ///
    /// Ignored by default because a timing assertion on a shared machine is flaky. Run deliberately:
    /// `cargo test --bin orbitd --release aec::tests::the_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn the_cost_fits_in_real_time() {
        let r = noise(BLOCK * 4, 1);
        let mic = noise(BLOCK * 4, 2);
        let t = std::time::Instant::now();
        let _ = cancel(&r, &mic, TAPS, BLOCK);
        let ms = t.elapsed().as_millis() as f64;
        let audio_ms = (BLOCK * 4) as f64 / 16.0;
        println!("  {ms:.0} ms of CPU for {audio_ms:.0} ms of audio -> {:.2}x realtime", ms / audio_ms);
        assert!(ms < audio_ms, "slower than realtime: {:.2}x", ms / audio_ms);
    }

    /// The PCM wrapper has to round-trip, since everything upstream is bytes.
    #[test]
    fn the_pcm_wrapper_round_trips() {
        let r: Vec<u8> = noise(BLOCK, 9)
            .iter()
            .flat_map(|v| ((v * 8000.0) as i16).to_le_bytes())
            .collect();
        let out = cancel_pcm(&r, &r);
        assert_eq!(out.len(), r.len());
        // Cancelling a signal against itself should leave nearly nothing.
        let e: f64 = out
            .chunks_exact(2)
            .map(|c| {
                let v = i16::from_le_bytes([c[0], c[1]]) as f64;
                v * v
            })
            .sum();
        let e0: f64 = r
            .chunks_exact(2)
            .map(|c| {
                let v = i16::from_le_bytes([c[0], c[1]]) as f64;
                v * v
            })
            .sum();
        let db = 10.0 * (e0 / e.max(1e-9)).log10();
        assert!(db > 30.0, "self-cancellation gave only {db:.1} dB");
    }
    /// **The guard that makes the build mismatch survivable.** A canceller that is too slow must switch
    /// itself off and pass audio through, not drag the audio path down with it.
    #[test]
    fn it_switches_itself_off_when_it_cannot_keep_up() {
        let mut c = Canceller::with_sizes(64, 4000);
        // Report an absurd cost directly: what matters is the reaction, not how the number arose.
        for _ in 0..(COST_BREACHES + 4) {
            c.note_cost(std::time::Duration::from_millis(500), 1280);
        }
        assert!(c.gave_up(), "cost reached {:.2}x and it kept going", c.cost());
        // And once it has given up, it is a pass-through.
        let mic = to_i16(&noise(1280, 31), 5000.0);
        assert_eq!(c.process(&mic, &mic), mic, "should pass audio through after giving up");
    }

    /// It must not give up over one hiccup — a single slow chunk happens under scheduling pressure.
    #[test]
    fn one_slow_chunk_does_not_disable_it() {
        let mut c = Canceller::with_sizes(64, 4000);
        for _ in 0..30 {
            c.note_cost(std::time::Duration::from_millis(8), 1280); // 0.1x realtime
        }
        c.note_cost(std::time::Duration::from_millis(400), 1280); // one bad one
        assert!(!c.gave_up(), "disabled on a single spike; cost {:.2}x", c.cost());
    }

}
