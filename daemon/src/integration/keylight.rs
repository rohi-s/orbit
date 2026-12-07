//! The keyboard light — a warm floor on the bottom edge of the strip, whatever the strip is doing.
//!
//! Asked for in the user's words (`docs/BACKLOG.md` #63): *"a switch of like keyboard lightening, that
//! does this, lights up the down edge of the strip regardless of the mode (screen or anything) that will
//! help me see my keyboard in darkness, even if i land on dark page of screen"*.
//!
//! ## Why this is an override and not a mode
//!
//! Every other thing the strip can do is a *source*: one of them drives the whole strip and the others
//! are off. This is not one of those. It has to survive screen following, both music modes, a static
//! colour and a saved look, without any of them knowing it exists — so it is applied in
//! [`crate::integration::wled::Wled::send_frame`], the one funnel every realtime frame passes through,
//! *after* calibration. The failure it fixes is exactly the case where a source is working correctly:
//! screen following on a dark page paints the bottom edge black, which is when the keyboard most needs
//! the light.
//!
//! ## Why it is a floor rather than a replacement
//!
//! `apply` only ever *raises* a bottom-edge pixel: if what the source painted there is already brighter
//! than the keyboard light, the source keeps it. Switching a light on must never make the keyboard
//! darker, and assigning the warm colour outright would do exactly that on a white page — the bottom
//! edge would drop from full white to a dim amber the moment the feature was enabled.
//!
//! Same shape as `calibration`'s `backlight_threshold`, which lifts a whole frame off black by comparing
//! peaks, and deliberately so: this is that floor applied to one region and stated as a colour.
//!
//! ## Why the settings are their own file
//!
//! `calibration.json` is "how this strip reproduces colour" — a property of the hardware that every
//! frame passes through. This is a preference about a feature, changed from a web page and a key
//! binding, and merging the two would mean a keyboard-light toggle rewriting the calibration file. So:
//! `~/.config/orbit/keylight.json`, loaded once at construction and saved on every change, same
//! read-field-by-field tolerance as every other config file here.

use serde::{Deserialize, Serialize};

/// The master brightness the strip is held at or above while the keyboard light is on.
///
/// Not a preference and not arbitrary: the node's firmware scales realtime frames by its own master
/// brightness (`effectiveBrightness()` in `firmware/orbitnode/ORBITNODE_v0.1/state.h`, whose comment
/// names this as the usual reason ambient lighting "appears to do nothing"). At `bri` 0 — or with the
/// strip `on: false`, which collapses to the same zero — a keyboard-light frame is sent, accepted,
/// counted, and invisible.
///
/// 64 of 255 is a quarter, which is enough for the light to read as a light while still being visibly
/// dimmer than whatever the user had before if they had dimmed the strip deliberately.
pub const MIN_MASTER_BRIGHTNESS: u8 = 64;

/// The warm end of the warmth control, in strip bytes: 2700 K incandescent.
///
/// The cold end is plain white rather than a blue-white, because nothing about a keyboard light wants
/// to be colder than the paper it is standing in for.
const WARM_END: [u8; 3] = [255, 147, 41];

/// What the keyboard light is, as persisted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyLight {
    /// Whether the bottom edge is held lit.
    pub on: bool,
    /// How bright, 0-255, before the strip's own master brightness scales it.
    pub brightness: u8,
    /// 0 is white, 1 is 2700 K incandescent.
    pub warmth: f32,
}

impl Default for KeyLight {
    fn default() -> Self {
        Self {
            // Off. A feature that lights part of the strip must not turn itself on when the file is
            // missing, which is every install before this shipped.
            on: false,
            // Enough to read a keyboard by in a dark room without competing with the screen. The user
            // is expected to move this; it is the first thing the slider is for.
            brightness: 120,
            // Warm, but not the full amber: at 1.0 the light is pleasant and the keycap legends lose
            // contrast, which is the opposite of the point.
            warmth: 0.65,
        }
    }
}

impl KeyLight {
    /// The colour a lit bottom-edge pixel is held at, in strip bytes.
    ///
    /// Pure, so the geometry tests and this can be checked without a strip. Deliberately *not* run
    /// through the calibration: the user sets these two numbers by looking at the light, so passing
    /// them through the same gains again would mean the brightness slider and the calibration's
    /// luminance gain fighting over one value.
    pub fn rgb(&self) -> [u8; 3] {
        let w = self.warmth.clamp(0.0, 1.0);
        let scale = self.brightness as f32 / 255.0;
        let mut out = [0u8; 3];
        for (i, o) in out.iter_mut().enumerate() {
            // Lerp white → 2700 K, then scale. Scaling last keeps the hue at every brightness, which
            // an early scale would not: rounding the warm channels down first flattens them to white.
            let full = 255.0 - (255.0 - WARM_END[i] as f32) * w;
            *o = (full * scale).round().clamp(0.0, 255.0) as u8;
        }
        out
    }

    /// Whether this would change anything if applied.
    pub fn is_dark(&self) -> bool {
        !self.on || self.brightness == 0
    }
}

/// Same rule as `calibration` and `automation::presets` — `XDG_CONFIG_HOME`, else `~/.config`.
fn path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit/keylight.json")
}

pub fn load() -> KeyLight {
    match std::fs::read_to_string(path()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
            tracing::warn!("keylight.json did not parse ({e}); the keyboard light stays off");
            KeyLight::default()
        }),
        Err(_) => KeyLight::default(),
    }
}

pub fn save(k: &KeyLight) -> Result<(), String> {
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let tmp = p.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(k).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("cannot replace {}: {e}", p.display()))?;
    Ok(())
}

/// Make sure a keyboard-light frame can actually be seen, and say what had to be changed.
///
/// Two things can swallow it, both of them in the node's firmware rather than here:
///
/// * **`on: false`.** `effectiveBrightness()` returns 0 and the frame is scaled to black. The firmware's
///   own comment: *"if ambient lighting appears to do nothing, the usual reason is that the strip is
///   `on: false` and the frames are arriving and being scaled to black."*
/// * **`bri` near zero**, for the same reason with less finality.
///
/// So switching the keyboard light on switches the strip on. That is a write to the device, on an
/// explicit request from the user — not an automatic action, and it deliberately does not touch
/// `lights.json`'s record of which *source* was asked for, because the strip's power is not what the
/// keyboard light is a preference about.
///
/// `streaming` says whether something is already sending frames. When nothing is, one frame goes out
/// immediately so the light appears at once rather than at the keeper's next tick; when something is,
/// that frame would be a black flash between two ambient frames, so it is skipped and the next ambient
/// frame carries the light instead.
pub async fn ensure_visible(
    wled: &crate::integration::wled::Wled,
    streaming: bool,
) -> Option<String> {
    let mut note = None;
    match wled.json_get("/json/state").await {
        Ok(v) => {
            let on = v.get("on").and_then(|x| x.as_bool()).unwrap_or(true);
            let bri = v.get("bri").and_then(|x| x.as_u64()).unwrap_or(255) as u8;
            let want_bri = bri.max(MIN_MASTER_BRIGHTNESS);
            if !on || bri < MIN_MASTER_BRIGHTNESS {
                let patch = serde_json::json!({ "on": true, "bri": want_bri });
                match wled.json_post("/json/state", patch).await {
                    Ok(()) => {
                        note = Some(if !on {
                            "the strip was off, so it was switched on — realtime frames at an off \
                             strip are scaled to black by the node's firmware"
                                .to_string()
                        } else {
                            format!(
                                "the strip's master brightness was {bri}, raised to {want_bri}: the \
                                 node scales realtime frames by it, so below that the keyboard light \
                                 is invisible"
                            )
                        });
                    }
                    Err(e) => {
                        note = Some(format!(
                            "the strip is off or nearly dark and would not accept a power change \
                             ({e}), so the keyboard light may not be visible"
                        ));
                    }
                }
            }
        }
        Err(e) => {
            // Not fatal. The UDP path does not need the HTTP server that just failed, so the light may
            // well work; what cannot be done is checking.
            tracing::info!("could not read the strip's power before lighting the keyboard: {e}");
        }
    }
    if !streaming {
        // Black everywhere; `send_frame` paints the bottom edge. Sending the base rather than the
        // finished frame keeps the override in exactly one place.
        let n = wled.led_count().await;
        if let Err(e) = wled.set_pixels(&vec![[0, 0, 0]; n]).await {
            tracing::info!("the first keyboard-light frame did not go out: {e}");
        }
    }
    note
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_off_so_an_install_without_the_file_changes_nothing() {
        let k = KeyLight::default();
        assert!(!k.on);
        assert!(k.is_dark(), "off must apply nothing at all");
    }

    #[test]
    fn warmth_zero_is_white_and_warmth_one_is_incandescent() {
        let cold = KeyLight { on: true, brightness: 255, warmth: 0.0 };
        assert_eq!(cold.rgb(), [255, 255, 255]);
        let warm = KeyLight { on: true, brightness: 255, warmth: 1.0 };
        assert_eq!(warm.rgb(), WARM_END);
    }

    #[test]
    fn brightness_scales_without_losing_the_hue() {
        let full = KeyLight { on: true, brightness: 255, warmth: 1.0 }.rgb();
        let half = KeyLight { on: true, brightness: 128, warmth: 1.0 }.rgb();
        assert_eq!(half[0], 128, "red tracks the brightness: {half:?}");
        // The ratios survive the halving, which is what "keeps the hue" means. One byte of rounding
        // slack, because these are u8s.
        let ratio_full = full[1] as f32 / full[0] as f32;
        let ratio_half = half[1] as f32 / half[0] as f32;
        assert!(
            (ratio_full - ratio_half).abs() < 0.02,
            "hue drifted between {full:?} and {half:?}"
        );
    }

    #[test]
    fn brightness_zero_is_black_and_counts_as_dark() {
        let k = KeyLight { on: true, brightness: 0, warmth: 0.5 };
        assert_eq!(k.rgb(), [0, 0, 0]);
        assert!(k.is_dark(), "on at brightness 0 must be treated as off, not as a black floor");
    }

    #[test]
    fn warmth_outside_the_range_is_clamped_rather_than_extrapolated() {
        let over = KeyLight { on: true, brightness: 255, warmth: 4.0 };
        assert_eq!(over.rgb(), WARM_END, "warmth above 1 must not overshoot into a deeper amber");
        let under = KeyLight { on: true, brightness: 255, warmth: -2.0 };
        assert_eq!(under.rgb(), [255, 255, 255]);
    }

    /// A file written by an older build has no `warmth`; a file written by a newer one may have fields
    /// this build does not know. Neither may cost the user their setting.
    #[test]
    fn a_partial_or_unfamiliar_file_still_loads() {
        let k: KeyLight = serde_json::from_str(r#"{"on":true,"brightness":200}"#).unwrap();
        assert!(k.on);
        assert_eq!(k.brightness, 200);
        assert_eq!(k.warmth, KeyLight::default().warmth, "a missing field takes the default");
        let k2: KeyLight = serde_json::from_str(r#"{"on":true,"span_pct":50}"#).unwrap();
        assert!(k2.on, "an unknown field must not reject the file");
    }
}
