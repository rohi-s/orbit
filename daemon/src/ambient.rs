//! Sound-reactive ambient lighting — T26.
//!
//! What the laptop is *playing* drives the strip. Audio comes from the output monitor, so nothing
//! acoustic is involved: headphones in, the lights still follow the music.
//!
//! ## Why this is not the same as WLED's sound-reactive mode
//!
//! The PCB behind the monitor has an INMP441 microphone, and WLED's AudioReactive usermod already
//! uses it. That listens to the *room*, which on a desk means it responds to typing, speech and the
//! fan as much as to music, and cannot tell them apart. Useful, but a different feature.
//!
//! This one is silent-proof and knows exactly what it is reacting to. Both can exist; they simply
//! answer different questions.
//!
//! ## Shape
//!
//! `pw-record` → `tools/orbit-ambient.py` → this module → a held HyperHDR connection.
//!
//! The FFT lives in the sidecar because numpy is the right tool and §1.2a's position is that a
//! dependency has to earn its place — an FFT crate plus a colour-mapping implementation in Rust
//! would be more code doing the same arithmetic less legibly. The daemon keeps ownership of
//! HyperHDR, so there is still exactly one thing talking to the lights.

//! ## Three modes, because they answer different questions
//!
//! [`Mode::Perimeter`] lights the whole strip, split by which side of the *screen* each pixel is on —
//! a wash all the way round the monitor that leans left or right with the mix. [`Mode::EdgeVu`] uses
//! only the two vertical edges, each one a meter climbing from the bottom with its own channel, and
//! leaves the top and bottom runs dark. [`Mode::Screen`] is not sound at all: every LED takes the
//! colour of the part of the *picture* it sits next to, which is bias lighting in the original sense.
//!
//! All three depend entirely on `docs/LED_STRIP_LAYOUT.md` being right: the strip enters the frame on
//! the bottom right, so the middle of the index range is not the middle of the screen, and the two
//! vertical edges run in opposite index directions. The mappings themselves live in
//! [`crate::integration::wled`] — this module only chooses between them and drives the clock.
//!
//! The mode is read per frame rather than captured at start, so switching it takes effect on the next
//! frame without restarting the capture pipeline. That matters more than it sounds: restarting means
//! respawning `parec`, and the point of picking a mode is to compare them.
//!
//! ## Two capture families, and why a mode switch sometimes *does* restart capture
//!
//! [`Mode::Perimeter`] and [`Mode::EdgeVu`] read the audio monitor; [`Mode::Screen`] reads a
//! Mutter ScreenCast of a monitor. Those are different processes reading different devices, so
//! switching *within* a family is free — the atomic is re-read on the next frame and nothing is
//! respawned — while switching *across* families has to stop one capture and start the other. There
//! is no honest way around that: nothing about `parec` can produce pixels. [`Mode::family`] is what
//! makes the distinction explicit, and [`Ambient::switch_mode`] is the only place a restart happens,
//! so a mode change can never leave two captures running at once.
//!
//! ## Screen mode: why the engine keeps its own clock
//!
//! Mutter sends a buffer when the screen *changes*, not on a timer. Measured on this machine
//! (i5-8350U/UHD 620, capturing 1920x1080 on HDMI-1, 20 s samples): **4.6 fps** against an idle
//! desktop and **30.7 fps** against an animating window. A consumer that treated "a frame arrived"
//! as its clock would therefore send nothing at all while the picture held still — and WLED reverts
//! to its own effect [`crate::integration::wled`]'s `HOLD_SECS` (2 s) after the last realtime packet,
//! so a still screen would visibly drop the bias lighting.
//!
//! So the engine ticks at [`SCREEN_FPS`] and re-reads the *newest* frame each tick, resending the
//! same picture when nothing has changed. The reader task and the ticker are separate for exactly
//! that reason: the reader must never make the sender wait, and the sender must never make the
//! reader drop frames it has already paid for.

use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::sync::Mutex;

use crate::integration::light::Light;
use crate::integration::wled::{detect_border, screen_pixels_bordered, BorderTracker, ScreenGrid};
use crate::stream::pipeline;
use crate::stream::screencast::{CursorMode, Session as ScreenCast, Target};

/// How long the strip may refuse frames before the ambient session gives up.
///
/// **Time, not a frame count, and that distinction was found by testing rather than reasoning.** The first
/// version tolerated 30 consecutive failed writes, sized against a frame rate of "about 10 a second". The
/// engine actually runs at **20** — measured at 400 frames per 20 seconds — so 30 frames was 1.5 seconds of
/// tolerance, and a deliberately induced 6-second outage (packets to the strip blackholed, then restored)
/// ended the session exactly as the old code was written to. The lights went out and stayed out, which is
/// the very bug the retry was added to fix.
///
/// A count is the wrong unit regardless of the number chosen: it silently changes meaning the moment the
/// frame rate does, and the thing anyone actually reasons about is "how long may the strip be unreachable
/// before we let go of it". Fifteen seconds is comfortably longer than a Wi-Fi hiccup or an access-point
/// roam on this strip — measured stalls have been single-digit seconds — and short enough that a strip
/// genuinely off the network releases the lights promptly rather than being held by a dead session.
const WRITE_GRACE: std::time::Duration = std::time::Duration::from_secs(15);


/// A reported level at or below this counts as silence.
///
/// Not zero: the engine's release curve tails off asymptotically, so waiting for an exact zero would
/// leave the strip lit at an invisible level for several seconds.
const QUIET_LEVEL: u8 = 3;

/// How long it must stay quiet before the strip is handed back.
///
/// Long enough to sit through a gap between tracks or a beat of silence in a mix, so the lighting
/// does not visibly switch modes during a song.
const QUIET_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);

/// How long `stop()` waits for the engine to actually be gone.
///
/// This constant is the fix for a real bug: `ambient off` followed straight away by `ambient on`
/// answered "ambient audio is already running". `stop()` only set a flag, and the loop noticed it on
/// the sidecar's *next line* — so for up to a frame the engine was still marked running and `start()`
/// refused. A couple of seconds' wait worked, which is the worst kind of bug: it looks like the user
/// pressed the button wrong.
///
/// Two seconds is generous for what it waits on. The loops now select on a [`tokio::sync::Notify`] as
/// well as on their input, so a stop is noticed immediately rather than on the next frame, and the
/// wait exists only to cover the tail — closing the light stream, killing the sidecar, reaping the
/// GStreamer child. It is a *bound*, not a delay: `await_stopped` returns as soon as the flag clears.
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The rate screen mode sends frames to the strip.
///
/// Not the rate frames *arrive* — see the module note. Twenty is the audio engine's measured rate
/// (400 frames per 20 seconds), so both families load the strip's Wi-Fi identically and `WRITE_GRACE`
/// keeps meaning the same thing in both. It is also comfortably inside the strip's own budget: a
/// 99-pixel DRGB frame is 299 bytes, so this is 6 kB/s.
const SCREEN_FPS: u32 = 20;

const SCREEN_TICK: std::time::Duration =
    std::time::Duration::from_micros(1_000_000 / SCREEN_FPS as u64);

/// HyperHDR's `smoothing.stiffness`, its shipped default and the value in the user's own database.
///
/// ## What this actually is, and how that was established
///
/// Screen mode used to smooth exponentially — one coefficient per channel, `v += (target - v) * k` —
/// with a hard slew clamp bolted on top. Both were **approximations of HyperHDR made from the
/// parameter names**, and both were wrong, in the specific way the user reported: "sudden changes
/// needs to be smoothen out, like a video playing, where someone is walking and backgorund has
/// multiple color, the strip reacts way too much."
///
/// So this is no longer an approximation. It is a port of
/// `InfiniteHybridRgbInterpolator::updateCurrentColors` read out of HyperHDR's source at tag
/// `v22.0.0.0beta2` — the exact build installed on this machine (`hyperhdr-22.0.0~44~beta2`), so the
/// code read is the code that produced the behaviour the user liked. The algorithm is byte-identical
/// on today's master; the only change since beta2 is the timestamp fields moving from `float` to
/// `long long`, which is a precision fix and not a behaviour change.
///
/// It is a **genuine spring-damper**, not a filter wearing spring-shaped parameter names:
///
/// ```text
/// acc = stiffness * (target - current) - damping * velocity
/// velocity += acc * dt          // velocity first,
/// current  += velocity * dt     // then position from the NEW velocity
/// ```
///
/// ## Why a spring and an exponential filter are not two settings of one thing
///
/// This is the whole reason the complaint could not be fixed by tuning the old constant. An
/// exponential filter has one knob and applies it to *everything*: a coefficient small enough to
/// absorb the flicker of a subject crossing a multicoloured background is also small enough to make
/// the strip visibly trail the picture — and "not real time" is a complaint already on the record
/// about this same mode. There is no value that does both, so every setting was a choice of which
/// report to reopen.
///
/// A spring is a second-order system, and that extra order is the point: the output has *momentum*.
/// Position cannot jump, because only acceleration is driven directly, so the output is smooth by
/// construction — it physically cannot reverse direction in one frame the way an exponential filter
/// tracking a noisy target does. That is what "reacts way too much" looks like on a wall: not large
/// excursions so much as rapid direction changes. Meanwhile a sustained move builds velocity and the
/// spring keeps up. Jitter rejection and motion tracking stop competing for one knob.
///
/// Measured, on a synthesised walk-across-colour-bands whose raw target jitters 17.1 counts a tick
/// (`tools/screen-smoothing-probe.py`, which replays one identical target stream through both
/// filters so the filter is the only difference): frame-to-frame jitter falls **13.6 -> 9.2 counts,
/// 32% calmer**, and its standard deviation **13.8 -> 7.9**, which is the bigger number of the two —
/// the old filter's jitter was not just larger but far more erratic.
///
/// ## Where 150 and 26 come from
///
/// Both are HyperHDR's shipped defaults, and every value in the user's `smoothing` row was still the
/// default, so these are the numbers behind the look being asked for. They are worth reading rather
/// than merely copying:
///
/// * natural frequency `sqrt(150) = 12.25 rad/s`, about **1.95 Hz** — so the spring's own timescale
///   is slower than the 20 Hz frame rate by a factor of ten, which is why single-frame noise moves it
///   so little.
/// * damping ratio `zeta = damping / (2 * sqrt(stiffness)) = 26 / 24.49 = `**`1.06`** — marginally
///   *overdamped*. Deliberate, and the reason this is pleasant on a light strip rather than merely
///   smooth: an underdamped spring would overshoot and ring, and a colour that visibly bounces past
///   its target and back reads as a fault. Just over 1.0 buys "no overshoot" for the smallest
///   possible cost in approach speed.
/// * poles at `(-26 +/- sqrt(676 - 600)) / 2`, so `-8.64` and `-17.36`: the slow one dominates, giving
///   a dominant time constant of `1/8.64 = 116 ms`.
///
/// [`SCREEN_STIFFNESS_ENV`] and [`SCREEN_DAMPING_ENV`] make both adjustable without a rebuild, since
/// which point on the calm/prompt curve is *right* is taste and cannot be settled by measurement.
const SCREEN_STIFFNESS: f32 = 150.0;

/// HyperHDR's `smoothing.damping`. See [`SCREEN_STIFFNESS`] for both values and the damping ratio.
const SCREEN_DAMPING: f32 = 26.0;

/// The largest integration step taken, in milliseconds — HyperHDR's `updateFrequency` of 50 Hz.
///
/// ## Why this exists at all, when the source integrates with the real `dt`
///
/// HyperHDR drives its interpolator from a `QTimer` at `1000/updateFrequency = 20 ms`
/// (`LedDevice::startRefreshTimer`, whose timeout reaches `InfiniteSmoothing::updateLeds`), and
/// `updateCurrentColors` then integrates with the *measured* elapsed time, not the nominal interval.
/// So 50 Hz is both a real timer and, in practice, the step size the coefficients were tuned against.
///
/// Orbit's loop ticks at [`SCREEN_FPS`] = 20, so its natural `dt` is **50 ms**, and a spring
/// integrated at a step its parameters were not chosen for is a different spring. Semi-implicit Euler
/// is stable here but not *accurate* here: one step moves about `k * dt^2` of a full-scale error, so
/// `150 * 0.05^2 = 0.375` at 50 ms against `150 * 0.02^2 = 0.06` at 20 ms — a single step six times
/// larger.
///
/// Measured end to end on a black-to-white cut, first frame sent (`tools/screen-smoothing-probe.py`):
/// integrating one 50 ms step moves **96 counts**, three 16.7 ms sub-steps move **46**, and the exact
/// continuous solution is **32**. So the naive choice triples the first-frame excursion — the
/// over-reaction the user is complaining about, reintroduced by the integrator rather than by the
/// algorithm.
///
/// So each tick's real `dt` is split into `ceil(dt / 20 ms)` equal sub-steps. At 20 fps that is three
/// steps of 16.7 ms; if a tick runs long it becomes four, and the sub-steps stay at or under the rate
/// the constants belong to. The real elapsed time is still what gets integrated — irregular arrival is
/// *absorbed*, exactly as the source does it, not quantised away.
///
/// Note the target is HyperHDR's 20 ms discretisation and deliberately **not** the exact ODE, even
/// though finer sub-steps are nearly free. The 46 is what the user's own installation was doing and
/// liked; 32 would be a *more correct* spring and a different-feeling one, and "more correct than the
/// thing being ported" is how the previous two attempts at this feature went wrong.
const SCREEN_SUBSTEP_MS: f32 = 20.0;

/// The ceiling on one tick's integrated time, in milliseconds — `std::clamp(..., 0.001f, 100.0f)`
/// from `updateCurrentColors`, kept because it is load-bearing rather than defensive.
///
/// A stall — a Wi-Fi retry, the laptop suspending, the scheduler losing the task — produces a `dt` of
/// seconds. Fed to a spring that is a lurch to the target and, worse, a huge accumulated velocity that
/// then overshoots. Capping the integrated time means a stall is followed by the strip easing in from
/// wherever it was, which is the graceful failure. Orbit needs this *more* than HyperHDR does: the
/// strip at the other end is on Wi-Fi that stalls about one request in three.
const SCREEN_DT_CAP_MS: f32 = 100.0;

/// The two thresholds that let a colour formally arrive, from `updateCurrentColors`.
///
/// A spring approaches its target asymptotically and so never actually reaches it. Without an explicit
/// finish test the velocity never becomes zero, every LED is forever a hair off target, and the engine
/// has no state in which it could ever say it is done. HyperHDR's literals, and the odd-looking
/// `/ 10.f` is in the source exactly like that: `0.0013732906f / 10.f`, which is `1/255` scaled — about
/// **1/28 of a single 8-bit count**, so this snaps only when the difference is far below anything the
/// strip could display.
const SCREEN_FINISH_DIFF: f32 = 0.0013732906 / 10.0;

/// The velocity half of the finish test. Both conditions are required: a colour passing *through* its
/// target at speed has a tiny difference but must not be frozen there.
const SCREEN_FINISH_VEL: f32 = 0.0005;

/// Overrides for [`SCREEN_STIFFNESS`] and [`SCREEN_DAMPING`], in the same spirit as
/// `ORBIT_SCREEN_GAMMA`: the shape of the smoothing is settled by the port, but *where on the
/// calm-versus-prompt curve* the user wants to sit is taste, and taste should not need a rebuild.
///
/// Useful starting points, all measured with `tools/screen-smoothing-probe.py --sweep`: raising
/// stiffness toward 300 keeps the damping ratio sensible only if damping rises with it — the ratio is
/// `damping / (2 * sqrt(stiffness))`, so 300 wants a damping near 35 to stay just overdamped. Lowering
/// stiffness to 100 with damping 26 gives `zeta = 1.30`, calmer and slower.
const SCREEN_STIFFNESS_ENV: &str = "ORBIT_SCREEN_STIFFNESS";

/// See [`SCREEN_STIFFNESS_ENV`].
const SCREEN_DAMPING_ENV: &str = "ORBIT_SCREEN_DAMPING";

/// Resolved once, for the same reason `SCREEN_GAMMA` is: a `parse` per frame is 20 allocations a
/// second for something that cannot change while the process runs, and a bad value must mean the
/// default *loudly* rather than silently meaning zero — a stiffness of 0 is a strip that never moves.
static SCREEN_SPRING: std::sync::LazyLock<(f32, f32)> = std::sync::LazyLock::new(|| {
    fn read(name: &str, default: f32) -> f32 {
        match std::env::var(name) {
            Err(_) => default,
            Ok(raw) => match raw.trim().parse::<f32>() {
                // The source's own floor is 0.1 on both (`setSpringiness`), and the schema's ceiling
                // is 1000. Outside that is not a taste, it is a typo.
                Ok(v) if v >= 0.1 && v <= 1000.0 => v,
                _ => {
                    tracing::warn!(value = %raw, default, "{name} is not in [0.1, 1000]; using the default");
                    default
                }
            },
        }
    }
    let k = read(SCREEN_STIFFNESS_ENV, SCREEN_STIFFNESS);
    let c = read(SCREEN_DAMPING_ENV, SCREEN_DAMPING);
    if k != SCREEN_STIFFNESS || c != SCREEN_DAMPING {
        tracing::info!(
            stiffness = k,
            damping = c,
            zeta = c / (2.0 * k.sqrt()),
            "screen smoothing overridden from the environment"
        );
    }
    (k, c)
});

/// HyperHDR's `InfiniteHybridRgbInterpolator`, ported.
///
/// State is one position and one velocity per LED per channel, exactly as `_currentColorsRGB` and
/// `_velocitiesRGB` are in the source. Colours are `0..=1` and not 0-255 counts, also as in the
/// source: the spring itself is scale-invariant, but the finish thresholds and the `1.0` ceiling are
/// not, so working in the source's units is what lets its literals be copied without rescaling.
///
/// ## Which side of the gamma this belongs on
///
/// After it, on the encoded values — the same bytes the old exponential filter smoothed. This is not
/// an assumption: `CoreInfiniteEngine::incomingColors` calls
/// `_processing->applyyAllProcessingSteps(_ledBuffer)` and *then* hands the result to
/// `_smoothing->incomingColors(...)`, whose parameter is named `nonlinearRgbColors`, and the step list
/// inside `applyyAllProcessingSteps` is `srgbLinearToNonlinear` -> `applyUserGamma` ->
/// `applyMinimalBacklight`. So HyperHDR springs on gamma-encoded, backlight-floored values, and
/// Orbit's pipeline (average in linear light, encode, gamma 1.5, floor) ends in exactly those.
///
/// Worth stating because it is the kind of detail that silently changes the result: gamma 1.5 is not a
/// linear map, so springing on the other side of it would make the same coefficients approach dark
/// colours at a different rate than bright ones, and the tuning would no longer be the tuning.
///
/// [`Self::advance`] is a pure function of (previous state, target, dt) — no clock, no I/O — so the
/// tests below exercise it without a strip or a screen.
struct ScreenSpring {
    /// Position, `0..=1` per channel. This is what gets sent.
    current: Vec<[f32; 3]>,
    /// Velocity, in units of full-scale per second.
    velocity: Vec<[f32; 3]>,
    stiffness: f32,
    damping: f32,
    /// True when every LED has met both finish thresholds, mirroring `_isAnimationComplete`.
    settled: bool,
}

impl ScreenSpring {
    fn new(leds: usize) -> Self {
        let (stiffness, damping) = *SCREEN_SPRING;
        Self {
            current: vec![[0.0; 3]; leds],
            velocity: vec![[0.0; 3]; leds],
            stiffness,
            damping,
            settled: true,
        }
    }

    /// Integrate toward `target` over `dt`.
    ///
    /// `target` is the reduction's output in counts; it is divided by 255 here rather than by the
    /// caller so the interpolator owns the whole units question.
    fn advance(&mut self, target: &[[u8; 3]], dt: std::time::Duration) {
        // A changed LED count is a re-layout, not a colour change: there is no meaningful previous
        // position to spring from, so seed and stop. `setTargetColors` does the same on a size
        // mismatch — assigns the target straight to current, zeroes the velocities, and reports the
        // animation complete.
        if self.current.len() != target.len() {
            self.current = target.iter().map(|p| [unit(p[0]), unit(p[1]), unit(p[2])]).collect();
            self.velocity = vec![[0.0; 3]; target.len()];
            self.settled = true;
            return;
        }

        let total = (dt.as_secs_f32() * 1000.0).clamp(0.001, SCREEN_DT_CAP_MS);
        let steps = (total / SCREEN_SUBSTEP_MS).ceil().max(1.0);
        let h = (total / steps) / 1000.0; // seconds, and at or under the tuned 20 ms
        let mut settled = true;

        for _ in 0..steps as u32 {
            for (led, (cur, vel)) in self.current.iter_mut().zip(self.velocity.iter_mut()).enumerate()
            {
                let tgt = target[led];
                let diff = [
                    unit(tgt[0]) - cur[0],
                    unit(tgt[1]) - cur[1],
                    unit(tgt[2]) - cur[2],
                ];
                // The finish test is per LED over the whole colour, not per channel — `maxelem` of
                // the `float3` in the source. So a colour arrives as a colour: two settled channels
                // do not get frozen while the third is still moving, which would drag the hue.
                let far = diff.iter().fold(0.0f32, |m, d| m.max(d.abs()));
                let fast = vel.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                if far < SCREEN_FINISH_DIFF && fast < SCREEN_FINISH_VEL {
                    *cur = [unit(tgt[0]), unit(tgt[1]), unit(tgt[2])];
                    *vel = [0.0; 3];
                    continue;
                }
                settled = false;
                for c in 0..3 {
                    let acc = self.stiffness * diff[c] - self.damping * vel[c];
                    // Semi-implicit (symplectic) Euler: velocity is advanced first and position uses
                    // the *new* velocity. Not interchangeable with the explicit form — explicit Euler
                    // at this stiffness gains energy every step and rings or diverges, whereas this
                    // ordering is what makes the integrator stable at these coefficients.
                    vel[c] += acc * h;
                    cur[c] += vel[c] * h;
                    // Hitting a rail kills that channel's velocity. Without this a colour pinned at
                    // white keeps accumulating speed it cannot spend, then fires it off in the wrong
                    // direction the moment the target releases — classic integrator wind-up, and very
                    // visible as a flick of the wrong colour after a bright scene ends.
                    if cur[c] < 0.0 || cur[c] > 1.0 {
                        vel[c] = 0.0;
                        cur[c] = cur[c].clamp(0.0, 1.0);
                    }
                }
            }
        }
        self.settled = settled;
    }

    /// The current position as the bytes to send.
    fn write_into(&self, out: &mut [[u8; 3]]) {
        for (o, cur) in out.iter_mut().zip(self.current.iter()) {
            for c in 0..3 {
                o[c] = (cur[c] * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Counts to the interpolator's `0..=1`.
///
/// A free function rather than a method because [`ScreenSpring::advance`] needs it on the target
/// while it already holds a mutable borrow of the spring's own state.
#[inline]
fn unit(v: u8) -> f32 {
    v as f32 / 255.0
}

/// How long after the last delivered frame the engine still counts as *live*.
///
/// The phone's source selector needs to distinguish "ambient is running" from "ambient is actually
/// driving the strip", and those come apart in two ordinary ways: the audio path releases the strip
/// after [`QUIET_GRACE`] of silence, and either path may be inside [`WRITE_GRACE`] with the strip
/// refusing every frame. In both cases the engine is running and the strip is showing its own effect,
/// so reporting "music is driving the strip" would be a lie.
///
/// Three ticks of the slower family (20 fps → 150 ms) would be too tight to survive one Wi-Fi stall,
/// and anything above the audio path's 1.5 s quiet grace could not tell silence from playing. 1200 ms
/// sits between the two.
const LIVE_FRESH: std::time::Duration = std::time::Duration::from_millis(1200);

/// Which connector screen mode captures, overriding the automatic choice.
///
/// The automatic choice is `capability::compositor::screen_capture_order`'s first entry: an **active
/// external** display if there is one, then the built-in panel. That ordering is the answer to "which
/// screen is the strip behind", and it is right in every layout this desk actually has.
///
/// This variable exists for the layout it cannot know about: two external monitors, with the strip
/// behind a specific one. It is checked against the *live* connector list rather than a boot-time
/// snapshot, so a name that is valid only when a dock is attached fails with a reason that names the
/// dock's absence rather than a typo.
const MONITOR_ENV: &str = "ORBIT_SCREEN_MONITOR";

/// What the engine captures, which decides which process has to be running.
///
/// Named rather than inferred from the mode at each use, because the one thing that must never happen
/// is two captures at once — see the module note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// `tools/orbit-ambient.py` over the default sink's monitor.
    Audio,
    /// A Mutter ScreenCast of one monitor, downsampled by GStreamer.
    Screen,
}

/// Which pixels an ambient frame is painted onto, and what drives them.
///
/// Kept as an enum with stable string names rather than a bool: these names go out over D-Bus and into
/// `~/.config/orbit/ambient.json`, so adding a mode must not break either. Adding [`Mode::Screen`] was
/// the test of that promise and it cost nothing — the file is read field by field, the new name is new
/// so no old file can contain it, and an old file naming `perimeter` still restores `perimeter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// The whole strip, left-of-screen pixels following the left channel.
    #[default]
    Perimeter,
    /// The two vertical edges only, each a meter growing up from the bottom.
    EdgeVu,
    /// The whole strip dimly lit, with a bright region whose *position* is set by where the energy is
    /// in the spectrum — bass at the bottom, treble along the top. Stereo split kept.
    Spectrum,
    /// Every LED takes the colour of the part of the screen it sits next to.
    Screen,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Perimeter => "perimeter",
            Mode::EdgeVu => "edge",
            Mode::Spectrum => "spectrum",
            Mode::Screen => "screen",
        }
    }

    /// Parse a mode name. `None` for anything unrecognised — a typo must not silently select a mode.
    ///
    /// The aliases exist because the two obvious things to type for the second mode are "edge" and
    /// "vu", and there is no reason to make someone guess which was chosen. Screen mode gets the same
    /// treatment: "bias" and "follow" are what this feature is called in the room it lives in.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "perimeter" | "whole" | "all" | "halves" => Some(Mode::Perimeter),
            "edge" | "edges" | "vu" | "edge-vu" | "edgevu" => Some(Mode::EdgeVu),
            // "hertz" is in here because it is the word the request used, and somebody coming back to
            // this feature months later will type what they called it.
            "spectrum" | "hertz" | "freq" | "frequency" | "focus" => Some(Mode::Spectrum),
            "screen" | "display" | "bias" | "follow" | "follow-screen" | "video" => {
                Some(Mode::Screen)
            }
            _ => None,
        }
    }

    /// Every name a user may type, for error messages and help text.
    pub fn names() -> &'static str {
        "perimeter | edge | spectrum | screen"
    }

    /// What this mode has to capture. See [`Family`].
    pub fn family(self) -> Family {
        match self {
            Mode::Perimeter | Mode::EdgeVu | Mode::Spectrum => Family::Audio,
            Mode::Screen => Family::Screen,
        }
    }

    fn from_u8(v: u8) -> Self {
        // Anything unexpected is the default rather than a panic: this crosses an atomic, and a wrong
        // byte should cost the user the mode they picked, not the lighting.
        match v {
            1 => Mode::EdgeVu,
            2 => Mode::Screen,
            3 => Mode::Spectrum,
            _ => Mode::Perimeter,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Mode::Perimeter => 0,
            Mode::EdgeVu => 1,
            Mode::Screen => 2,
            // Appended rather than inserted: this number is persisted in the preference file, so
            // renumbering the existing modes would silently change what a saved setting means.
            Mode::Spectrum => 3,
        }
    }

    /// What the mode does, in the words the status output uses.
    pub fn describe(self) -> &'static str {
        match self {
            Mode::Perimeter => "the whole strip is lit; the 50 LEDs on the left of the screen \
                                (indices 45-94) follow the left audio channel and the 49 on the right \
                                (0-44 and 95-98) follow the right",
            Mode::EdgeVu => "only the two vertical edges are lit — right edge (indices 12-29, climbing \
                             upward) for the right channel, left edge (78 down to 61) for the left, \
                             each a meter growing from the bottom of the screen. The top and bottom \
                             runs are dark.",
            Mode::Spectrum => "the whole strip is dimly lit and a bright region rides the spectrum — \
                               bass at the bottom runs, mids on the two side edges, treble along the \
                               top. Position carries the frequency, brightness carries the focus, and \
                               the stereo split is kept: the left half follows the left channel.",
            Mode::Screen => "no sound is involved: each LED takes the average colour of the band of \
                             screen it sits next to — 15% of the height for the top and bottom runs, \
                             5% of the width for the two edges, which are HyperHDR's own depths. The \
                             average is taken in linear light and then put through a gamma of 1.5, \
                             because averaging the gamma-encoded bytes instead is what made this look \
                             washed out (set ORBIT_SCREEN_GAMMA to taste; lower is brighter and \
                             flatter). An external display is preferred over the laptop panel \
                             whenever one is switched on, re-checked whenever the layout changes. The \
                             picture is downsampled to a 96x54 grid and sent at 20 fps whether or not \
                             the screen changed — Mutter only emits a frame on damage, and the strip \
                             reverts to its own effect 2s after the last packet. Motion is smoothed \
                             by a port of HyperHDR's own HybridRgbInterpolator: a spring-damper \
                             (stiffness 150, damping 26, so just overdamped — it tracks sustained \
                             motion while absorbing single-frame jitter, which an exponential filter \
                             cannot do at any setting). Set ORBIT_SCREEN_STIFFNESS and \
                             ORBIT_SCREEN_DAMPING to taste; softer is calmer and slower, and damping \
                             should stay near 2*sqrt(stiffness) or the colours will overshoot.",
        }
    }
}

pub struct Ambient {
    light: Arc<Light>,
    script: std::path::PathBuf,
    running: AtomicBool,
    /// Read once per frame, so a change applies without restarting capture.
    mode: AtomicU8,
    /// Frames pushed since the engine started, so `status` can show it is actually working rather
    /// than merely alive.
    frames: AtomicU64,
    last_rgb: Mutex<[u8; 3]>,
    /// The most recent per-half colours, when the engine reports them.
    last_halves: Mutex<Option<[u8; 6]>>,
    stop: AtomicBool,
    /// Woken by [`Ambient::stop`], so a running loop leaves at once instead of on its next input.
    ///
    /// Without this the audio loop sat in `lines.next_line().await` and the screen loop in its
    /// ticker, and "stopped" meant "will stop when something else happens" — which is exactly the
    /// off-then-on bug. A `Notify` rather than a channel because there is nothing to send: the flag
    /// carries the meaning and this only has to interrupt the wait.
    halt: tokio::sync::Notify,
    /// The session bus, for opening a Mutter ScreenCast in screen mode.
    ///
    /// `Option` because nothing else in this module needs a bus, and a construction without one
    /// should lose *screen mode* with a stated reason rather than lose ambient lighting.
    conn: Option<zbus::Connection>,
    /// The boot-time connector list, kept **only as a fallback** for when a live probe fails.
    ///
    /// It used to be the answer, and that was the bug: a laptop that gains or loses a display gets a
    /// different list, and this one was captured once at start-up. Plugging the external monitor in
    /// broke screen mode until the daemon was restarted. `screen_target` re-probes; this is what it
    /// falls back to, because a stale list beats no list — the same trade
    /// `stream::Manager::handle_bulk` makes, and for the same reason.
    monitors: Vec<String>,
    /// The clock frame freshness is measured against. See [`Ambient::live_mode`].
    base: std::time::Instant,
    /// Milliseconds since [`Ambient::base`] at which a frame last reached the strip.
    ///
    /// An atomic rather than a `Mutex<Instant>` because it is written on every frame of a 20 fps loop
    /// and read by the phone's poll; and millis-since-a-base rather than an `Instant` because an
    /// `Instant` is not an integer. `u64` millis overflows after 584 million years of uptime.
    last_frame_ms: AtomicU64,
    /// Frames the **screen grabber** has delivered, i.e. how many times new pixels have reached the
    /// mapping. Counted since the current screen session started.
    ///
    /// **Not the same number as [`Ambient::frames`], and the difference is the whole diagnosis of
    /// "it is not real time".** `frames` counts *ticks* — how often the engine sent something to the
    /// strip — and is 20 a second by construction whether or not the picture moved. This counts
    /// *arrivals*, which Mutter emits on damage. A user watching the wall sees this number, not that
    /// one, so a report of "nothing is happening" is answered by sampling this and nothing else.
    ///
    /// Measured on this machine, 25 Aug 2026, HDMI-1 at 1920x1080 (§ docs/WORK_IN_PROGRESS.md):
    /// idle desktop 0.9/s, windowed 60 fps video 39.2/s, fullscreen video 39.0/s via `RecordArea`
    /// and **0.0/s** via `RecordMonitor`, slow window drag 30/s.
    grabs: AtomicU64,
    /// Milliseconds since [`Ambient::base`] at which the grabber last delivered a frame. Same
    /// atomic-instead-of-mutex reasoning as [`Ambient::last_frame_ms`].
    last_grab_ms: AtomicU64,
    /// Why screen mode last refused to start, so the phone can render `available: false` with a
    /// reason instead of a control that does nothing.
    last_screen_error: Mutex<Option<String>>,
    /// The connector the running (or last) screen session captured, for status.
    screen_connector: Mutex<Option<String>>,
}

impl Ambient {
    /// `monitors` and `conn` are only for screen mode; pass an empty list and `None` and the two
    /// audio modes still work, with screen mode reporting why it cannot.
    pub fn new(
        light: Arc<Light>,
        script: std::path::PathBuf,
        conn: Option<zbus::Connection>,
        monitors: Vec<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            light,
            script,
            running: AtomicBool::new(false),
            mode: AtomicU8::new(Mode::default().to_u8()),
            frames: AtomicU64::new(0),
            last_rgb: Mutex::new([0, 0, 0]),
            last_halves: Mutex::new(None),
            stop: AtomicBool::new(false),
            halt: tokio::sync::Notify::new(),
            conn,
            monitors,
            base: std::time::Instant::now(),
            last_frame_ms: AtomicU64::new(0),
            grabs: AtomicU64::new(0),
            last_grab_ms: AtomicU64::new(0),
            last_screen_error: Mutex::new(None),
            screen_connector: Mutex::new(None),
        })
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn mode(&self) -> Mode {
        Mode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    /// Change mode, whether or not the engine is running. Takes effect on the next frame.
    ///
    /// Does **not** restart capture, so calling this across a [`Family`] boundary while the engine is
    /// running would leave the wrong capture feeding the wrong mapping. [`Ambient::switch_mode`] is
    /// the safe entry point; this one exists for the restore path, which sets the mode before
    /// anything is running.
    pub fn set_mode(&self, mode: Mode) {
        let was = self.mode();
        self.mode.store(mode.to_u8(), Ordering::Relaxed);
        if was != mode {
            tracing::info!(from = was.as_str(), to = mode.as_str(), "ambient lighting mode changed");
        }
    }

    /// Change mode, restarting capture only if the new mode needs a different one.
    ///
    /// This is the method a user-facing mode change should call. Within a family it is exactly
    /// [`Ambient::set_mode`] and the next frame is already in the new mode; across families it stops
    /// and restarts, which is unavoidable — an audio capture cannot produce pixels.
    ///
    /// A failed restart is reported rather than swallowed, and it leaves the lighting *off* rather
    /// than silently back in the old mode: "I asked for screen mode and got the music one" is a
    /// worse outcome than "I asked for screen mode and was told why not".
    pub async fn switch_mode(self: &Arc<Self>, mode: Mode) -> Result<(), String> {
        let was = self.mode();
        self.set_mode(mode);
        if !self.is_running() || was.family() == mode.family() {
            return Ok(());
        }
        tracing::info!(
            from = was.as_str(),
            to = mode.as_str(),
            "the new mode needs a different capture; restarting the engine"
        );
        self.stop().await;
        self.start().await
    }

    /// The mode that is *actually driving the strip*, or `None`.
    ///
    /// Not the same question as [`Ambient::is_running`], and the phone's source selector needs this
    /// one. A running engine is not necessarily lighting anything: the audio path hands the strip back
    /// after [`QUIET_GRACE`] of silence, and either path can spend up to [`WRITE_GRACE`] failing every
    /// write to a strip whose Wi-Fi has stalled. In both cases the strip is showing its own effect, so
    /// the honest answer is "nothing of ours".
    ///
    /// Derived from when a frame *landed* rather than from a counter delta, because a delta needs two
    /// samples and the first poll after opening a screen would have nothing to compare against.
    pub fn live_mode(&self) -> Option<Mode> {
        if !self.is_running() {
            return None;
        }
        let last = self.last_frame_ms.load(Ordering::Relaxed);
        if last == 0 {
            return None;
        }
        let age = self.base.elapsed().as_millis().saturating_sub(last as u128);
        (age <= LIVE_FRESH.as_millis()).then(|| self.mode())
    }

    /// Wait, up to `limit`, for the engine to actually be driving the strip.
    ///
    /// For callers that have just selected a source and are about to report what is *true*. Without
    /// it they report the source they replaced: starting screen mode takes 725 ms of ScreenCast
    /// handshake before a single frame exists (measured on this machine), so an immediate re-derive is
    /// always too early and the answer always looks like the tap did nothing.
    ///
    /// Returns false if nothing became live, which is a real answer and not a timeout to be retried:
    /// the engine may have started and then found the strip unreachable.
    pub async fn await_live(&self, limit: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + limit;
        while self.is_running() {
            if self.live_mode().is_some() {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        false
    }

    /// Note that a frame was *attempted*. This is what `frames` has always counted.
    fn note_frame(&self) {
        self.frames.fetch_add(1, Ordering::Relaxed);
    }

    /// Note that a frame actually **landed**. Feeds [`Ambient::live_mode`].
    ///
    /// Deliberately separate from [`Ambient::note_frame`], and the separation is the point. The frame
    /// counter counts attempts — it always has, and it is the right thing for "is the engine doing
    /// anything at all" — but a strip that is refusing every write still increments it, all the way
    /// through the 15 s grace period. Deriving liveness from that counter would report "music is
    /// driving the strip" for fifteen seconds of a strip driving nothing, which is exactly the lie the
    /// phone's source selector exists to avoid.
    fn note_delivered(&self) {
        self.last_frame_ms
            .store(self.base.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    /// Note that the screen grabber delivered a frame. See [`Ambient::grabs`].
    fn note_grab(&self) {
        self.grabs.fetch_add(1, Ordering::Relaxed);
        self.last_grab_ms
            .store(self.base.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    /// How long ago the grabber last delivered a frame, or `None` if it never has.
    ///
    /// Exposed because it is the one number that separates the two ways screen mode can look broken:
    /// a grabber that has stopped (this grows without bound while `frames` keeps climbing) from a
    /// strip that has stopped (this stays small and `driving` goes quiet).
    pub fn grab_age(&self) -> Option<std::time::Duration> {
        let last = self.last_grab_ms.load(Ordering::Relaxed);
        if last == 0 && self.grabs.load(Ordering::Relaxed) == 0 {
            return None;
        }
        Some(std::time::Duration::from_millis(
            (self.base.elapsed().as_millis() as u64).saturating_sub(last),
        ))
    }

    /// Which monitor screen mode would capture, or why it cannot.
    ///
    /// Answerable without starting anything, which is what lets the phone grey out "Follow screen"
    /// with a reason instead of offering a control that fails on tap.
    ///
    /// ## Why this asks Mutter every time
    ///
    /// It used to read a `Vec<String>` captured during the boot-time capability probe, and that is
    /// precisely the bug the user hit: "it stopped working yesterday when I switched to my external
    /// monitor". The list a daemon sees at start-up stops being true the moment a cable or a lid
    /// moves, and nothing told it. Worse, the failure is silent in the *interesting* direction —
    /// plugging a display in does not break anything visibly, it just means the strip keeps following
    /// the screen it followed before, or refuses with an error naming a connector the user can see
    /// working perfectly.
    ///
    /// The mirror path learned this on 2026-08-24 and the fix there was the same one: probe at request
    /// time. This is one D-Bus round trip per "would this work?" question and per session start, not
    /// per frame — screen mode maps 99 regions twenty times a second and does not come near here.
    ///
    /// Falls back to the start-up list when the probe itself fails, because a stale answer beats no
    /// answer: it is right far more often than it is wrong.
    pub async fn screen_target(&self) -> Result<String, String> {
        self.resolve_screen_target().await.map(|(c, _)| c)
    }

    /// The connector to follow **and** the rectangle it occupies, in one probe.
    ///
    /// The rectangle is what makes fullscreen work: screen mode records an *area* rather than a
    /// monitor, because `RecordMonitor` delivers nothing at all under an unredirected fullscreen
    /// window. The reasoning and the measurements are on
    /// [`crate::stream::screencast::Target::Area`].
    ///
    /// `None` for the rectangle is not a failure — it means Mutter listed the connector without a
    /// current mode or a logical placement, and the caller should fall back to `RecordMonitor` and
    /// accept the fullscreen hole rather than refuse to light anything.
    async fn resolve_screen_target(
        &self,
    ) -> Result<(String, Option<crate::capability::compositor::LogicalRect>), String> {
        let Some(conn) = self.conn.as_ref() else {
            return Err("this daemon has no session bus, so it cannot ask Mutter for a screencast"
                .into());
        };

        // `screen_capture_order`, not `probe_monitors`: the mirror path wants the *primary* screen
        // and this wants the *external* one. See that function for why those differ and why picking
        // the wrong one of the two is invisible whenever the lid happens to be shut.
        let details = crate::capability::compositor::probe_monitor_details(conn).await;
        let live: Option<Vec<String>> = details
            .as_ref()
            .map(|d| crate::capability::compositor::screen_capture_order(d));
        let monitors: &Vec<String> = live.as_ref().unwrap_or(&self.monitors);
        if live.as_ref().is_some_and(|m| m != &self.monitors) {
            tracing::debug!(
                start_up = ?self.monitors, now = ?monitors,
                "the monitor layout differs from start-up; following the live list"
            );
        }

        if let Some(want) = std::env::var(MONITOR_ENV).ok().filter(|v| !v.trim().is_empty()) {
            let want = want.trim().to_string();
            // Validated rather than passed through: `RecordMonitor` accepts an unknown connector and
            // then simply never emits a stream, which surfaces ten seconds later as a timeout naming
            // Mutter instead of the typo.
            if !monitors.iter().any(|m| m == &want) {
                return Err(format!(
                    "{MONITOR_ENV}={want} names a monitor this machine does not have. It has: {}",
                    monitors.join(", ")
                ));
            }
            // Named but dark, which is a different failure from named-but-unknown and needs an
            // opposite fix. Caught here rather than left to Mutter because "Monitor not active"
            // arrives as three words about a connector the user deliberately chose, and the useful
            // thing to say is that nothing is being displayed on it.
            if let Some(d) = details.as_ref() {
                if d.iter().any(|m| m.connector == want && !m.active) {
                    let instead = monitors
                        .iter()
                        .find(|c| d.iter().any(|m| &m.connector == *c && m.active))
                        .map(|c| c.as_str())
                        .unwrap_or("whichever screen is active");
                    return Err(format!(
                        "{MONITOR_ENV}={want} names a real connector that has nothing displayed on \
                         it, so Mutter refuses it with \"Monitor not active\". Switch that display \
                         on, or unset {MONITOR_ENV} to follow {instead}."
                    ));
                }
            }
            let rect = details
                .as_ref()
                .and_then(|d| d.iter().find(|m| m.connector == want))
                .and_then(|m| m.logical);
            return Ok((want, rect));
        }

        // First is the right one by construction now: `screen_capture_order` puts an active external
        // display ahead of the built-in panel and both ahead of anything inactive.
        let first = monitors.first().cloned().ok_or_else(|| {
            "this machine reports no monitors, so there is no screen to follow".to_string()
        })?;
        // Every connector can be inactive — the lid shut with nothing plugged in. Saying so here is
        // worth the extra branch: going ahead produces Mutter's "Monitor not active" about a
        // connector nobody chose, which reads as a daemon bug rather than as a dark screen.
        if details.as_ref().is_some_and(|d| d.iter().all(|m| !m.active)) {
            return Err(format!(
                "this machine has connectors ({}) but nothing is displayed on any of them, so there \
                 is no picture to follow. Mutter refuses these with \"Monitor not active\".",
                monitors.join(", ")
            ));
        }
        let rect = details
            .as_ref()
            .and_then(|d| d.iter().find(|m| m.connector == first))
            .and_then(|m| m.logical);
        Ok((first, rect))
    }

    /// The reason the two sound-reactive modes are unavailable, or `None`.
    ///
    /// Only the sidecar is checked. Everything else the audio path needs — a default sink, `parec`,
    /// a reachable strip — is either checked at start or is the strip's own availability, which the
    /// caller already knows; claiming to have verified them here would be a guess dressed as a check.
    pub fn audio_unavailable(&self) -> Option<String> {
        (!self.script.exists()).then(|| {
            format!(
                "{} is missing, so there is nothing to compute the audio spectrum",
                self.script.display()
            )
        })
    }

    /// The reason screen mode is unavailable, or `None` when it should work.
    ///
    /// Includes the last real failure, because a reason discovered by trying is better than one
    /// deduced: "Monitor not active" and a missing `gst-launch-1.0` are both invisible to the checks
    /// above and both fatal.
    pub async fn screen_unavailable(&self) -> Option<String> {
        if let Err(e) = self.screen_target().await {
            return Some(e);
        }
        self.last_screen_error.lock().await.clone()
    }

    /// The monitor source for the current default sink.
    ///
    /// Resolved at start rather than configured: the default sink changes when headphones are
    /// plugged in or an HDMI display is connected, and a hardcoded name would silently capture the
    /// wrong device — or nothing at all — after either.
    async fn monitor_source() -> Result<String, String> {
        let out = tokio::process::Command::new("pactl")
            .args(["get-default-sink"])
            .stderr(Stdio::null())
            .output()
            .await
            .map_err(|e| format!("cannot ask pactl for the default sink: {e}"))?;
        let sink = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if sink.is_empty() {
            return Err("pactl reported no default sink".into());
        }
        Ok(format!("{sink}.monitor"))
    }

    /// Stop the engine and **wait for it to be gone**.
    ///
    /// The waiting is the fix for a reported bug: `ambient off` immediately followed by `ambient on`
    /// answered "ambient audio is already running", because this only set a flag and the loop noticed
    /// it on the sidecar's next line. Anything that switches mode — which is now a phone control with
    /// a list of sources on it — hits that within one tap, so a stop that has not finished stopping is
    /// not a stop.
    ///
    /// Two halves, both needed. `halt` wakes a loop that is blocked on its input, so it leaves at once
    /// instead of at its next frame; and this then waits, bounded by [`STOP_WAIT`], for the loop to
    /// actually finish its teardown. It returns as soon as the engine is down, so the normal case
    /// costs a couple of milliseconds rather than the bound.
    pub async fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.halt.notify_waiters();
        self.await_stopped(STOP_WAIT).await;
    }

    /// Wait, up to `limit`, for the engine to leave. True if it is down.
    ///
    /// Polled rather than notified back, because the thing being waited for is a spawned task's exit
    /// and adding a second signal in the other direction would mean two things to keep in step. 10 ms
    /// is far below anything a person notices and gives the loop 200 chances inside [`STOP_WAIT`].
    async fn await_stopped(&self, limit: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + limit;
        while self.is_running() {
            if std::time::Instant::now() >= deadline {
                tracing::warn!(
                    ms = limit.as_millis(),
                    "the ambient engine has not finished stopping; not waiting any longer"
                );
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        true
    }

    /// Start whichever engine the current mode needs. Returns once it is running.
    ///
    /// A *draining* engine is waited for rather than refused. Between `stop()` and the loop's exit
    /// there is a window in which `running` is still true, and a caller that has just asked for off
    /// and then on — which is what a mode switch on the phone is — must not be told the thing it just
    /// stopped is already running.
    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        if self.is_running() {
            if self.stop.load(Ordering::Relaxed) {
                self.await_stopped(STOP_WAIT).await;
            }
            if self.is_running() {
                return Err("ambient lighting is already running".into());
            }
        }
        match self.mode().family() {
            Family::Audio => self.start_audio().await,
            Family::Screen => self.start_screen().await,
        }
    }

    /// The sound-reactive engine: `parec` → the sidecar's FFT → the strip.
    async fn start_audio(self: &Arc<Self>) -> Result<(), String> {
        if !self.script.exists() {
            return Err(format!("{} is missing", self.script.display()));
        }
        let source = Self::monitor_source().await?;

        // Fail early and clearly if there is nothing to light, rather than starting a capture
        // pipeline that has nowhere to send anything. (The message used to name HyperHDR, which is
        // not the backend here and never will be — the strip runs Orbit Node now, so the thing that
        // is unreachable is the strip.)
        let mut stream = self
            .light
            .open_stream()
            .await
            .map_err(|e| format!("cannot reach the strip: {e}"))?;

        // The sidecar owns capture. It spawns `parec` itself, and that is deliberate — see the
        // header of tools/orbit-ambient.py. Two failures live in the alternative:
        // `pw-record --target=<sink>.monitor` captures silence without complaining, and a pipe
        // handed over from here arrives with O_NONBLOCK set (tokio sets it, and `dup` shares file
        // status flags), which made the engine read empty and exit inside 400 ms.
        let mut engine = tokio::process::Command::new("python3")
            .arg(&self.script)
            .arg("--device")
            .arg("@DEFAULT_MONITOR@")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start the ambient engine: {e}"))?;

        let out = engine.stdout.take().ok_or("ambient engine has no stdout")?;
        let me = self.clone();
        self.running.store(true, Ordering::Relaxed);
        self.stop.store(false, Ordering::Relaxed);
        self.frames.store(0, Ordering::Relaxed);

        tokio::spawn(async move {
            let mut lines = BufReader::new(out).lines();
            // Tracks the quiet handback, so the strip is not held at black while nothing plays.
            // Consecutive failed writes. Reset by any success, so a steady trickle of dropped frames on
            // flaky Wi-Fi never accumulates into a false verdict that the strip has gone.
            let mut write_failures: u32 = 0;
            // When the strip last took a frame. `None` until the first success, so a strip that was never
            // reachable is not given the grace period twice over.
            let mut last_ok: Option<std::time::Instant> = None;
            let mut quiet_since: Option<std::time::Instant> = None;
            let mut released = false;
            loop {
                // Three ways out of the wait, and each covers a hole the others leave.
                //
                // `halt` makes a stop immediate instead of one-frame-late, which is the whole of the
                // off-then-on bug. `notify_waiters` wakes only tasks already parked, so a stop that
                // lands in the few milliseconds this loop spends *processing* a frame is lost — hence
                // the timer, which re-reads the flag and is also the only thing that would ever end a
                // session whose sidecar has wedged without closing its stdout. `next_line` is
                // cancel-safe in `select!` (it keeps its partial line inside `Lines`), so losing the
                // race costs nothing.
                let line = tokio::select! {
                    biased;
                    _ = me.halt.notified() => break,
                    r = lines.next_line() => match r {
                        Ok(Some(l)) => l,
                        _ => break,
                    },
                    _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {
                        if me.stop.load(Ordering::Relaxed) {
                            break;
                        }
                        continue;
                    }
                };
                if me.stop.load(Ordering::Relaxed) {
                    break;
                }
                // "r g b level  LR LG LB  RR RG RB". The first four fields have always been there;
                // the last six are the per-stereo-channel colours and are optional, so an older
                // engine still drives this correctly with a single colour.
                let mut it = line.split_whitespace();
                let parse = |v: Option<&str>| v.and_then(|x| x.parse::<u8>().ok());
                let (Some(r), Some(g), Some(b)) = (parse(it.next()), parse(it.next()), parse(it.next()))
                else {
                    continue;
                };
                let level = parse(it.next()).unwrap_or(0);
                let halves = {
                    let mut v = [0u8; 6];
                    let mut got = 0;
                    for slot in v.iter_mut() {
                        match parse(it.next()) {
                            Some(x) => {
                                *slot = x;
                                got += 1;
                            }
                            None => break,
                        }
                    }
                    (got == 6).then_some(v)
                };

                // Quiet handling. Sending black would override the screen grabber and turn the bias
                // lighting off, so instead we stand aside and let the grabber have the strip back
                // until there is something to react to again.
                if level <= QUIET_LEVEL {
                    if quiet_since.is_none() {
                        quiet_since = Some(std::time::Instant::now());
                    }
                    let long_enough = quiet_since
                        .map(|t| t.elapsed() >= QUIET_GRACE)
                        .unwrap_or(false);
                    if long_enough {
                        if !released {
                            if !stream.release().await {
                                tracing::warn!("HyperHDR closed the ambient stream");
                                break;
                            }
                            released = true;
                            tracing::debug!("ambient quiet; strip handed back to the grabber");
                        }
                        *me.last_rgb.lock().await = [0, 0, 0];
                        continue;
                    }
                } else {
                    quiet_since = None;
                    released = false;
                }

                // A notification flash outranks the music for as long as it lasts.
                //
                // Not because of a priority model — the realtime-UDP path has none, and whatever
                // arrives last wins — but because *this* is the last thing to arrive. `Light::flash`
                // on its own paints the strip once and is overwritten by the next ambient frame ~50 ms
                // later, so with the lighting running a flash was one frame long: technically sent,
                // practically invisible. Compositing it here is the only place it can outlive a frame.
                // With a flash live, the frame is built here and rippled rather than sent as a
                // whole-strip wash — the same argument as the screen engine: a notification should
                // not blank the picture. Built per-pixel only in this branch, so the common case
                // still goes through the cheaper `set_halves`/`set_edge_vu` path.
                let listening_secs = me.light.listening_for().await;
                let flash_now = me.light.active_flash_phase().await;
                let ok = if flash_now.is_some() || listening_secs.is_some() {
                    // Cached behind a TTL in `Wled::led_count`, so asking once per overlay frame is a
                    // load and not a round trip.
                    let leds = stream.led_count().await;
                    let base = match (halves, me.mode()) {
                        (Some(v), Mode::Perimeter) => Some(crate::integration::wled::halves_frame(
                            leds,
                            [v[0], v[1], v[2]],
                            [v[3], v[4], v[5]],
                        )),
                        (Some(v), Mode::EdgeVu) => Some(crate::integration::wled::edge_vu_frame(
                            leds,
                            [v[0], v[1], v[2]],
                            [v[3], v[4], v[5]],
                        )),
                        (Some(v), Mode::Spectrum) => Some(crate::integration::wled::spectrum_frame(
                            leds,
                            [v[0], v[1], v[2]],
                            [v[3], v[4], v[5]],
                        )),
                        _ => None,
                    };
                    match base {
                        Some(mut px) => {
                            // Same order as the screen loop: glow first, ripple last, news wins.
                            if let Some(secs) = listening_secs {
                                crate::integration::wled::listen_glow(&mut px, secs);
                            }
                            if let Some((fl, phase)) = flash_now {
                                crate::integration::wled::ripple_over(&mut px, fl, phase);
                            }
                            stream.set_pixels(&px).await
                        }
                        // No band values yet — silence, or the first tick. Nothing to composite over,
                        // so a whole-strip wash of whichever overlay is live is the honest fallback.
                        None => match flash_now {
                            Some((fl, _)) => stream.set(fl).await,
                            None => stream.set(crate::integration::wled::listen_wash()).await,
                        },
                    }
                } else {
                    match (halves, me.mode()) {
                        (Some(v), Mode::Perimeter) => {
                            stream.set_halves([v[0], v[1], v[2]], [v[3], v[4], v[5]]).await
                        }
                        (Some(v), Mode::EdgeVu) => {
                            stream.set_edge_vu([v[0], v[1], v[2]], [v[3], v[4], v[5]]).await
                        }
                        (Some(v), Mode::Spectrum) => {
                            stream.set_spectrum([v[0], v[1], v[2]], [v[3], v[4], v[5]]).await
                        }
                        // Screen mode never reaches this loop: it has its own engine, and a mode
                        // change across that boundary restarts capture (see `switch_mode`). If it
                        // somehow did, the whole-strip wash is the honest fallback rather than a
                        // geometry this loop has no pixels for.
                        (Some(v), Mode::Screen) => {
                            stream.set_halves([v[0], v[1], v[2]], [v[3], v[4], v[5]]).await
                        }
                        // An engine that reports only one colour has no stereo image to place, so
                        // both modes collapse to the whole strip rather than pretending to a split.
                        (None, _) => stream.set([r, g, b]).await,
                    }
                };
                // One failed write is not the end of the session, and treating it as one is what made
                // the lights "suddenly go back to normal glowing" mid-song and never come back.
                //
                // The strip's Wi-Fi genuinely stalls: measured over three consecutive requests, two
                // answered in 0.67 s and 0.12 s and the third timed out at 6 s, with LAN ping RTT peaking
                // at 1055 ms — roughly one request in three. Against that, a `break` on the first failure
                // gave the engine an expected lifetime of about three frames. The probe in
                // `integration::light` was already made to retry for this exact reason; the running loop
                // was not, so it kept dying at the first hiccup while the reason sat one module away.
                //
                // Nothing was restarting it either: the engine holds no reconnect and the sound going
                // quiet and loud again does not re-enter this loop, which is why play/pause appeared to do
                // nothing. So the fix belongs here rather than in a supervisor above it.
                if ok {
                    if write_failures > 0 {
                        tracing::info!(
                            dropped = write_failures,
                            "the strip is answering again"
                        );
                    }
                    write_failures = 0;
                    last_ok = Some(std::time::Instant::now());
                    me.note_delivered();
                } else {
                    write_failures += 1;
                    let out_of_grace = last_ok
                        .map(|t| t.elapsed() >= WRITE_GRACE)
                        // Nothing has ever succeeded, so fall back to the frame count to avoid waiting
                        // out the full grace period against a strip that was never there.
                        .unwrap_or(write_failures >= 60);
                    if out_of_grace {
                        // Only now is it fair to call the strip gone: at roughly 10 frames a second this
                        // is several seconds of unbroken silence from it, which no burst of Wi-Fi
                        // flakiness explains.
                        tracing::warn!(
                            failures = write_failures,
                            grace_secs = WRITE_GRACE.as_secs(),
                            "the strip stopped accepting frames for longer than the grace period; \
                             ending the ambient session"
                        );
                        break;
                    }
                    // Debug, not warn: single failures are routine on this hardware and warning about
                    // each one would bury the line that actually matters above.
                    tracing::debug!(failures = write_failures, "a frame did not reach the strip");
                }
                me.note_frame();
                *me.last_rgb.lock().await = [r, g, b];
                if let Some(v) = halves {
                    *me.last_halves.lock().await = Some(v);
                }
            }
            // Dropping `stream` closes the socket, which drops our HyperHDR priority and hands the
            // strip straight back to the screen grabber. Nothing to restore.
            drop(stream);
            let _ = engine.start_kill();
            me.running.store(false, Ordering::Relaxed);
            tracing::info!(frames = me.frames.load(Ordering::Relaxed), "ambient audio stopped");
        });

        tracing::info!(%source, "ambient audio started");
        Ok(())
    }

    /// The screen-following engine: Mutter ScreenCast → GStreamer → the per-LED mapping → the strip.
    ///
    /// ## Three tasks, and why it is not one
    ///
    /// * **GStreamer** downsamples to a 96x54 RGB grid (`pipeline::screen_grab`) and writes raw
    ///   frames to a pipe. Out of process because that is where the scaling belongs — see that
    ///   function for why `videoscale method=4` is load-bearing.
    /// * **A reader** pulls whole frames off the pipe into a one-slot mailbox, newest wins. It must
    ///   never wait for the sender: the pipe holds 64 kB, which is four frames, and a reader that
    ///   stalled would back-pressure GStreamer into dropping frames the GPU had already paid for.
    /// * **The ticker** sends at [`SCREEN_FPS`] regardless of what arrived. This is the part that is
    ///   easy to get wrong: frames come on damage, so a still screen delivers nothing and WLED would
    ///   revert to its own effect two seconds later. Re-sending the same picture is not waste, it is
    ///   the keep-alive.
    ///
    /// ## What is deliberately absent
    ///
    /// There is no quiet handback. The audio path releases the strip when nothing is playing because
    /// "no music" is a real state; "no picture" is not — a dark screen means dark bias lighting, which
    /// is correct rather than a reason to hand back to WLED's own effect.
    /// Restart the session when the screen it *should* be following changes.
    ///
    /// ## Why probing at start-up is not enough on its own
    ///
    /// `screen_target` now asks Mutter every time it is called, which fixes every question asked
    /// *before* a session starts. It does nothing for the case the user actually reported: a session
    /// already running when the external monitor is plugged in. Capture is bound to one connector for
    /// the life of the ScreenCast, so the strip carries on lighting from the laptop panel — or from a
    /// connector that has just gone dark, which looks like the feature broke rather than like the
    /// display moved. "It stopped working yesterday when I switched to my external monitor" is this,
    /// exactly, and a restart of the daemon was the only cure.
    ///
    /// ## Why it compares the connector rather than acting on the signal
    ///
    /// `MonitorsChanged` carries nothing and fires for everything — resolution, scale, brightness on
    /// some drivers, and several times in a row for one physical plug event. Restarting on the signal
    /// would rebuild a capture pipeline for a brightness change, and the restart is visible: the
    /// strip holds its last frame for the second or so the new ScreenCast takes to negotiate.
    ///
    /// So the signal is only a prompt to re-ask the question. If [`Ambient::screen_target`] still
    /// resolves to the connector already being captured, nothing happens — which is the common case,
    /// because most layout changes are not a change of *which screen matters*.
    ///
    /// ## Why the task ends after one restart
    ///
    /// `stop().await` then `start().await` goes back through [`Ambient::start_screen`], which spawns a
    /// fresh watcher for the new session. A watcher that kept running would leave two of them racing
    /// after the first plug event and 2^n of them after n, each one able to trigger a restart the
    /// others would then react to. One shot, and the successor is the next session's problem.
    ///
    /// The `Box::pin` is not decoration: `start` reaches `start_screen`, which spawns this, which
    /// calls `start`. Written directly that is a future whose type contains itself and the compiler
    /// says so. Boxing erases the type and breaks the cycle.
    fn watch_for_a_better_monitor(self: &Arc<Self>, conn: &zbus::Connection, current: String) {
        let me = self.clone();
        let conn = conn.clone();
        tokio::spawn(async move {
            use futures_util::StreamExt;
            let proxy = match crate::capability::compositor::DisplayConfigProxy::new(&conn).await {
                Ok(p) => p,
                Err(e) => {
                    // Not fatal, and not worth failing the session over: everything still works, it
                    // just will not follow a display change until something asks again.
                    tracing::debug!(error = %e, "cannot watch for monitor changes");
                    return;
                }
            };
            let Ok(mut changes) = proxy.receive_monitors_changed().await else {
                tracing::debug!("Mutter did not offer a MonitorsChanged stream");
                return;
            };
            loop {
                tokio::select! {
                    biased;
                    // The session ending must end this too, or a stopped engine would restart itself
                    // the next time somebody unplugged something.
                    _ = me.halt.notified() => return,
                    next = changes.next() => {
                        if next.is_none() {
                            return;
                        }
                    }
                }
                if me.stop.load(Ordering::Relaxed) || !me.is_running() {
                    return;
                }
                if me.mode().family() != Family::Screen {
                    return;
                }
                let want = match me.screen_target().await {
                    Ok(w) => w,
                    // The layout changed into one with nothing to follow — every display off, or the
                    // only one named by ORBIT_SCREEN_MONITOR unplugged. Leave the session alone: it
                    // is about to fail on its own with a real reason, and racing it to a restart that
                    // cannot succeed would only replace that reason with a worse one.
                    Err(e) => {
                        tracing::info!(reason = %e, "no monitor to follow after a display change");
                        return;
                    }
                };
                if want == current {
                    continue;
                }
                tracing::info!(
                    was = %current,
                    now = %want,
                    "the preferred monitor changed; restarting screen-following on it"
                );
                me.stop().await;
                let restart: std::pin::Pin<
                    Box<dyn std::future::Future<Output = Result<(), String>> + Send>,
                > = Box::pin(me.start());
                if let Err(e) = restart.await {
                    tracing::warn!(error = %e, monitor = %want, "could not follow the new monitor");
                    *me.last_screen_error.lock().await = Some(e);
                }
                return;
            }
        });
    }

    async fn start_screen(self: &Arc<Self>) -> Result<(), String> {
        let conn = self
            .conn
            .clone()
            .ok_or("this daemon has no session bus, so it cannot ask Mutter for a screencast")?;
        let (connector, rect) = self.resolve_screen_target().await?;

        // Open the light stream *first*, exactly as the audio path does: a capture pipeline with
        // nowhere to send pixels is a GPU cost for no effect, and this is the failure that actually
        // happens (the strip's Wi-Fi stalls about one request in three).
        let mut stream = self
            .light
            .open_stream()
            .await
            .map_err(|e| format!("cannot reach the strip: {e}"))?;
        let leds = stream.led_count().await;

        // Any failure from here on is recorded, so the phone can say *why* "Follow screen" is
        // unavailable instead of offering a control that fails on every tap.
        let remember = |me: &Arc<Self>, e: String| {
            let me = me.clone();
            async move {
                *me.last_screen_error.lock().await = Some(e.clone());
                e
            }
        };

        // `RecordArea` over the monitor's rectangle, not `RecordMonitor` on the monitor.
        //
        // The two produce the same pixels right up to the moment a window goes fullscreen, at which
        // point `RecordMonitor` delivers **nothing** — Mutter scans the fullscreen surface out
        // directly and there is no composited stage to copy. Measured: 39.2 fps windowed and 0.0 fps
        // fullscreen for `RecordMonitor`, against 39.0 fps fullscreen for `RecordArea`. The full
        // experiment, including why the portal route HyperHDR uses is no better, is on
        // [`Target::Area`].
        //
        // A missing or degenerate rectangle falls back to `RecordMonitor`. That is worse but it
        // still works everywhere except fullscreen, and refusing to light anything because Mutter
        // did not report a mode would be a regression for a case that has never been observed.
        let target = match rect {
            Some(r) if r.width > 0 && r.height > 0 => Target::Area {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            },
            _ => {
                tracing::warn!(
                    monitor = %connector,
                    "Mutter reported no logical rectangle for this monitor, so screen mode is \
                     recording the monitor instead of its area; it will deliver no frames at all \
                     while a fullscreen window is on it"
                );
                Target::Monitor(connector.clone())
            }
        };

        let session = match ScreenCast::open(
            &conn,
            target,
            // Hidden, not embedded. Mirroring wants the cursor because the phone has no pointer of
            // its own to draw; bias lighting wants the picture, and a pointer that crosses a dark
            // region would pull that LED brighter for no reason a viewer could explain.
            CursorMode::Hidden,
        )
        .await
        {
            Ok(sc) => sc,
            Err(e) => {
                return Err(remember(
                    self,
                    format!(
                        "Mutter refused to capture {connector}: {e}. A monitor that is listed but \
                         carries no desktop — a laptop panel with the lid shut — is refused with \
                         \"Monitor not active\"; set {MONITOR_ENV} to pick another."
                    ),
                )
                .await)
            }
        };

        let pipe = match pipeline::Pipeline::spawn(pipeline::screen_grab(session.node_id)) {
            Ok(p) => p,
            Err(e) => {
                return Err(remember(self, format!("cannot start the screen grabber: {e}")).await)
            }
        };
        let Some(mut out) = pipe.take_stdout().await else {
            return Err(remember(self, "the screen grabber has no stdout".into()).await);
        };

        // One slot, not a channel. A channel of any depth is the wrong shape here: an old frame has
        // no value once a newer one exists, and a bounded channel would either block the reader or
        // drop the *new* frame rather than the stale one. `seq` is what lets the ticker skip the
        // mapping work when nothing has changed since it last looked.
        let frame_bytes = pipeline::GRAB_W as usize * pipeline::GRAB_H as usize * 3;
        let slot: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let seq = Arc::new(AtomicU64::new(0));

        {
            let (slot, seq) = (slot.clone(), seq.clone());
            let me = self.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; frame_bytes];
                loop {
                    // `read_exact`, because a frame is a fixed-size record and a short read would
                    // shift every subsequent row — the tilted-image failure `ScreenGrid::from_rgb`
                    // guards against, avoided here rather than detected there.
                    if out.read_exact(&mut buf).await.is_err() {
                        break;
                    }
                    *slot.lock().await = Some(buf.clone());
                    seq.fetch_add(1, Ordering::Relaxed);
                    // Counted here rather than at the tick, because here is where new pixels exist.
                    // See `Ambient::grabs` for why the two counts must not be merged.
                    me.note_grab();
                    if me.stop.load(Ordering::Relaxed) {
                        break;
                    }
                }
                tracing::debug!("the screen grabber stopped delivering frames");
            });
        }

        let me = self.clone();
        self.running.store(true, Ordering::Relaxed);
        self.stop.store(false, Ordering::Relaxed);
        self.frames.store(0, Ordering::Relaxed);
        self.last_frame_ms.store(0, Ordering::Relaxed);
        self.grabs.store(0, Ordering::Relaxed);
        self.last_grab_ms.store(0, Ordering::Relaxed);
        *self.last_screen_error.lock().await = None;
        *self.screen_connector.lock().await = Some(connector.clone());

        self.watch_for_a_better_monitor(&conn, connector.clone());

        tokio::spawn(async move {
            // Held so they live exactly as long as the loop: dropping the session tears down the
            // ScreenCast (and `Pipeline` is `kill_on_drop`), so a leaked handle here would be a
            // GStreamer process grabbing the screen with nobody reading it.
            let _session = session;
            let mut ticker = tokio::time::interval(SCREEN_TICK);
            // Skip missed ticks rather than firing them back to back. The default `Burst` behaviour
            // would, after any stall, send a run of identical frames as fast as the socket allows —
            // a burst at a device whose Wi-Fi stalls under load is the opposite of what is wanted.
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            // Position and velocity per LED, kept across frames because that *is* the smoothing: the
            // target changes on damage, this springs toward it. See `ScreenSpring`.
            let mut spring = ScreenSpring::new(leds);
            // When the last tick ran, so the spring integrates the time that actually elapsed rather
            // than the time the ticker was asked for. The two come apart whenever a frame is slow,
            // and a spring fed a nominal dt after a real stall lurches.
            let mut last_tick = std::time::Instant::now();
            let mut target = vec![[0u8; 3]; leds];
            let mut out_px = vec![[0u8; 3]; leds];
            let mut seen: u64 = 0;
            let mut have_frame = false;
            // Letterbox/pillarbox state. Declared out here with the spring, and for the same reason:
            // it is a belief built up across frames, and rebuilding it per frame is what it exists to
            // avoid. Fresh per capture session, so a resolution change starts from no border.
            let mut borders = BorderTracker::default();
            let mut last_border = crate::integration::wled::Border::none();

            let mut write_failures: u32 = 0;
            let mut last_ok: Option<std::time::Instant> = None;

            loop {
                tokio::select! {
                    biased;
                    _ = me.halt.notified() => break,
                    _ = ticker.tick() => {}
                }
                if me.stop.load(Ordering::Relaxed) {
                    break;
                }
                if !pipe.is_running().await {
                    // Resolved into a local first: an `.await` inside a `tracing` macro's argument
                    // list holds the macro's non-`Send` formatting state across the await point,
                    // which makes the whole task non-`Send` and will not compile.
                    let why = pipe.last_error().await;
                    tracing::warn!(
                        reason = ?why,
                        "the screen grabber exited; ending the screen-following session"
                    );
                    break;
                }

                // Re-map only when the picture actually changed. At 20 fps against an idle desktop
                // (measured: 4.6 frames a second arrive) this skips three ticks in four, and what it
                // skips is the only real arithmetic in the loop — 99 region averages over the grid.
                let latest = seq.load(Ordering::Relaxed);
                if latest != seen {
                    let bytes = slot.lock().await.clone();
                    if let Some(bytes) = bytes {
                        if let Some(grid) = ScreenGrid::from_rgb(
                            pipeline::GRAB_W as usize,
                            pipeline::GRAB_H as usize,
                            &bytes,
                        ) {
                            // Letterbox bars are found and excluded before the edge bands are measured,
                            // so the top and bottom LEDs read the picture rather than the black around
                            // it. Held steady by the tracker; see `BorderTracker::update`.
                            let border = borders.update(detect_border(&grid));
                            // Logged on change only, and at info: this is the one thing about screen
                            // following that cannot be checked by eye — a wall that looks right and a
                            // wall that is right for the wrong reason are indistinguishable. Playing a
                            // letterboxed video should produce exactly one of these lines.
                            if border != last_border {
                                if border.is_none() {
                                    tracing::info!("no black bars; sampling the whole frame");
                                } else {
                                    tracing::info!(
                                        top_bottom = border.top_bottom,
                                        left_right = border.left_right,
                                        grid = format!("{}x{}", grid.w, grid.h),
                                        "black bars found; the edge bands now measure from the picture"
                                    );
                                }
                                last_border = border;
                            }
                            let px = screen_pixels_bordered(leds, &grid, border);
                            target.copy_from_slice(&px);
                            have_frame = true;
                        }
                    }
                    seen = latest;
                }
                if !have_frame {
                    // Nothing has arrived yet. Sending black would be a decision — and the wrong one,
                    // since it would override whatever the strip is doing with a claim we cannot back.
                    continue;
                }

                // Spring toward the target over the time that actually passed. Symmetric by
                // construction — a spring has no notion of which way it is going — and second-order,
                // which is the property the exponential filter this replaces could not have at any
                // coefficient. See `ScreenSpring`.
                let now = std::time::Instant::now();
                let dt = now.duration_since(last_tick);
                last_tick = now;
                spring.advance(&target, dt);
                spring.write_into(&mut out_px);

                // A notification flash replaces the picture for its duration. Same reasoning as the
                // audio loop: on this backend the last frame sent wins, so the only way a flash
                // survives longer than one 50 ms tick is for the streaming loop to keep sending it.
                // A notification arrives as a **ripple along the top edge**, composited over the
                // picture rather than replacing it (#42). A whole-strip flash is right when nothing
                // else is using the strip — `Light::flash` still does that — but while this is a bias
                // light, blanking all 99 LEDs destroys the thing the user was actually watching for
                // half a second. Same reasoning as before about why the streaming loop has to draw it:
                // on this backend the last frame sent wins, so a flash the loop does not paint lasts
                // exactly one tick.
                // Two overlays, and the order is the priority: the listening glow says "go on", a
                // notification ripple says "something arrived". News wins, so the ripple is composited
                // last and takes the frame.
                let listening = me.light.listening_for().await;
                let flash = me.light.active_flash_phase().await;
                let ok = if listening.is_some() || flash.is_some() {
                    let mut lit = out_px.clone();
                    if let Some(secs) = listening {
                        crate::integration::wled::listen_glow(&mut lit, secs);
                    }
                    if let Some((fl, phase)) = flash {
                        crate::integration::wled::ripple_over(&mut lit, fl, phase);
                    }
                    stream.set_pixels(&lit).await
                } else {
                    stream.set_pixels(&out_px).await
                };

                // Identical tolerance to the audio path, and deliberately so: the failure being
                // tolerated is the strip's Wi-Fi, which does not care what is generating the pixels.
                me.note_frame();
                if ok {
                    if write_failures > 0 {
                        tracing::info!(dropped = write_failures, "the strip is answering again");
                    }
                    write_failures = 0;
                    last_ok = Some(std::time::Instant::now());
                    me.note_delivered();
                    // A whole-frame mean is the one colour that means anything for a per-pixel
                    // frame, and `status`/`orbitctl` want *something* to print.
                    let n = out_px.len().max(1) as u32;
                    let mut sum = [0u32; 3];
                    for p in &out_px {
                        for c in 0..3 {
                            sum[c] += p[c] as u32;
                        }
                    }
                    *me.last_rgb.lock().await =
                        [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8];
                } else {
                    write_failures += 1;
                    let out_of_grace = last_ok
                        .map(|t| t.elapsed() >= WRITE_GRACE)
                        // Nothing ever succeeded: fall back to a count so a strip that was never
                        // there is not held for the full grace period. At SCREEN_FPS this is 15 s,
                        // which is WRITE_GRACE by another route.
                        .unwrap_or(write_failures >= SCREEN_FPS * WRITE_GRACE.as_secs() as u32);
                    if out_of_grace {
                        tracing::warn!(
                            failures = write_failures,
                            grace_secs = WRITE_GRACE.as_secs(),
                            "the strip stopped accepting frames for longer than the grace period; \
                             ending the screen-following session"
                        );
                        break;
                    }
                    tracing::debug!(failures = write_failures, "a frame did not reach the strip");
                }
            }

            // Order matters: stop producing before releasing the strip, or the last few frames chase
            // a stream that is already gone.
            pipe.stop().await;
            drop(stream);
            me.running.store(false, Ordering::Relaxed);
            tracing::info!(
                frames = me.frames.load(Ordering::Relaxed),
                "screen-following lighting stopped"
            );
        });

        tracing::info!(
            monitor = %connector,
            leds,
            fps = SCREEN_FPS,
            "screen-following lighting started"
        );

        Ok(())
    }

    pub async fn status(&self) -> serde_json::Value {
        let rgb = *self.last_rgb.lock().await;
        let halves = *self.last_halves.lock().await;
        let screen_reason = self.screen_unavailable().await;
        serde_json::json!({
            "running": self.is_running(),
            // What is *actually* driving the strip, which is not the same as `running` — see
            // `live_mode`. The phone's source list is built on this rather than on `running`.
            "live_mode": self.live_mode().map(|m| m.as_str()),
            "family": match self.mode().family() {
                Family::Audio => "audio",
                Family::Screen => "screen",
            },
            "screen_monitor": *self.screen_connector.lock().await,
            "screen_available": screen_reason.is_none(),
            "screen_reason": screen_reason,
            "screen_fps": SCREEN_FPS,
            "frames": self.frames.load(Ordering::Relaxed),
            // Arrivals, not ticks. See `Ambient::grabs`: `frames` is 20 a second whether or not the
            // picture moved, so it can never answer "is the strip following the screen?".
            "grabbed": self.grabs.load(Ordering::Relaxed),
            "grab_age_ms": self.grab_age().map(|d| d.as_millis() as u64),
            "capture": "RecordArea over the monitor's rectangle, not RecordMonitor. A monitor \
                        screencast delivers zero frames while an unredirected fullscreen window \
                        owns the output — measured 39.2 fps windowed and 0.0 fps fullscreen — and \
                        an area recording delivers 39.0 fps through the same fullscreen video. \
                        HyperHDR's portal route was measured on the same content and is equally \
                        dead in fullscreen, so this is not a difference between the two grabbers \
                        but a property of RecordMonitor.",
            "last_rgb": rgb,
            "last_left": halves.map(|v| [v[0], v[1], v[2]]),
            "last_right": halves.map(|v| [v[3], v[4], v[5]]),
            "split": halves.is_some(),
            "mode": self.mode().as_str(),
            "mode_note": self.mode().describe(),
            "modes": Mode::names(),
            "source": "the laptop's audio output monitor — reacts to what is playing, not to room \
                       noise. WLED's own AudioReactive mode uses the INMP441 microphone and answers \
                       the other question; both can be used, just not at the same time on the same \
                       strip.",
            "note": "colour is bass=red, mid=green, treble=blue, heavily smoothed with a fast \
                     attack and slow release. It is bias lighting behind a monitor, so it is meant \
                     to breathe rather than strobe.",
            "stereo": "the left and right audio channels drive the pixels on the left and right of \
                       the *screen*, which is not the same as the two halves of the index range: the \
                       strip enters the frame on the bottom right, so indices 0-44 are the right-hand \
                       side and 45-98 the left. Splitting at the index midpoint mirrored the stereo \
                       image, and did so invisibly, because nothing but a hand count of the strip \
                       (docs/LED_STRIP_LAYOUT.md) could show it. On the direct-WLED path each frame \
                       names every pixel, so a split costs nothing; via HyperHDR it goes through the \
                       image interface, because its colour command can only set the whole strip at \
                       once. One shared gain across both channels, so a hard-panned mix actually \
                       looks hard-panned.",
            "quiet": "after 1.5s below level 3 the strip is handed back rather than held at black, so \
                      pausing music restores ordinary lighting. Held black would be a decision; \
                      releasing lets WLED resume its own effect (or HyperHDR its grabber) by itself, \
                      which also means a crash cannot leave the strip stuck. Screen mode has no \
                      equivalent and should not: a dark picture means dark bias lighting.",
            "screen": "screen mode captures the monitor that is actually showing the desktop — the \
                       capability manifest orders connectors active-first, so a shut lid selects \
                       HDMI-1 rather than eDP-1 — downsamples it to a 96x54 grid and gives each LED \
                       the average of the band it sits next to. Measured on this machine: the \
                       grabber delivers 4.6 fps against an idle desktop and 30.7 fps against \
                       animation, at 2.0% and 12.2% of one core; the engine re-sends at 20 fps \
                       regardless, because WLED reverts to its own effect 2s after the last packet. \
                       Override the monitor with ORBIT_SCREEN_MONITOR.",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// These two strings are written to `~/.config/orbit/ambient.json` and go out over D-Bus, so
    /// renaming one silently loses the user's remembered mode. Pinned deliberately.
    /// Every mode, so a new one cannot be added without this list growing with it.
    const ALL: [Mode; 3] = [Mode::Perimeter, Mode::EdgeVu, Mode::Screen];

    #[test]
    fn mode_names_are_stable_because_they_are_persisted_and_sent_over_dbus() {
        assert_eq!(Mode::Perimeter.as_str(), "perimeter");
        assert_eq!(Mode::EdgeVu.as_str(), "edge");
        assert_eq!(Mode::Screen.as_str(), "screen");
        for m in ALL {
            assert_eq!(Mode::parse(m.as_str()), Some(m), "{} does not round-trip", m.as_str());
            assert_eq!(Mode::from_u8(m.to_u8()), m, "the atomic representation does not round-trip");
        }
        // The atomic byte for an existing mode must not move either: a daemon that is restarted
        // mid-write is not the risk, but a reordered enum silently remapping `1` is.
        assert_eq!(Mode::Perimeter.to_u8(), 0);
        assert_eq!(Mode::EdgeVu.to_u8(), 1);
        assert_eq!(Mode::Screen.to_u8(), 2);
        // The default is what a config file predating modes restores to, and it must be the
        // behaviour that already existed rather than the new mode.
        assert_eq!(Mode::default(), Mode::Perimeter);
        // Every mode has to appear in the help string, or a user cannot discover it.
        for m in ALL {
            assert!(
                Mode::names().contains(m.as_str()),
                "{} is missing from Mode::names(), so nothing tells anyone it exists",
                m.as_str()
            );
        }
    }

    /// The persisted file is `~/.config/orbit/ambient.json` and it is read **field by field** —
    /// `recall_ambient_pref` takes `enabled` and `recall_ambient_mode` takes `mode`, neither caring
    /// whether the other parsed. This test is that promise, exercised across the change that added a
    /// third mode: the shape has to keep working for a file written by an older build *and* for one
    /// written by a newer build than this.
    #[test]
    fn the_persisted_format_survives_adding_a_mode_in_both_directions() {
        for m in ALL {
            // Exactly what `main::remember_ambient_pref` writes.
            let file = serde_json::json!({"enabled": true, "mode": m.as_str()});
            assert_eq!(file["enabled"].as_bool(), Some(true));
            assert_eq!(file["mode"].as_str().and_then(Mode::parse), Some(m));
        }
        // A file from before modes existed. `enabled` must still restore the lighting, and the
        // missing mode must fall back to the default rather than making the file unreadable.
        let ancient = serde_json::json!({"enabled": true});
        assert_eq!(ancient["enabled"].as_bool(), Some(true));
        assert_eq!(ancient.get("mode").and_then(|v| v.as_str()).and_then(Mode::parse), None);
        // A file from a *later* build naming a mode this one does not have. Same rule, and it is the
        // rule that lets a mode be added at all: the unknown name is ignored, the known field is not.
        let future = serde_json::json!({"enabled": false, "mode": "kaleidoscope"});
        assert_eq!(future["enabled"].as_bool(), Some(false));
        assert_eq!(future["mode"].as_str().and_then(Mode::parse), None);
    }

    /// Which capture a mode needs decides whether a switch can be free or has to restart, so getting
    /// this wrong means either a pointless restart or — much worse — an audio capture feeding the
    /// per-pixel mapping.
    #[test]
    fn only_screen_mode_needs_the_screen() {
        assert_eq!(Mode::Perimeter.family(), Family::Audio);
        assert_eq!(Mode::EdgeVu.family(), Family::Audio);
        assert_eq!(Mode::Screen.family(), Family::Screen);
        // The pair that must stay free to switch between, because comparing them is the point.
        assert_eq!(Mode::Perimeter.family(), Mode::EdgeVu.family());
    }

    /// One tick of the engine's real timestep, for the interpolator tests.
    fn tick() -> std::time::Duration {
        SCREEN_TICK
    }

    /// Drive a one-LED spring to a flat target and return what would be sent, tick by tick.
    fn run(from: u8, to: u8, ticks: u32) -> Vec<u8> {
        let mut sp = ScreenSpring::new(1);
        sp.advance(&[[from; 3]], tick()); // seeds, because the LED count changed
        let mut out = vec![[0u8; 3]; 1];
        (0..ticks)
            .map(|_| {
                sp.advance(&[[to; 3]], tick());
                sp.write_into(&mut out);
                out[0][0]
            })
            .collect()
    }

    /// The defaults must stay just *overdamped*. This is the property that makes the port pleasant
    /// rather than merely smooth: `zeta` below 1 overshoots, and a colour that visibly sails past its
    /// target and comes back reads as a bug in the strip rather than as smoothing.
    ///
    /// Asserted on the constants and then demonstrated on the output, because the arithmetic being
    /// right is not the same claim as the integrator agreeing with it.
    #[test]
    fn the_spring_is_marginally_overdamped_and_does_not_overshoot() {
        let zeta = SCREEN_DAMPING / (2.0 * SCREEN_STIFFNESS.sqrt());
        assert!(
            (1.0..1.15).contains(&zeta),
            "damping ratio {zeta:.3} is outside the just-overdamped band the defaults sit in"
        );

        // Two seconds is many multiples of the 116 ms dominant time constant, so anything above the
        // target here is real overshoot and not an unfinished approach.
        let seen = run(0, 200, SCREEN_FPS * 2);
        let peak = *seen.iter().max().unwrap();
        assert!(peak <= 200, "overshot to {peak} against a target of 200");
        assert_eq!(*seen.last().unwrap(), 200, "never actually arrived: {seen:?}");
    }

    /// A step must still land promptly — this is the "not real time" complaint, and the failure mode
    /// of every smoothing change is buying calm with responsiveness the user then misses.
    ///
    /// The bound is the spring's own dominant pole rather than a number chosen to pass: with
    /// `zeta = 1.06` the slow root is `-8.64`, so 90% of a step needs roughly `2.4 / 8.64 = 280 ms`,
    /// and 400 ms is that with room for the integrator's discretisation.
    #[test]
    fn a_hard_cut_arrives_promptly() {
        let seen = run(0, 255, SCREEN_FPS * 2);
        let at90 = seen.iter().position(|&v| v >= 229).expect("never reached 90%");
        let ms = (at90 as u32 + 1) * 1000 / SCREEN_FPS;
        assert!(ms <= 400, "a black-to-white cut took {ms} ms to get 90% there");

        // And it is properly on its way within the first two frames — a spring starts from zero
        // velocity, so the guard that matters is that it does not sit still while it builds any.
        assert!(seen[1] > 20, "after two frames a full cut had only moved to {}", seen[1]);
    }

    /// The jitter case, which is the actual complaint: a target flipping every frame between two
    /// extremes, as an LED's band does when a subject crosses a multicoloured background.
    ///
    /// Two things are asserted, and the second is the one an exponential filter fails. First the
    /// output stays near the signal's own mean rather than being dragged to one end — asymmetric
    /// smoothing biases upward, which is what made deep blacks never arrive here once before. Second,
    /// and the point of the port: the *frame-to-frame movement* is small. A filter that reacts too
    /// much is one whose output swings every frame, and a second-order system cannot, because
    /// position only moves as fast as the velocity it has had time to accumulate.
    #[test]
    fn a_flickering_picture_neither_biases_nor_swings() {
        let mut sp = ScreenSpring::new(1);
        sp.advance(&[[128; 3]], tick());
        let mut out = vec![[0u8; 3]; 1];
        let mut sent = Vec::new();
        for i in 0..(SCREEN_FPS * 4) {
            sp.advance(&[[if i % 2 == 0 { 255 } else { 0 }; 3]], tick());
            sp.write_into(&mut out);
            sent.push(out[0][0] as f32);
        }

        // Settled behaviour only: the first few frames are the approach from the seed.
        let tail = &sent[SCREEN_FPS as usize..];
        let mean = tail.iter().sum::<f32>() / tail.len() as f32;
        assert!(
            (mean - 127.5).abs() < 12.0,
            "centred on {mean:.1} rather than the signal's own average of 127.5"
        );

        let swing = tail.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        // The exponential filter this replaces moved 0.63 of a 255-count swing — about 160 counts —
        // every single frame on this input. Anything remotely near that is the old behaviour back.
        assert!(
            swing < 60.0,
            "moved {swing:.0} counts in one frame on a flickering target; that is the over-reaction \
             the spring exists to remove"
        );
    }

    /// A stall must not become a lurch. Orbit's strip is on Wi-Fi that stalls about one request in
    /// three, so a multi-second gap between ticks is ordinary, and an uncapped `dt` fed to a spring
    /// both jumps and builds a velocity it then overshoots with.
    #[test]
    fn a_long_stall_is_absorbed_rather_than_lurched_through() {
        let mut sp = ScreenSpring::new(1);
        sp.advance(&[[0; 3]], tick());
        let mut out = vec![[0u8; 3]; 1];

        sp.advance(&[[255; 3]], std::time::Duration::from_secs(30));
        sp.write_into(&mut out);
        let after = out[0][0];
        // The cap is 100 ms, so a 30 s gap may move at most as far as 100 ms of spring would.
        assert!(after < 200, "a 30 s stall jumped straight to {after}");

        // And it converges cleanly afterwards rather than ringing from stored velocity.
        for _ in 0..(SCREEN_FPS * 2) {
            sp.advance(&[[255; 3]], tick());
        }
        sp.write_into(&mut out);
        assert_eq!(out[0][0], 255, "did not settle after the stall");
    }

    /// The spring must be a pure function of (state, target, dt): same inputs, same outputs, every
    /// time. This is what makes the behaviour testable without a strip, and it would be quietly lost
    /// the moment anything in `advance` read a clock or a global.
    #[test]
    fn the_interpolator_is_deterministic() {
        let a = run(0, 190, 40);
        let b = run(0, 190, 40);
        assert_eq!(a, b, "two identical runs disagreed");
    }

    /// Sub-stepping is not a detail that can be dropped: the coefficients were tuned at HyperHDR's
    /// 50 Hz and Orbit ticks at 20, so integrating one 50 ms step would be a different spring.
    ///
    /// This pins the reason with the arithmetic in the failure message rather than merely asserting
    /// the constant, because the constant on its own looks arbitrary.
    #[test]
    fn one_tick_is_integrated_at_hyperhdrs_rate() {
        let tick_ms = 1000.0 / SCREEN_FPS as f32;
        let steps = (tick_ms / SCREEN_SUBSTEP_MS).ceil();
        assert!(steps >= 2.0, "at {SCREEN_FPS} fps a tick is one step, so the 50 Hz tuning is lost");
        let h = tick_ms / steps;
        assert!(
            h <= SCREEN_SUBSTEP_MS + 0.01,
            "sub-step of {h:.1} ms is coarser than the {SCREEN_SUBSTEP_MS} ms the constants belong to"
        );

        // The first frame of a full-scale step is the visible consequence: roughly `k*h^2` of the way
        // per sub-step, so three 16.7 ms steps move far less than one 50 ms step would.
        let first = run(0, 255, 1)[0];
        assert!(
            first < 70,
            "first frame of a full cut moved {first} counts — too far for a 20 ms integration"
        );
    }

    /// A mode with no engine behind it must still describe itself, because `orbitctl ambient mode`
    /// prints this and an empty line reads as a broken command.
    #[test]
    fn every_mode_explains_itself() {
        for m in ALL {
            assert!(m.describe().len() > 40, "{} has no real description", m.as_str());
        }
    }

    /// A typo must not select a mode. Getting "edge" when you asked for "edgy" would be discovered
    /// only by looking at the strip.
    #[test]
    fn an_unrecognised_mode_name_is_refused_rather_than_guessed() {
        assert_eq!(Mode::parse("edgy"), None);
        assert_eq!(Mode::parse(""), None);
        assert_eq!(Mode::parse("left"), None);
        // Case and stray whitespace are not typos, though — these come off a command line.
        assert_eq!(Mode::parse("  EDGE "), Some(Mode::EdgeVu));
        assert_eq!(Mode::parse("Perimeter"), Some(Mode::Perimeter));
        // Both obvious names for the second mode work, so nobody has to guess which was chosen.
        assert_eq!(Mode::parse("vu"), Some(Mode::EdgeVu));
        assert_eq!(Mode::parse("edges"), Some(Mode::EdgeVu));
        // And screen mode's aliases, which are the words the feature is actually called by.
        assert_eq!(Mode::parse("bias"), Some(Mode::Screen));
        assert_eq!(Mode::parse("Follow"), Some(Mode::Screen));
        assert_eq!(Mode::parse("display"), Some(Mode::Screen));
        // Adding those aliases must not have taken a name off another mode.
        assert_eq!(Mode::parse("all"), Some(Mode::Perimeter));
    }
}
