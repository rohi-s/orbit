//! What the strip is actually told, after taste and after the strip's own inaccuracies.
//!
//! Ported from HyperHDR's `color.channelAdjustment` (`sources/base/schema/schema-color.json` and the
//! infinite-colour engine), with the parts that do not apply here left out — see the bottom of this note.
//!
//! ## Why this exists at all
//!
//! *"the led strip color selected from the phone doesnt reflect truly."* That particular report turned out
//! to be a pink swatch rather than a pipeline fault, but the underlying complaint is real and permanent: an
//! addressable LED is not a calibrated display. Its red is usually too strong, its blue too weak, and its
//! white has a colour cast — and none of that can be fixed by sending better numbers, only by sending
//! *corrected* ones.
//!
//! The user's own HyperHDR database has every one of these at identity (`red: [255,0,0]`,
//! `saturationGain: 1`, `temperatureSetting: "disabled"`), so nothing is being reproduced here from their
//! configuration — this is a capability they had and never used. That is worth saying plainly, because it
//! means the defaults below must be **exact identity**: switching Orbit to this code must change nothing
//! at all until somebody deliberately turns a knob.
//!
//! ## The order of operations, which is the whole design
//!
//! Applied per LED, in this order, and the order is not arbitrary:
//!
//! 1. **saturation gain** — in HSV, because saturation is not a channel and cannot be scaled per-channel;
//! 2. **luminance gain** — scales value, after saturation so it does not change how saturated the result is;
//! 3. **colour temperature** — a per-channel multiplier, i.e. a white-point tint;
//! 4. **per-channel white and black level** — the strip's own correction: map 0..255 onto black..white for
//!    each channel independently. This is last of the colour stages because it describes the *hardware*,
//!    and everything above it describes intent;
//! 5. **backlight floor** — a minimum, applied after everything, so a floor really is a floor.
//!
//! Gamma is **not** in this list, and that is deliberate: it is already applied upstream in
//! `ScreenGrid::mean`, in linear light, where it belongs. Applying it again here would double it.
//!
//! ## What is deliberately not here
//!
//! HyperHDR's full `channelAdjustment` also carries target colours for red, green, blue, cyan, magenta,
//! yellow, white and black — a nine-point colour correction, effectively a small matrix. Left out because
//! asking somebody to guess eight triples by eye is worse than the five knobs above, not because something
//! better is coming: **HyperHDR's LUT calibrator is not that something.** It calibrates the *capture
//! path's* colour space (YUV range, BT.709 vs BT.2020, transfer curve) from a test MP4 played into an HDMI
//! grabber, and never measures an LED at all. Truly calibrating this strip would need a colorimeter
//! pointed at it. See `docs/BACKLOG.md` #17b.

use serde::{Deserialize, Serialize};

/// A per-LED deadband on the 8-bit output.
///
/// HyperHDR's `antiFlickeringFilter`. The mechanism, from `LedDevice.cpp`: keep the previous value unless
/// the new one differs by more than half a count. Without it, a value sitting near a rounding boundary —
/// say an average that wanders between 10.4 and 10.6 — alternates between 10 and 11 forever, and on a
/// wall wash that reads as a faint shimmer that never settles.
///
/// HyperHDR turns this *off* for drivers with deeper than 8-bit output, saying they "do not need it".
/// Orbit's wire is 8 bits per channel over realtime UDP, so it is exactly the case the filter is for.
#[derive(Debug, Default)]
pub struct AntiFlicker {
    last: Vec<[u8; 3]>,
}

impl AntiFlicker {
    /// Filter a whole frame in place.
    ///
    /// A change of **more than one count** on any channel commits the whole pixel. Per-pixel rather than
    /// per-channel, because committing one channel and holding another shifts the hue of a pixel that was
    /// only meant to get slightly brighter, which is a worse artefact than the shimmer.
    pub fn filter(&mut self, px: &mut [[u8; 3]]) {
        if self.last.len() != px.len() {
            // First frame, or the strip length changed. Nothing to compare against; adopt and pass through.
            self.last = px.to_vec();
            return;
        }
        for (i, p) in px.iter_mut().enumerate() {
            let old = self.last[i];
            let moved = (0..3).any(|c| p[c].abs_diff(old[c]) > 1);
            if moved {
                self.last[i] = *p;
            } else {
                *p = old;
            }
        }
    }

    pub fn reset(&mut self) {
        self.last.clear();
    }
}

/// Named white points, as multipliers.
///
/// HyperHDR offers `cold`/`neutral`/`warm`/`custom` and keeps the preset multipliers in code rather than
/// in its schema, so these are not its numbers — they are the standard blackbody approximation evaluated
/// at 8000 K, 6500 K and 3400 K and normalised so the largest channel is 1.0. Normalising matters: a
/// temperature that scaled every channel up would just be a brightness control wearing a disguise.
pub fn temperature_preset(name: &str) -> Option<[f32; 3]> {
    Some(match name {
        "disabled" | "" => [1.0, 1.0, 1.0],
        "cold" => [0.85, 0.92, 1.0],
        "neutral" => [1.0, 1.0, 1.0],
        "warm" => [1.0, 0.78, 0.55],
        _ => return None,
    })
}

fn one() -> f32 {
    1.0
}
fn white_default() -> [u8; 3] {
    [255, 255, 255]
}
/// Explicit rather than `String::default`, so a `{}` file deserialises to the same struct `Default`
/// builds — otherwise the two differ by `""` vs `"disabled"`, which behave identically and compare
/// unequal, and that difference leaks into anything that reports or diffs the configuration.
fn disabled() -> String {
    "disabled".into()
}

/// Everything that shapes a colour on its way out. Identity by default, in every field.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Calibration {
    /// Per-channel maximum. `[255,255,255]` is untouched; dropping red to 220 tames a strip whose red
    /// is too strong, which is the single most common fault on cheap addressable LEDs.
    #[serde(default = "white_default")]
    pub white: [u8; 3],
    /// Per-channel minimum, for a strip whose channels do not all reach zero together.
    #[serde(default)]
    pub black: [u8; 3],
    /// >1 more colourful, <1 towards grey. HyperHDR's `saturationGain`.
    #[serde(default = "one")]
    pub saturation_gain: f32,
    /// >1 brighter, <1 dimmer, applied to HSV value. HyperHDR's `luminanceGain`.
    #[serde(default = "one")]
    pub luminance_gain: f32,
    /// `disabled` / `cold` / `neutral` / `warm`, or `custom` to use [`Self::temperature_rgb`].
    #[serde(default = "disabled")]
    pub temperature: String,
    /// The multiplier used when [`Self::temperature`] is `custom`. HyperHDR's
    /// `temperatureRed`/`Green`/`Blue`.
    #[serde(default = "white_default")]
    pub temperature_rgb: [u8; 3],
    /// The strip never goes darker than this fraction of full, 0..1. HyperHDR's `backlightThreshold`.
    ///
    /// The user's own HyperHDR has 0.0039 — one count of 255, i.e. "never completely off". Default 0 here,
    /// because a floor is a visible change and defaults must not make one.
    #[serde(default)]
    pub backlight_threshold: f32,
    /// Whether the floor keeps the pixel's hue or is neutral white. HyperHDR's `backlightColored`.
    #[serde(default)]
    pub backlight_colored: bool,
    /// The [`AntiFlicker`] deadband.
    #[serde(default)]
    pub anti_flicker: bool,
}

impl Default for Calibration {
    fn default() -> Self {
        Self {
            white: [255, 255, 255],
            black: [0, 0, 0],
            saturation_gain: 1.0,
            luminance_gain: 1.0,
            temperature: "disabled".into(),
            temperature_rgb: [255, 255, 255],
            backlight_threshold: 0.0,
            backlight_colored: false,
            anti_flicker: false,
        }
    }
}

impl Calibration {
    /// True when this would change nothing, so the whole stage can be skipped.
    ///
    /// Worth having as a real check rather than a comment: screen-following runs this 99 times per frame
    /// at up to 30 fps, and the overwhelmingly common case is that nobody has configured anything.
    pub fn is_identity(&self) -> bool {
        self.white == [255, 255, 255]
            && self.black == [0, 0, 0]
            && (self.saturation_gain - 1.0).abs() < 1e-6
            && (self.luminance_gain - 1.0).abs() < 1e-6
            && self.tint() == [1.0, 1.0, 1.0]
            && self.backlight_threshold <= 0.0
    }

    /// The white-point multiplier this configuration asks for.
    fn tint(&self) -> [f32; 3] {
        if self.temperature == "custom" {
            let m = self.temperature_rgb;
            // Normalised against the largest channel, so `custom` cannot be used as a brightness boost —
            // `[255,255,255]` and `[128,128,128]` mean the same white point, which is what a *temperature*
            // means. Brightness is `luminance_gain`, one field up.
            let max = m.iter().copied().max().unwrap_or(255).max(1) as f32;
            return [m[0] as f32 / max, m[1] as f32 / max, m[2] as f32 / max];
        }
        temperature_preset(&self.temperature).unwrap_or([1.0, 1.0, 1.0])
    }

    /// Apply every stage to one colour. See the module note for why this order.
    pub fn apply(&self, rgb: [u8; 3]) -> [u8; 3] {
        if self.is_identity() {
            return rgb;
        }
        let mut f = [rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0];

        // 1 & 2 — saturation and value, in HSV. Hue is never touched: a bias light whose hue drifts from
        // the screen's is worse than one that is merely too pale, and hue is the thing the eye checks.
        if (self.saturation_gain - 1.0).abs() > 1e-6 || (self.luminance_gain - 1.0).abs() > 1e-6 {
            let (h, s, v) = rgb_to_hsv(f);
            f = hsv_to_rgb(
                h,
                (s * self.saturation_gain).clamp(0.0, 1.0),
                (v * self.luminance_gain).clamp(0.0, 1.0),
            );
        }

        // 3 — white point.
        let t = self.tint();
        for c in 0..3 {
            f[c] *= t[c];
        }

        // 4 — the strip's own range, per channel.
        for c in 0..3 {
            let lo = self.black[c] as f32 / 255.0;
            let hi = self.white[c] as f32 / 255.0;
            f[c] = lo + (hi - lo) * f[c].clamp(0.0, 1.0);
        }

        // 5 — the floor, last, so it is genuinely a floor.
        if self.backlight_threshold > 0.0 {
            let floor = self.backlight_threshold.clamp(0.0, 1.0);
            let peak = f[0].max(f[1]).max(f[2]);
            if peak < floor {
                if self.backlight_colored && peak > 1e-6 {
                    // Lift towards the floor keeping the hue. Scaling rather than adding, because adding a
                    // constant to all three channels desaturates whatever colour was there.
                    let k = floor / peak;
                    for c in 0..3 {
                        f[c] *= k;
                    }
                } else {
                    f = [floor, floor, floor];
                }
            }
        }

        [to_byte(f[0]), to_byte(f[1]), to_byte(f[2])]
    }
}

fn to_byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn rgb_to_hsv(c: [f32; 3]) -> (f32, f32, f32) {
    let (r, g, b) = (c[0], c[1], c[2]);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d < 1e-9 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let s = if max < 1e-9 { 0.0 } else { d / max };
    (if h < 0.0 { h + 360.0 } else { h }, s, max)
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let c = v * s;
    let hp = (h / 60.0).rem_euclid(6.0);
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    [r + m, g + m, b + m]
}

// ── persistence ─────────────────────────────────────────────────────────────

/// Same rule as `automation::presets` — `XDG_CONFIG_HOME`, else `~/.config`.
fn path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit/calibration.json")
}

pub fn load() -> Calibration {
    match std::fs::read_to_string(path()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
            // Loudly, and then identity. A calibration file that fails to parse must not silently
            // become somebody's half-applied settings.
            tracing::warn!("calibration.json did not parse ({e}); using identity");
            Calibration::default()
        }),
        Err(_) => Calibration::default(),
    }
}

pub fn save(c: &Calibration) -> Result<(), String> {
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let tmp = p.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(c).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("cannot replace {}: {e}", p.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The most important test in the file. Switching to this code must change nothing.
    #[test]
    fn the_default_is_exact_identity_for_every_colour() {
        let c = Calibration::default();
        assert!(c.is_identity());
        for v in [
            [0u8, 0, 0], [255, 255, 255], [255, 0, 0], [0, 255, 0], [0, 0, 255],
            [1, 2, 3], [128, 128, 128], [200, 50, 20], [17, 200, 99], [254, 1, 128],
        ] {
            assert_eq!(c.apply(v), v, "identity must not touch {v:?}");
        }
    }

    #[test]
    fn a_channel_maximum_scales_only_that_channel() {
        let c = Calibration { white: [200, 255, 255], ..Default::default() };
        assert!(!c.is_identity());
        assert_eq!(c.apply([255, 255, 255]), [200, 255, 255]);
        // And it scales proportionally rather than clipping.
        assert_eq!(c.apply([128, 128, 128]), [100, 128, 128]);
        assert_eq!(c.apply([0, 0, 0]), [0, 0, 0]);
    }

    #[test]
    fn a_channel_minimum_lifts_the_bottom_without_moving_the_top() {
        let c = Calibration { black: [10, 0, 0], ..Default::default() };
        assert_eq!(c.apply([0, 0, 0]), [10, 0, 0]);
        assert_eq!(c.apply([255, 255, 255]), [255, 255, 255]);
    }

    #[test]
    fn saturation_gain_moves_saturation_and_leaves_hue_alone() {
        let c = Calibration { saturation_gain: 0.0, ..Default::default() };
        // Fully desaturated red is grey at red's own value — not black, and not white.
        assert_eq!(c.apply([255, 0, 0]), [255, 255, 255]);
        let half = Calibration { saturation_gain: 0.5, ..Default::default() };
        let out = half.apply([255, 0, 0]);
        assert_eq!(out[0], 255, "the peak channel stays: {out:?}");
        assert!(out[1] > 100 && out[1] < 160, "green lifts about half way: {out:?}");
        assert_eq!(out[1], out[2], "red's two minor channels stay equal, so the hue held: {out:?}");
    }

    #[test]
    fn luminance_gain_scales_brightness() {
        let c = Calibration { luminance_gain: 0.5, ..Default::default() };
        assert_eq!(c.apply([200, 100, 50]), [100, 50, 25]);
    }

    /// A temperature is a white point, never a brightness control — so `custom` is normalised and
    /// `[128,128,128]` must mean exactly what `[255,255,255]` means.
    #[test]
    fn a_custom_temperature_is_normalised() {
        let a = Calibration {
            temperature: "custom".into(),
            temperature_rgb: [255, 255, 255],
            ..Default::default()
        };
        let b = Calibration {
            temperature: "custom".into(),
            temperature_rgb: [128, 128, 128],
            ..Default::default()
        };
        assert!(a.is_identity() && b.is_identity(), "both are the same white point: no-ops");
        assert_eq!(a.apply([200, 100, 50]), b.apply([200, 100, 50]));

        let warm = Calibration {
            temperature: "custom".into(),
            temperature_rgb: [255, 200, 150],
            ..Default::default()
        };
        let out = warm.apply([255, 255, 255]);
        assert_eq!(out[0], 255, "the largest channel is untouched: {out:?}");
        assert!(out[2] < out[1] && out[1] < out[0], "and it tilts warm: {out:?}");
    }

    #[test]
    fn the_named_presets_exist_and_disabled_is_identity() {
        assert_eq!(temperature_preset("disabled"), Some([1.0, 1.0, 1.0]));
        assert_eq!(temperature_preset("neutral"), Some([1.0, 1.0, 1.0]));
        assert!(temperature_preset("warm").unwrap()[2] < 1.0, "warm should cut blue");
        assert!(temperature_preset("cold").unwrap()[0] < 1.0, "cold should cut red");
        assert!(temperature_preset("nonsense").is_none());
        // An unknown name must not silently tint. `tint` falls back to identity.
        let c = Calibration { temperature: "nonsense".into(), ..Default::default() };
        assert_eq!(c.apply([200, 100, 50]), [200, 100, 50]);
    }

    #[test]
    fn the_backlight_floor_keeps_the_strip_off_black() {
        let c = Calibration { backlight_threshold: 0.1, ..Default::default() };
        let out = c.apply([0, 0, 0]);
        assert_eq!(out, [26, 26, 26], "black is lifted to the floor");
        // Anything already above the floor is untouched.
        assert_eq!(c.apply([200, 100, 50]), [200, 100, 50]);
    }

    #[test]
    fn a_coloured_floor_keeps_the_hue_and_a_neutral_one_does_not() {
        let col = Calibration {
            backlight_threshold: 0.2,
            backlight_colored: true,
            ..Default::default()
        };
        let out = col.apply([10, 5, 0]);
        assert_eq!(out[0], 51, "lifted to the floor: {out:?}");
        assert!(out[1] > 0 && out[1] < out[0], "and still reddish: {out:?}");

        let neutral = Calibration { backlight_threshold: 0.2, ..Default::default() };
        let out = neutral.apply([10, 5, 0]);
        assert_eq!(out, [51, 51, 51], "a neutral floor is grey");
    }

    /// A coloured floor on true black has no hue to keep, so it must not divide by zero.
    #[test]
    fn a_coloured_floor_on_black_falls_back_to_neutral() {
        let c = Calibration {
            backlight_threshold: 0.2,
            backlight_colored: true,
            ..Default::default()
        };
        assert_eq!(c.apply([0, 0, 0]), [51, 51, 51]);
    }

    #[test]
    fn stages_compose_in_the_documented_order() {
        // White level after temperature: a warm tint then a red ceiling should show both.
        let c = Calibration {
            white: [200, 255, 255],
            temperature: "custom".into(),
            temperature_rgb: [255, 128, 128],
            ..Default::default()
        };
        let out = c.apply([255, 255, 255]);
        assert_eq!(out[0], 200, "red hits its ceiling: {out:?}");
        assert_eq!(out[1], 128, "green keeps the tint: {out:?}");
    }

    // ── the deadband ────────────────────────────────────────────────────────

    #[test]
    fn the_first_frame_passes_through_untouched() {
        let mut f = AntiFlicker::default();
        let mut px = vec![[10u8, 20, 30], [1, 2, 3]];
        f.filter(&mut px);
        assert_eq!(px, vec![[10, 20, 30], [1, 2, 3]]);
    }

    /// The shimmer this exists to stop: a value wandering by one count.
    #[test]
    fn a_one_count_wobble_is_held() {
        let mut f = AntiFlicker::default();
        let mut px = vec![[10u8, 20, 30]];
        f.filter(&mut px);
        let mut next = vec![[11u8, 19, 30]];
        f.filter(&mut next);
        assert_eq!(next, vec![[10, 20, 30]], "a one-count move should not be emitted");
    }

    #[test]
    fn a_real_change_is_committed_and_becomes_the_new_reference() {
        let mut f = AntiFlicker::default();
        let mut px = vec![[10u8, 20, 30]];
        f.filter(&mut px);
        let mut next = vec![[40u8, 20, 30]];
        f.filter(&mut next);
        assert_eq!(next, vec![[40, 20, 30]]);
        // Held against the *new* value, not the original.
        let mut third = vec![[41u8, 20, 30]];
        f.filter(&mut third);
        assert_eq!(third, vec![[40, 20, 30]]);
    }

    /// Per-pixel, not per-channel: committing one channel while holding another shifts the hue of a
    /// pixel that was only meant to get slightly brighter.
    #[test]
    fn a_committed_pixel_commits_all_three_channels() {
        let mut f = AntiFlicker::default();
        let mut px = vec![[10u8, 20, 30]];
        f.filter(&mut px);
        let mut next = vec![[40u8, 21, 29]];
        f.filter(&mut next);
        assert_eq!(next, vec![[40, 21, 29]], "the whole pixel moves together");
    }

    #[test]
    fn a_length_change_resets_rather_than_mismatching() {
        let mut f = AntiFlicker::default();
        let mut px = vec![[10u8, 20, 30]];
        f.filter(&mut px);
        let mut longer = vec![[1u8, 1, 1], [2, 2, 2]];
        f.filter(&mut longer);
        assert_eq!(longer, vec![[1, 1, 1], [2, 2, 2]], "a new strip length passes through");
    }

    #[test]
    fn round_trips_through_json() {
        let c = Calibration {
            white: [200, 255, 250],
            black: [2, 0, 0],
            saturation_gain: 1.2,
            luminance_gain: 0.9,
            temperature: "warm".into(),
            temperature_rgb: [255, 255, 255],
            backlight_threshold: 0.02,
            backlight_colored: true,
            anti_flicker: true,
        };
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Calibration>(&s).unwrap(), c);
        // And an empty object is identity, so a hand-written file cannot half-configure the strip.
        assert_eq!(serde_json::from_str::<Calibration>("{}").unwrap(), Calibration::default());
    }
}
