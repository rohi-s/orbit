//! One light interface over two backends: WLED driven directly, or HyperHDR.
//!
//! ## Why there are two
//!
//! HyperHDR is the better arrangement *when it works*. It owns the screen grabber, arbitrates between
//! sources with a priority model, and Orbit only has to name a colour and a priority. That is what
//! [`super::hyperhdr`] does, and it is kept.
//!
//! It cannot work on this installation, for a reason outside Orbit: WLED 16.0.1 on this ESP32-C3 will not
//! answer `/json/info` promptly, HyperHDR needs that endpoint to learn the LED count before it will start,
//! and so it never starts — `Device 'wled' is disabled due to an error: 'Empty WLED config'`, then a
//! reconnect once a second, sixty times. Measured consequence: while HyperHDR was retrying, WLED's
//! `/json/state` slowed from 1.1 s to 5.4 s, so the failure degrades the device it is failing to reach.
//!
//! [`super::wled`] talks to the strip over its realtime UDP protocol instead, which touches none of that.
//! Confirmed on the live strip: WLED reports `live=true, lm=UDP, lip=<this laptop>` while frames flow.
//!
//! ## How the backend is chosen
//!
//! WLED-direct is preferred, because it is one hop instead of two and because it is the one that works
//! here. HyperHDR is used when the strip does not answer directly but HyperHDR does — which is the
//! arrangement on a machine where HyperHDR owns the LEDs over a serial or SPI connection Orbit cannot see.
//!
//! The choice is cached and re-probed, rather than made per call: deciding would otherwise cost an HTTP
//! round trip on a device known to stall, twenty-five times a second during ambient playback.
//!
//! ## What `priority` means now
//!
//! Nothing, on the WLED-direct path, and the parameter is kept only so the call sites did not all have to
//! change. Realtime UDP has no priority model: data that arrives wins for as long as it keeps arriving,
//! and stopping hands the strip back. That is the same *effect* the priority model was chosen for —
//! override, then release with no saved state — reached by a simpler route. The HyperHDR path still
//! honours it properly.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::RwLock;

use super::hyperhdr::{HyperHdr, Stream as HyperStream, DEFAULT_PRIORITY};
use super::wled::Wled;

/// How long a backend choice is trusted before re-probing.
const PROBE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// How long "no lights" is believed before probing again.
///
/// Much shorter than [`PROBE_TTL`] because the two answers are not symmetrical: having found a strip,
/// re-asking is waste, but having failed to find one, the interesting case is that it has just been
/// switched on. Long enough that a burst of calls costs one probe, short enough that nobody waits.
const NEGATIVE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// The strip, addressed directly over realtime UDP.
    WledDirect,
    /// HyperHDR, which owns the LEDs itself.
    HyperHdr,
    /// Neither answered.
    None,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Backend::WledDirect => "wled-direct",
            Backend::HyperHdr => "hyperhdr",
            Backend::None => "none",
        }
    }
}

/// Well-known WLED effect ids.
///
/// `/json/eff` would give the authoritative list, and on this device it times out like `/json/info` does —
/// so the handful worth naming are mapped here, and anything else may be given as a number. These ids are
/// stable across WLED versions for the core effects; a name that is not in this list falls through to
/// HyperHDR rather than being guessed at.
const WLED_EFFECTS: &[(&str, u8)] = &[
    ("solid", 0),
    ("blink", 1),
    ("breathe", 2),
    ("wipe", 3),
    ("random colors", 8),
    ("colorloop", 8),
    ("rainbow", 9),
    ("scan", 10),
    ("fade", 12),
    ("theater", 13),
    ("running", 15),
    ("saw", 16),
    ("twinkle", 17),
    ("dissolve", 18),
    ("sparkle", 20),
    ("strobe", 23),
    ("android", 25),
    ("chase", 28),
    ("colorful", 30),
    ("fireworks", 42),
    ("rain", 43),
    ("fire flicker", 45),
    ("gradient", 46),
    ("loading", 47),
    ("police", 48),
    ("bpm", 68),
    ("noise", 70),
    ("candle", 88),
];

/// Which backend is live, plus both backends' own reports.
///
/// `reachable` and `reason` are named to match what the HyperHDR status carried, because several call
/// sites branch on exactly those two and there is no reason to make them care which backend answered.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LightStatus {
    pub reachable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub backend: String,
    pub wled: super::wled::WledStatus,
    pub hyperhdr: super::hyperhdr::Status,
}

pub struct Light {
    wled: Arc<Wled>,
    hyper: Arc<HyperHdr>,
    chosen: RwLock<(Backend, std::time::Instant)>,
    /// Whether [`Light::flash`] does anything. The phone's "react to notifications" switch.
    ///
    /// A gate here rather than at each call site, because the preference is about the *lights*, not
    /// about notifications: whatever else learns to blink the strip should be governed by the same
    /// switch without having to remember to ask.
    notify_flash: AtomicBool,
    /// The colour a flash is currently claiming, when it started, and when it expires.
    ///
    /// The **start** is held as well as the end so a streaming engine can work out how far through
    /// the flash it is. That is what lets the ripple (#42) animate: without it, the only question
    /// answerable is "is a flash live", and a travelling front needs "how far through".
    ///
    /// Read by the ambient engine once per frame and painted over the picture — which is the only way
    /// a flash is visible at all while the strip is being streamed to. See [`Light::flash`].
    flash: RwLock<Option<(std::time::Instant, std::time::Instant, [u8; 3])>>,
    /// When Orbit started listening, or `None`. Drives the breathing glow the ambient loops composite.
    ///
    /// An instant rather than a bool, because the animation needs elapsed time — and for the same reason
    /// the flash stores its start: a frame counter would make the breath's speed depend on how busy the
    /// screen is.
    listening: RwLock<Option<std::time::Instant>>,
}

impl Light {
    pub fn new(wled: Arc<Wled>, hyper: Arc<HyperHdr>) -> Arc<Self> {
        Arc::new(Self {
            wled,
            hyper,
            // Deliberately stale, so the first call probes rather than trusting a guess made before the
            // network was up.
            chosen: RwLock::new((Backend::None, std::time::Instant::now() - PROBE_TTL * 2)),
            // On by default, matching the behaviour that existed before there was a switch. A new
            // preference that silently turns an existing feature off is a regression wearing a
            // feature's clothes.
            notify_flash: AtomicBool::new(true),
            flash: RwLock::new(None),
            listening: RwLock::new(None),
        })
    }

    /// Whether notification flashes are allowed. Persisted by the caller — see `plugin::lights`.
    pub fn notify_flash_enabled(&self) -> bool {
        self.notify_flash.load(Ordering::Relaxed)
    }

    pub fn set_notify_flash(&self, on: bool) {
        let was = self.notify_flash.swap(on, Ordering::Relaxed);
        if was != on {
            tracing::info!(on, "notification flashes on the strip toggled");
        }
    }

    /// The colour a flash is claiming right now, if one is still live.
    ///
    /// Polled by the ambient engines rather than pushed, because the engines already have a frame
    /// clock and a push would need somewhere to push *to* — this module deliberately knows nothing
    /// about whether anything is streaming.
    ///
    /// Expiry is checked on read rather than by a timer: a timer would be a task per flash for a
    /// value nobody may ever look at.
    pub async fn active_flash(&self) -> Option<[u8; 3]> {
        self.active_flash_phase().await.map(|(rgb, _)| rgb)
    }

    /// The live flash's colour and how far through it is, 0.0 → 1.0.
    ///
    /// The phase is what the top-edge ripple animates against. Derived from the stored start and end
    /// rather than counted in frames, because the frame rate is not constant — the screen source runs
    /// 4.6 fps against an idle desktop and about 30 while something animates, so a per-frame counter
    /// would make the ripple travel at a speed that depended on what was on screen.
    pub async fn active_flash_phase(&self) -> Option<([u8; 3], f32)> {
        let g = self.flash.read().await;
        let (from, until, rgb) = (*g)?;
        let now = std::time::Instant::now();
        if until <= now {
            return None;
        }
        let span = until.duration_since(from).as_secs_f32();
        let done = now.duration_since(from).as_secs_f32();
        // A zero-length flash would divide by zero; treat it as just begun rather than as finished,
        // so a caller still gets one frame of it.
        let phase = if span > 1e-6 { (done / span).clamp(0.0, 1.0) } else { 0.0 };
        Some((rgb, phase))
    }

    /// Mark the strip as showing the listening glow, or stop.
    ///
    /// Deliberately not gated on `notify_flash`: that preference is about *notifications*, and somebody
    /// who turned notification flashes off has not thereby asked for the microphone indicator to be
    /// hidden. An indicator that a room mic is live is not decoration.
    pub async fn set_listening(&self, on: bool) {
        let mut g = self.listening.write().await;
        *g = if on { Some(std::time::Instant::now()) } else { None };
    }

    /// How long the listening glow has been up, if it is.
    pub async fn listening_for(&self) -> Option<f32> {
        let g = self.listening.read().await;
        g.map(|since| since.elapsed().as_secs_f32())
    }

    pub fn wled(&self) -> &Arc<Wled> {
        &self.wled
    }

    pub fn hyperhdr(&self) -> &Arc<HyperHdr> {
        &self.hyper
    }

    /// Which backend to use, re-probing at most once per [`PROBE_TTL`].
    /// Probe the strip more than once before declaring it absent.
    ///
    /// One probe is not enough, and this is measured rather than defensive: over three consecutive
    /// requests to the strip at its own name, two answered in 0.67 s and 0.12 s and the third timed out
    /// at 6 s, with LAN ping RTT peaking at 1055 ms. Roughly a third of requests stall — the ESP32-C3's
    /// Wi-Fi, not the network. With a single probe that meant ambient lighting refused to start about a
    /// third of the time, and worse, silently *stopped* on a blip and stayed stopped, so the lights just
    /// went out with `running: false` and no explanation anybody saw.
    ///
    /// Three attempts takes a ~33% chance of a spurious "no lights" to under 4%. It is not a fix for a
    /// strip that is genuinely off — that still resolves to `None`, just a little later.
    async fn wled_reachable_with_retries(wled: &crate::integration::wled::Wled) -> bool {
        for attempt in 1..=3 {
            if wled.status().await.reachable {
                if attempt > 1 {
                    tracing::debug!(attempt, "the strip answered only on a retry — its Wi-Fi is flaky");
                }
                return true;
            }
        }
        false
    }

    pub async fn backend(&self) -> Backend {
        {
            let g = self.chosen.read().await;
            // A negative result is cached too, for a shorter time.
            //
            // It used not to be, and the cost was paid on every single call: with no strip on the
            // network, each caller re-probed WLED *and* HyperHDR and waited for both to time out. The
            // short TTL is the compromise — a strip that has just been switched on is found within a few
            // seconds, without every intervening call paying for two timeouts.
            let ttl = if g.0 == Backend::None { NEGATIVE_TTL } else { PROBE_TTL };
            if g.1.elapsed() < ttl {
                return g.0;
            }
        }
        let pick = if Self::wled_reachable_with_retries(&self.wled).await {
            Backend::WledDirect
        } else if self.hyper.status().await.reachable {
            Backend::HyperHdr
        } else {
            Backend::None
        };
        let mut g = self.chosen.write().await;
        // Only log a *change*, or a 60-second re-probe would narrate itself for ever.
        if g.0 != pick {
            tracing::info!(from = g.0.as_str(), to = pick.as_str(), "light backend changed");
        }
        *g = (pick, std::time::Instant::now());
        pick
    }

    pub async fn status(&self) -> LightStatus {
        let backend = self.backend().await;
        let wled = self.wled.status().await;
        // Reported even when unused, because "HyperHDR is not running" is the single most useful thing to
        // know when someone expected it to be the backend.
        let hyperhdr = self.hyper.status().await;
        let reason = match backend {
            Backend::None => Some(format!(
                "the strip did not answer at {} and HyperHDR is not running on 127.0.0.1:19444",
                self.wled.host()
            )),
            _ => None,
        };
        LightStatus {
            reachable: backend != Backend::None,
            reason,
            backend: backend.as_str().to_string(),
            wled,
            hyperhdr,
        }
    }

    pub async fn set_color(
        &self,
        rgb: [u8; 3],
        priority: i32,
        duration_ms: Option<u32>,
    ) -> anyhow::Result<()> {
        match self.backend().await {
            Backend::WledDirect => {
                self.wled.set_all(rgb).await?;
                // A duration is honoured by holding the colour and then releasing. HyperHDR does this
                // itself; here it has to be a task, and it is spawned rather than awaited so a blip does
                // not block the caller.
                if let Some(ms) = duration_ms {
                    let w = self.wled.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(ms as u64)).await;
                        let _ = w.clear().await;
                    });
                }
                Ok(())
            }
            Backend::HyperHdr => self.hyper.set_color(rgb, priority, duration_ms).await,
            Backend::None => Err(anyhow::anyhow!(
                "no lights: the strip did not answer at {} and HyperHDR is not running",
                self.wled.host()
            )),
        }
    }

    pub async fn set_effect(&self, name: &str, priority: i32) -> anyhow::Result<()> {
        match self.backend().await {
            Backend::WledDirect => {
                let lower = name.trim().to_lowercase();
                // A number is taken as an effect id. Useful precisely because the name list cannot be
                // fetched from this device.
                let id = match lower.parse::<u8>() {
                    Ok(n) => Some(n),
                    Err(_) => WLED_EFFECTS
                        .iter()
                        .find(|(n, _)| *n == lower)
                        .map(|(_, id)| *id),
                };
                let Some(id) = id else {
                    // Honest failure naming what can be done, rather than picking an effect at random.
                    anyhow::bail!(
                        "unknown effect {name:?}. This strip will not serve its effect list, so \
                         give an effect number, or one of: {}",
                        WLED_EFFECTS
                            .iter()
                            .map(|(n, _)| *n)
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                };
                // The legacy `/win` endpoint, not `/json/state`: it answers in milliseconds on this
                // device while the JSON endpoints stall, because the response is a few bytes.
                let host = if self.wled.host().contains(':') {
                    self.wled.host().to_string()
                } else {
                    format!("{}:80", self.wled.host())
                };
                let r = super::http::get(&host, &format!("/win&FX={id}")).await?;
                if r.status != 200 {
                    anyhow::bail!("WLED answered HTTP {} to an effect change", r.status);
                }
                Ok(())
            }
            Backend::HyperHdr => self.hyper.set_effect(name, priority).await,
            Backend::None => Err(anyhow::anyhow!("no lights are reachable")),
        }
    }

    pub async fn clear(&self, priority: i32) -> anyhow::Result<()> {
        match self.backend().await {
            Backend::WledDirect => self.wled.clear().await,
            Backend::HyperHdr => self.hyper.clear(priority).await,
            Backend::None => Ok(()),
        }
    }

    pub async fn clear_all_ours(&self) -> anyhow::Result<()> {
        match self.backend().await {
            Backend::WledDirect => self.wled.clear().await,
            Backend::HyperHdr => self.hyper.clear_all_ours().await,
            Backend::None => Ok(()),
        }
    }

    /// A brief coloured blip, for a notification. `false` if the preference has it switched off.
    ///
    /// ## What is actually visible, which is not what the priority argument suggests
    ///
    /// On the HyperHDR backend this is a genuine priority: HyperHDR holds the flash above the ambient
    /// source for `ms` and then releases it. On the **wled-direct** backend — which is the one in use
    /// here, because HyperHDR will not start against this strip at all — priority means nothing.
    /// Realtime UDP has no priority model: the last packet to arrive wins.
    ///
    /// So with the strip being streamed to, a bare `set_color` was one frame long. The ambient engines
    /// run at 20 fps, so the very next frame overwrote the flash **50 ms** later, and the `clear()`
    /// scheduled for `ms` later is a no-op on this backend by design (see `wled::clear`). A flash was
    /// therefore sent, logged, reported successful, and invisible.
    ///
    /// Hence two halves. The colour is set immediately, which is what makes a flash work when nothing
    /// is streaming; and it is *also* recorded in [`Light::flash`], which the ambient engines paint
    /// over their own picture for as long as it lasts. That is the only mechanism available on a
    /// backend where whatever arrives last wins — you have to be the thing that arrives last.
    pub async fn flash(&self, rgb: [u8; 3], ms: u32) -> anyhow::Result<bool> {
        if !self.notify_flash_enabled() {
            tracing::debug!("a notification flash was suppressed by the notify_flash preference");
            return Ok(false);
        }
        // Recorded before sending, so a streaming engine picks it up on its very next frame even if
        // the direct send below is the one that stalls.
        let now = std::time::Instant::now();
        *self.flash.write().await =
            Some((now, now + std::time::Duration::from_millis(ms as u64), rgb));
        self.set_color(rgb, super::hyperhdr::NOTIFY_PRIORITY, Some(ms)).await?;
        Ok(true)
    }

    pub async fn self_test(&self) -> String {
        match self.backend().await {
            Backend::WledDirect => self.wled.self_test().await,
            Backend::HyperHdr => self.hyper.self_test().await,
            Backend::None => format!(
                "FAIL — nothing to test: the strip did not answer at {} and HyperHDR is not running \
                 on 127.0.0.1:19444",
                self.wled.host()
            ),
        }
    }

    pub async fn open_stream(&self) -> anyhow::Result<LightStream> {
        match self.backend().await {
            // No handshake needed: the UDP socket inside `Wled` is already long-lived, which is the whole
            // reason `open_stream` existed on the HyperHDR path.
            Backend::WledDirect => Ok(LightStream::Wled(self.wled.clone())),
            Backend::HyperHdr => Ok(LightStream::Hyper(self.hyper.open_stream().await?)),
            Backend::None => Err(anyhow::anyhow!(
                "no lights: the strip did not answer at {} and HyperHDR is not running",
                self.wled.host()
            )),
        }
    }
}

/// A colour sink for ambient playback, at whatever rate the engine produces frames.
pub enum LightStream {
    Wled(Arc<Wled>),
    Hyper(HyperStream),
}

impl LightStream {
    /// Returns false when the frame could not be delivered, which is the engine's signal to stop.
    pub async fn set(&mut self, rgb: [u8; 3]) -> bool {
        match self {
            LightStream::Wled(w) => w.set_all(rgb).await.is_ok(),
            LightStream::Hyper(s) => s.set(rgb).await,
        }
    }

    pub async fn set_halves(&mut self, left: [u8; 3], right: [u8; 3]) -> bool {
        match self {
            LightStream::Wled(w) => w.set_halves(left, right).await.is_ok(),
            LightStream::Hyper(s) => s.set_halves(left, right).await,
        }
    }

    /// Edges-only VU meters, one per channel.
    ///
    /// Only the WLED-direct path can do this, and the reason is structural rather than missing work: the
    /// HyperHDR path hands over a 32x8 image and HyperHDR owns the mapping from image to pixels, so this
    /// side of the socket cannot name index 12. There it degrades to the two-halves image, which is the
    /// nearest thing HyperHDR can express. Not a silent substitution — it is logged, and the backend in
    /// use here is wled-direct (HyperHDR does not start against this strip at all; see the module note).
    pub async fn set_edge_vu(&mut self, left: [u8; 3], right: [u8; 3]) -> bool {
        match self {
            LightStream::Wled(w) => w.set_edge_vu(left, right).await.is_ok(),
            LightStream::Hyper(s) => {
                tracing::debug!(
                    "edge-VU mode needs per-index addressing, which the HyperHDR image path does not \
                     offer; falling back to the two-halves image for this frame"
                );
                s.set_halves(left, right).await
            }
        }
    }

    /// Frequency-positioned brightness: the whole strip dim, a bright region riding the spectrum.
    ///
    /// Degrades on HyperHDR exactly as [`LightStream::set_edge_vu`] does and for the identical reason —
    /// the image interface owns the image-to-pixel mapping, so nothing here can name an index.
    pub async fn set_spectrum(&mut self, left: [u8; 3], right: [u8; 3]) -> bool {
        match self {
            LightStream::Wled(w) => w.set_spectrum(left, right).await.is_ok(),
            LightStream::Hyper(s) => {
                tracing::debug!(
                    "spectrum mode needs per-index addressing, which the HyperHDR image path does \
                     not offer; falling back to the two-halves image for this frame"
                );
                s.set_halves(left, right).await
            }
        }
    }

    /// Paint an explicit per-pixel frame. What screen-following mode sends.
    ///
    /// Only the WLED-direct path can honour this, for the same structural reason as
    /// [`LightStream::set_edge_vu`]: HyperHDR's client interface takes an *image* and owns the mapping
    /// from image to pixels, so nothing here can name index 12. On that backend this degrades to the
    /// frame's mean colour — a single wash rather than a wrong geometry.
    ///
    /// That degradation is the honest one rather than a limitation worth working around: if HyperHDR is
    /// the live backend then HyperHDR owns the LEDs, and HyperHDR has its own screen grabber which is
    /// better placed to do this than a second grabber talking through it.
    pub async fn set_pixels(&mut self, px: &[[u8; 3]]) -> bool {
        match self {
            LightStream::Wled(w) => w.set_pixels(px).await.is_ok(),
            LightStream::Hyper(s) => {
                let mut sum = [0u64; 3];
                for p in px {
                    for c in 0..3 {
                        sum[c] += p[c] as u64;
                    }
                }
                let n = px.len().max(1) as u64;
                let mean = [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8];
                tracing::debug!(
                    "screen mode needs per-index addressing, which the HyperHDR image path does not \
                     offer; sending the frame's mean colour for this frame"
                );
                s.set(mean).await
            }
        }
    }

    /// How many pixels a frame for this backend should carry.
    ///
    /// Asked of the backend rather than assumed, because the geometry mapping needs the strip's real
    /// length to decide whether the hand-counted layout applies at all (see
    /// [`crate::integration::wled::screen_pixels`]).
    pub async fn led_count(&self) -> usize {
        match self {
            LightStream::Wled(w) => w.led_count().await,
            // HyperHDR is sent one colour, so the count only has to be a length the mapping accepts.
            LightStream::Hyper(_) => crate::integration::wled::LAYOUT_LEDS,
        }
    }

    pub async fn release(&mut self) -> bool {
        match self {
            LightStream::Wled(w) => w.clear().await.is_ok(),
            LightStream::Hyper(s) => s.release().await,
        }
    }
}

/// Kept so call sites that referred to the HyperHDR constant still read sensibly.
pub const PRIORITY: i32 = DEFAULT_PRIORITY;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_names_resolve_case_insensitively_and_numbers_pass_through() {
        let lookup = |name: &str| -> Option<u8> {
            let lower = name.trim().to_lowercase();
            match lower.parse::<u8>() {
                Ok(n) => Some(n),
                Err(_) => WLED_EFFECTS.iter().find(|(n, _)| *n == lower).map(|(_, i)| *i),
            }
        };
        assert_eq!(lookup("Rainbow"), Some(9));
        assert_eq!(lookup("  candle "), Some(88));
        // A number is the escape hatch for this strip, which will not serve its effect list.
        assert_eq!(lookup("42"), Some(42));
        // Unknown names must fail rather than resolve to something arbitrary.
        assert_eq!(lookup("definitely not an effect"), None);
    }

    #[test]
    fn every_mapped_effect_name_is_lowercase_so_the_lookup_can_match_it() {
        for (name, _) in WLED_EFFECTS {
            assert_eq!(*name, name.to_lowercase(), "{name} would never match");
        }
    }

    #[test]
    fn backend_names_are_stable_because_they_are_reported_over_dbus() {
        assert_eq!(Backend::WledDirect.as_str(), "wled-direct");
        assert_eq!(Backend::HyperHdr.as_str(), "hyperhdr");
        assert_eq!(Backend::None.as_str(), "none");
    }
}
