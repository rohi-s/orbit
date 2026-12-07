//! WLED, driven directly over its realtime UDP protocol.
//!
//! ## Why this exists alongside the HyperHDR client
//!
//! The original design drove the strip through HyperHDR, which is a good arrangement when HyperHDR works:
//! it owns the screen grabber, arbitrates between sources with a priority model, and Orbit only has to say
//! "this colour, this priority". The [`super::hyperhdr`] client is that, and it is kept.
//!
//! On this installation it stopped working, and not for a reason Orbit can fix. WLED 16.0.1 on an
//! ESP32-C3 serves `/json/state` fine but will not answer `/json/info` promptly — repeated eight-second
//! timeouts, measured. HyperHDR needs `/json/info` to learn the LED count before it will start, so it
//! fails with `Device 'wled' is disabled due to an error: 'Empty WLED config'` and retries once a second,
//! sixty times. That retry storm then makes the *rest* of WLED's HTTP server slow too — `/json/state` went
//! from 1.1 s to 5.4 s while HyperHDR was running — so the failure is self-worsening.
//!
//! ## The realtime protocol avoids the whole problem
//!
//! WLED's live-data path is UDP on port 21324 and does not touch the HTTP server. Sending
//! `[2, timeout, r,g,b, r,g,b, …]` (DRGB) sets every pixel; WLED holds that state until `timeout` seconds
//! after the last packet and then returns to whatever effect it was running. That gives, for free, the two
//! properties the HyperHDR client was chosen for:
//!
//! * **Override** — realtime data outranks the running effect for as long as it keeps arriving.
//! * **Release with no saved state** — stop sending and WLED restores itself. There is no "previous state"
//!   to remember, so a daemon crash mid-effect cannot leave the strip stuck.
//!
//! It is also one hop rather than two, at 300 bytes a frame.
//!
//! ## Where the LED count comes from
//!
//! `/json/state` reports `seg[0].stop`, which is the pixel count, and that endpoint answers. So the count
//! is read from there and never from `/json/info` — the endpoint that broke HyperHDR. If the read fails,
//! [`DEFAULT_LEDS`] is used, because sending a full-length frame to a shorter strip is harmless (WLED
//! ignores the surplus) while sending a short frame leaves the tail dark.
//!
//! ## Where the *geometry* comes from
//!
//! The pixel count is the only thing the device will tell us. Where each of those pixels physically sits
//! around the monitor is not discoverable at all — the strip is one electrical chain, and how it was
//! routed is a fact about the room. It was counted by hand and written down in
//! `docs/LED_STRIP_LAYOUT.md`; [`Layout`] is that table transcribed, and every positional effect here
//! derives its indices from it rather than from arithmetic on the strip length.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;

/// WLED's realtime UDP port. Fixed in WLED, not configurable per install.
pub const REALTIME_PORT: u16 = 21324;

/// The protocol byte for DRGB: three bytes per LED, in strip order, starting at pixel 0.
///
/// WARLS (1) sends index+RGB per pixel and suits sparse updates; DRGB (2) suits "set the whole strip",
/// which is what an ambient frame is. At 99 LEDs a full frame is 299 bytes, comfortably inside one
/// datagram, so there is no reason to be clever.
const PROTO_DRGB: u8 = 2;

/// Seconds WLED keeps our frame after the last packet before restoring its own effect.
///
/// Two seconds is chosen against the ambient frame rate: at 25 fps a gap this long means roughly fifty
/// consecutive frames were lost, which is a real failure rather than a hiccup, and reverting is then the
/// honest response. Shorter and a brief stall flickers the strip back to its effect; longer and a crashed
/// daemon leaves the room the wrong colour for an uncomfortable while.
const HOLD_SECS: u8 = 2;

/// Used when the pixel count cannot be read. See the module note on why over-sending is the safe error.
pub const DEFAULT_LEDS: usize = 99;

// ── The strip's physical layout ──────────────────────────────────────────────────────────────────
//
// Every number below was counted by hand off the actual strip and is written up in
// `docs/LED_STRIP_LAYOUT.md`. They are named, and the index ranges are derived from them, so that the
// only way to get the geometry wrong is to mis-transcribe the table — not to lose track of what a `45`
// somewhere in a slice expression meant.

/// Segment lengths in data order — LED 0 is the first pixel the controller drives.
///
/// The loop closes: 12 + 18 + 31 + 18 + 20 = 99, which is also what the hardware reports as
/// `seg[0].len`. That agreement between an independent hand count and the device is the reason these
/// are trusted as exact rather than approximate.
const BOTTOM_RIGHT_RUN: usize = 12;
const RIGHT_EDGE_LEN: usize = 18;
const TOP_LEN: usize = 31;
const LEFT_EDGE_LEN: usize = 18;
const BOTTOM_LEFT_RUN: usize = 20;

/// The pixel count the layout was measured at.
pub const LAYOUT_LEDS: usize =
    BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN + TOP_LEN + LEFT_EDGE_LEN + BOTTOM_LEFT_RUN;

/// First index that lights the **left** of the screen.
///
/// Deliberately not `LAYOUT_LEDS / 2`. The strip enters the frame on the bottom *right*, so the index
/// midpoint (49) is partway along the top, not the middle of anything a person can see. Splitting there
/// puts 4 right-hand pixels on the left channel and mirrors the stereo image — see [`Wled::set_halves`].
const SIDE_SPLIT: usize = BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN + TOP_LEN / 2;

/// Where each part of the strip physically is, as seen from in front of the screen.
///
/// Constructed from the strip's live pixel count rather than assumed, so a strip that is not the one
/// this was measured on cannot be indexed out of bounds.
/// First index of the bottom-left run that is still **right** of the bottom edge's centre.
///
/// The bottom is `BOTTOM_LEFT_RUN + BOTTOM_RIGHT_RUN` = 32 pixels, so its midpoint is 16 from each
/// corner. The bottom-left run starts at the bottom-left corner and climbs, so its first 16 pixels are
/// the left half and whatever remains belongs to the right — on this strip that is the last 4.
///
/// Derived rather than written down, so re-counting the strip in `LED_STRIP_LAYOUT.md` and updating the
/// segment constants moves this with it.
const BOTTOM_MID_SPLIT: usize = LAYOUT_LEDS - (BOTTOM_LEFT_RUN - (BOTTOM_LEFT_RUN + BOTTOM_RIGHT_RUN) / 2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Indices lighting the **left** of the screen, as a set rather than a range.
    ///
    /// A range cannot express this and that was a real bug: splitting the strip at a single index put
    /// **20** bottom-edge pixels on the left against **12** on the right, because the strip's seam sits
    /// 12 LEDs in from the bottom-right corner rather than at the bottom's midpoint. The left half of the
    /// screen therefore had 8 more floor pixels than the right, which is visible as soon as anything is
    /// panned — the user reported exactly that.
    ///
    /// The bottom edge is 32 pixels, so its true midpoint is 16 from each corner. Walking the bottom
    /// physically left to right the order is 79..98 then 0..11, which puts the midpoint between 94 and
    /// 95 — so the right side owns `95..99` *and* `0..45`, and is not one contiguous run. Splitting on a
    /// count of the edge's own pixels is what the user asked for, and it is also the only split that can
    /// be equal.
    pub left_side: std::collections::BTreeSet<usize>,
    /// The right-hand vertical edge. Index increases **upward**.
    pub right_edge: std::ops::Range<usize>,
    /// The left-hand vertical edge. Index increases **downward** — the opposite of the right edge,
    /// because the data comes back down this side.
    pub left_edge: std::ops::Range<usize>,
    /// False when the strip's pixel count was not [`LAYOUT_LEDS`], i.e. these ranges are clamped
    /// leftovers of a table that no longer describes the hardware.
    pub measured: bool,
}

impl Layout {
    /// Whether index `i` lights the right of the screen.
    ///
    /// Two runs, and the second is the correction: `0..45` is the bottom-right run, the right edge and
    /// the right portion of the top, exactly as before. `BOTTOM_MID_SPLIT..LAYOUT_LEDS` is the four
    /// pixels at the right-hand end of the bottom-*left* run, which are physically right of the bottom's
    /// centre even though their indices are the highest on the strip. Without them the bottom edge is
    /// split 20/12.
    fn is_right(i: usize, n: usize) -> bool {
        if n != LAYOUT_LEDS {
            // The table no longer describes this strip, so fall back to the plain midpoint. Every index
            // is a guess at that point; a guess that at least halves the strip beats a guess that also
            // claims to know where the bottom edge is.
            return i < n / 2;
        }
        i < SIDE_SPLIT || i >= BOTTOM_MID_SPLIT
    }

    /// The counted layout, clamped to a strip of `n` pixels.
    ///
    /// Clamped rather than rescaled, which is a choice about which way to be wrong. If `n` is not
    /// [`LAYOUT_LEDS`] then the strip has been re-routed or re-configured and the table is stale, so
    /// every index is a guess; keeping the counted boundaries for as much of the strip as exists at
    /// least leaves the pixels near LED 0 where they were, and `measured: false` says so. Rescaling
    /// would fabricate a whole geometry and look authoritative while doing it.
    pub fn for_len(n: usize) -> Self {
        let clamp = |r: std::ops::Range<usize>| r.start.min(n)..r.end.min(n);
        let left_edge_start = BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN + TOP_LEN;
        Self {
            // The left side is everything not on the right, so the two can never disagree about a
            // pixel or leave one unassigned.
            left_side: (0..n).filter(|i| !Self::is_right(*i, n)).collect(),
            right_edge: clamp(BOTTOM_RIGHT_RUN..BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN),
            left_edge: clamp(left_edge_start..left_edge_start + LEFT_EDGE_LEN),
            measured: n == LAYOUT_LEDS,
        }
    }

    /// Right-edge indices in bottom-to-top order.
    pub fn right_edge_from_bottom(&self) -> impl Iterator<Item = usize> + '_ {
        self.right_edge.clone()
    }

    /// Left-edge indices in bottom-to-top order — which is *descending*, and this reversal is the
    /// whole point of having these two as separate methods.
    ///
    /// The two vertical edges run in opposite index directions. A meter that grows from the floor
    /// therefore grows from index 12 upward on the right and from index 78 *downward* on the left.
    /// Filling both from their low index gives one meter growing up and the other growing down, which
    /// is wrong in the particularly unhelpful way of looking like a deliberate design choice.
    pub fn left_edge_from_bottom(&self) -> impl Iterator<Item = usize> + '_ {
        self.left_edge.clone().rev()
    }
}

/// How many LEDs of a `len`-pixel edge a channel's colour fills.
///
/// Height comes from the colour's own brightest component rather than from a separate level, because
/// the ambient engine already encodes loudness as brightness under a single gain shared across both
/// channels — that shared gain is what makes a hard-panned mix look hard-panned, and deriving a second
/// per-channel gain here would quietly undo it.
///
/// Rounds up, so any non-black channel lights at least one pixel: rounding down leaves a quiet channel
/// at zero and a fully dark edge reads as a fault rather than as quiet. Real silence is still dark,
/// because the engine hands the strip back entirely after 1.5 s below level 3.
/// A full-strip stereo frame. Pure, so the index mapping is testable without a strip on the network —
/// which matters here because this mapping was wrong for as long as it was only checkable by eye.
pub fn halves_frame(n: usize, left: [u8; 3], right: [u8; 3]) -> Vec<[u8; 3]> {
    let layout = Layout::for_len(n);
    // Right first as the base fill, then the left range painted over it: the leftover tail of an
    // unexpectedly long strip then follows the left channel rather than staying dark.
    let mut px = vec![right; n];
    for &i in &layout.left_side {
        if i < n {
            px[i] = left;
        }
    }
    px
}

/// An edges-only frame: two meters, each growing up from the bottom of the screen. Pure, for the same
/// reason as [`halves_frame`].
pub fn edge_vu_frame(n: usize, left: [u8; 3], right: [u8; 3]) -> Vec<[u8; 3]> {
    let layout = Layout::for_len(n);
    let mut px = vec![[0u8, 0, 0]; n];
    let edges: [([u8; 3], Vec<usize>); 2] = [
        (right, layout.right_edge_from_bottom().collect()),
        (left, layout.left_edge_from_bottom().collect()),
    ];
    for (rgb, indices) in edges {
        let lit = meter_height(rgb, indices.len());
        for i in indices.into_iter().take(lit) {
            px[i] = rgb;
        }
    }
    px
}

/// How dim the unfocused strip sits, as a fraction of the band colour.
///
/// *"we will lit entire strip but not with high brightness, the brightness will be on focused area"* —
/// so the floor has to be clearly visible and clearly not the focus. At 0.18 a lit wall reads as
/// present rather than as a fault, and the bright region still stands well clear of it.
const SPECTRUM_FLOOR: f32 = 0.18;

/// Width of the bright region, as a fraction of a half's full path.
///
/// The spec's own starting point: *"A gaussian falloff over roughly a fifth of the half."* A fifth of
/// the travel is a visible width of about 0.2, so sigma is half of that — a gaussian is mostly inside
/// ±1 sigma either side.
const SPECTRUM_SIGMA: f32 = 0.1;

/// Where in the spectrum a channel's energy sits, 0.0 (bass) → 1.0 (treble).
///
/// The three bands are already the RGB triple the rest of this module passes around — low in red, mid
/// in green, high in blue — so no new capture work is needed. This is their energy-weighted centroid.
///
/// Returns `None` for silence rather than a position: with no energy there is no centroid, and
/// defaulting to the middle would park a bright spot at mid-height during a quiet passage. The caller
/// draws the floor alone in that case.
pub fn spectrum_centroid(bands: [u8; 3]) -> Option<f32> {
    let (lo, mid, hi) = (bands[0] as f32, bands[1] as f32, bands[2] as f32);
    let total = lo + mid + hi;
    if total < 1.0 {
        return None;
    }
    Some(((mid * 0.5) + hi) / total)
}

/// How high up the screen LED `i` sits, 0.0 at the bottom and 1.0 at the top.
///
/// Built from the layout's own edge iterators rather than from an index range, because the two vertical
/// edges run in **opposite** index directions and a range would silently invert one of them — the same
/// trap `led_region` documents at length.
///
/// The horizontal runs are pinned rather than interpolated: every LED on the top edge really is at the
/// top, and every LED on a bottom run really is at the bottom. That is what makes the whole strip
/// participate — a bass-heavy moment brightens the 32 bottom pixels, treble brightens the 31 along the
/// top, and mids light the sides.
pub fn led_heights(n: usize) -> Vec<f32> {
    let layout = Layout::for_len(n);
    let mut h = vec![0.0f32; n];
    for i in TOP_EDGE_START..(TOP_EDGE_START + TOP_EDGE_LEN).min(n) {
        h[i] = 1.0;
    }
    for indices in [
        layout.right_edge_from_bottom().collect::<Vec<_>>(),
        layout.left_edge_from_bottom().collect::<Vec<_>>(),
    ] {
        let len = indices.len().max(1) as f32;
        for (k, i) in indices.into_iter().enumerate() {
            if i < n {
                // Cell centres, so the lowest pixel is not exactly 0 and the highest not exactly 1 —
                // an edge pixel sits *between* the bottom run and the top run, never on top of either.
                h[i] = (k as f32 + 0.5) / len;
            }
        }
    }
    h
}

/// A frame where **position carries the frequency and brightness carries the focus** (#43).
///
/// *"right now entire half shows same color, but instead we can do something like that we will lit
/// entire strip but not with high brightness, the brightness will be on focused area based on the
/// hertz, that determines the position."*
///
/// So the whole strip stays dimly lit in its channel's band colour, and a bright region rides up and
/// down with where the energy is: bass at the bottom, treble along the top, mids on the sides.
///
/// **The stereo split is kept**, which is the property `halves_frame` was built to have: the left half
/// follows the left channel's spectrum and the right the right's, so a hard-panned mix still looks
/// hard-panned. Reusing `Layout::left_side` rather than re-deriving the split is what guarantees the two
/// modes agree about which pixels are which — that split was wrong once, by 8 pixels, and was visible
/// the moment anything was panned.
pub fn spectrum_frame(n: usize, left: [u8; 3], right: [u8; 3]) -> Vec<[u8; 3]> {
    let layout = Layout::for_len(n);
    let heights = led_heights(n);
    let mut px = vec![[0u8, 0, 0]; n];
    for i in 0..n {
        let bands = if layout.left_side.contains(&i) { left } else { right };
        let a = match spectrum_centroid(bands) {
            None => SPECTRUM_FLOOR,
            Some(c) => {
                let z = (heights[i] - c) / SPECTRUM_SIGMA;
                SPECTRUM_FLOOR + (1.0 - SPECTRUM_FLOOR) * (-0.5 * z * z).exp()
            }
        };
        for ch in 0..3 {
            px[i][ch] = (bands[ch] as f32 * a).clamp(0.0, 255.0).round() as u8;
        }
    }
    px
}

fn meter_height(rgb: [u8; 3], len: usize) -> usize {
    let v = rgb.iter().copied().max().unwrap_or(0) as usize;
    if v == 0 {
        return 0;
    }
    (v * len).div_ceil(u8::MAX as usize).min(len)
}

// ── Screen-following (bias lighting) ────────────────────────────────────────────────────────────
//
// Each LED is given a rectangle of the screen near the edge it physically sits on, and takes the
// average colour of that rectangle. This is what HyperHDR's grabber did, and it is done here instead
// for a reason that is structural rather than a preference: HyperHDR's client interface hands over a
// 32x8 *image* and HyperHDR owns the mapping from image to pixels, so nothing on this side of that
// socket can name index 12. This strip cannot be described by a generic edge grabber — the chain
// enters the frame 12 LEDs in from the bottom-right corner, so the bottom edge is split across two
// non-adjacent index runs (`79..99` and `0..12`) and the sides are index *sets*. A grabber that
// assumes "index order walks the perimeter from a corner" gets the whole bottom edge wrong, and gets
// it wrong invisibly, exactly as `set_halves` did before `docs/LED_STRIP_LAYOUT.md` was written.

/// How deep the **top and bottom** bands go, as a percentage of the frame's height.
///
/// A band, not a line of pixels. Sampling only the outermost row would make the lighting track window
/// borders and the shell's own chrome — on this desktop the bottom row is very often a dark panel edge,
/// which would peg the whole bottom of the strip to near-black regardless of what is on screen. 15% is
/// deep enough to reach real content and shallow enough that the LED still follows the part of the
/// picture it is next to rather than the picture's average.
///
/// **15 is not a guess, it is the number the user set in HyperHDR.** `ledConfig.classic.hdepth` in
/// `~/.config/HyperHDR/db/hyperhdr.db` is 15, against a shipped default of 8 — one of only two values
/// in that whole database the user actually changed. See [`VERT_EDGE_DEPTH_PCT`] for the other axis,
/// which is where this module used to be wrong.
const HORIZ_EDGE_DEPTH_PCT: usize = 15;

/// How deep the **left and right** bands go, as a percentage of the frame's *width*.
///
/// ## Why this is 5 and not 15, which was the bug
///
/// This module originally used one depth for both axes, and the wall looked washed out. HyperHDR keeps
/// two: `hdepth` for the horizontal LED rows and `vdepth` for the vertical columns. The user's database
/// has `hdepth: 15, vdepth: 5` — and 5 is HyperHDR's shipped default, so the asymmetry was never a
/// deliberate tuning decision by anybody, it is simply how edge grabbers are built.
///
/// The asymmetry is right for a reason that only shows up once the numbers are in pixels. On this
/// 1920x1080 monitor 15% of the height is 162 px, which is about one window title bar — fine. But 15%
/// of the *width* is 288 px, and a left-edge LED then averages a column nearly a third of the way to
/// the screen's centre. It stops reporting "what is at the left edge" and starts reporting "what is in
/// the left third", which is exactly the complaint that the colours were not the right ones: a red
/// panel at the left edge got averaged with whatever the editor next to it was showing. At 5% the
/// column is 96 px, and it is a genuine edge sample again.
///
/// Measured consequence on the 96x54 grid: the side bands go from 14 cells wide to 4, so each side LED
/// averages 12 cells instead of 42.
const VERT_EDGE_DEPTH_PCT: usize = 5;

/// sRGB → linear light, 8-bit in and 16-bit out. **The single most important table in this module.**
///
/// ## Why averaging without this was the core of "not rich enough"
///
/// The bytes in a captured frame are *gamma-encoded*: 128 does not mean "half the light of 255", it
/// means about 21% of it. Taking the arithmetic mean of gamma-encoded values therefore answers a
/// question nobody asked — it is not the average colour of the region under any definition. The right
/// average is the average of the *light*: decode to linear, add up, divide, re-encode.
///
/// The difference is not subtle and it is not a matter of taste. A region that is half pure red and
/// half black averages to `(127, 0, 127)`-style mud under the old arithmetic; in linear light it is
/// half the light of pure red, which re-encodes to 188. The old code was throwing away a third of the
/// brightness of every region that contained any dark area at all — which is most of them, since
/// window gaps, panel edges and letterbox bars are all dark.
///
/// This is exactly HyperHDR's `ImageColorAveraging::calcMulticolorForLeds`, which accumulates
/// `InfiniteProcessing::srgbNonlinearToLinear(...)` into a 64-bit vector and divides once. The table
/// below is its `_srgb_uint8_to_linear_uint16_lut` reproduced entry for entry — same sRGB EOTF, same
/// 0..65535 scale, same round-half-up.
///
/// A `LazyLock` rather than a `const`, because `powf` is not a const fn; a table rather than `powf` at
/// use time, because a side LED's region is 12 cells and a bottom LED's is 24, so this is looked up
/// about 2,000 times per frame at 20 fps.
static SRGB_TO_LINEAR: std::sync::LazyLock<[u16; 256]> = std::sync::LazyLock::new(|| {
    let mut lut = [0u16; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let s = i as f32 / 255.0;
        let linear = if s <= 0.040_45 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        };
        *slot = (linear * 65535.0 + 0.5) as u16;
    }
    lut
});

/// The default output gamma, applied to the re-encoded value. HyperHDR's shipped default.
///
/// ## What this number actually controls, in one line
///
/// Chaining the steps gives an effective transfer of roughly `byte ≈ 255 * L^0.68`, where `L` is the
/// region's share of full-scale light. The old code was `byte ≈ 255 * L^0.45`, and a physically linear
/// strip would be `L^1.0`. `L^0.45` is *the* washed-out curve: it pushes every mid-tone up toward
/// white, so a wall of LEDs converges on the same pale grey no matter what is on screen. `L^1.0` is
/// the opposite failure, crushing everything but highlights into darkness. 0.68 is where HyperHDR sits
/// and where this wall looked right for two months.
///
/// It also raises saturation, which is the half that is easy to miss: a power greater than one applied
/// per channel *widens* the ratios between channels. `(0.75, 0.75, 0.38)` becomes
/// `(0.65, 0.65, 0.23)`, so HSV saturation goes from 0.50 to 0.65 with no saturation stage involved at
/// all. Measured on a real video frame: mean HSV saturation across the 99 LEDs went 0.232 → 0.309
/// (+33%) and mean chroma 0.111 → 0.137 (+23%) — see `tools/screen-color-probe.py`.
const DEFAULT_SCREEN_GAMMA: f32 = 1.5;

/// Override for [`DEFAULT_SCREEN_GAMMA`].
///
/// **The one number here that measurement cannot settle**, so it must be adjustable without a rebuild.
/// Everything else in this reduction is either arithmetic with a right answer (the linear average) or a
/// value read out of the user's own HyperHDR database (the band depths). Gamma is the taste knob: lower
/// is brighter and flatter, higher is deeper and more saturated. Nothing else in this module reads the
/// environment, and that is deliberate — a second knob would make "what is it doing" unanswerable.
const GAMMA_ENV: &str = "ORBIT_SCREEN_GAMMA";

/// Resolved once. A `parse` per frame would be 20 allocations a second for a value that cannot change
/// while the process runs, and a bad value must not silently mean 0.0 — it means the default, loudly.
static SCREEN_GAMMA: std::sync::LazyLock<f32> = std::sync::LazyLock::new(|| {
    match std::env::var(GAMMA_ENV) {
        Err(_) => DEFAULT_SCREEN_GAMMA,
        Ok(raw) => match raw.trim().parse::<f32>() {
            // Zero or negative would inverse or flatten the whole picture; above 4 is black.
            Ok(g) if g > 0.0 && g <= 4.0 => g,
            _ => {
                tracing::warn!(
                    value = %raw,
                    default = DEFAULT_SCREEN_GAMMA,
                    "{GAMMA_ENV} is not a gamma in (0, 4]; using the default"
                );
                DEFAULT_SCREEN_GAMMA
            }
        },
    }
});

/// The floor a *whole colour* is lifted to when it would otherwise be black, as a fraction of full
/// scale. `0.0039` is 1/255, so one count.
///
/// HyperHDR's `backlightThreshold`, a shipped default, and worth reproducing because it encodes a real
/// decision: a bias light showing exactly zero is indistinguishable from a bias light that has died,
/// and one count is the cheapest possible way to say "still here". Applied last, after gamma, exactly
/// where `InfiniteProcessing::applyyAllProcessingSteps` puts it.
///
/// ## Why this deliberately takes HyperHDR's *other* branch
///
/// `applyMinimalBacklight` has two, chosen by `backlightColored`. The user's config says `true`, which
/// takes a per-channel `max(colour, floor)` — and that is the one branch worth refusing to copy,
/// because it turns pure red into `(255, 1, 1)`. One count on two channels is invisible on a wall, but
/// it means the reduction no longer has "a pure colour stays pure" as an invariant, and an invariant
/// that holds to within a count is not an invariant: it cannot be tested, so the next change to this
/// curve gets no warning when it drifts by two counts instead of one. The property is worth more than
/// the fidelity here.
///
/// So this takes the `backlightColored: false` branch: lift the colour only when the whole thing is
/// below the floor. Same guarantee that the strip is never at exactly zero, no cost to saturation.
const BACKLIGHT_FLOOR: f32 = 0.0039;

/// A rectangle of the captured frame, in grid cells. `x1`/`y1` are exclusive.
///
/// Grid coordinates, not screen pixels: the capture is downsampled before it ever reaches this module
/// (see `stream::pipeline::screen_grab`), so a "cell" is already an average of many screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl Region {
    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }
}

/// A downsampled screen frame: `w * h` RGB cells, row-major, row 0 at the **top** of the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenGrid {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[u8; 3]>,
}

impl ScreenGrid {
    /// Build from raw `RGB` bytes as GStreamer delivers them. `None` if the length disagrees with the
    /// stated size, which is the only way a torn or half-read frame can be noticed here — a short read
    /// would otherwise silently shift every row and tilt the whole image.
    pub fn from_rgb(w: usize, h: usize, bytes: &[u8]) -> Option<Self> {
        if w == 0 || h == 0 || bytes.len() != w * h * 3 {
            return None;
        }
        Some(Self {
            w,
            h,
            px: bytes.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect(),
        })
    }

    /// Mean colour of a region. Black for an empty or out-of-range one, which cannot happen from
    /// [`led_region`] but is the safe answer if it ever does.
    ///
    /// Averaged in `u32` and divided once. A running `u8` mean would clip at the first bright cell,
    /// and averaging in `f32` would cost a conversion per cell for no visible difference at 8 bits.
    pub fn mean(&self, r: Region) -> [u8; 3] {
        let x1 = r.x1.min(self.w);
        let y1 = r.y1.min(self.h);
        if r.x0 >= x1 || r.y0 >= y1 {
            return [0, 0, 0];
        }
        let mut sum = [0u32; 3];
        let mut count = 0u32;
        for y in r.y0..y1 {
            let row = y * self.w;
            for x in r.x0..x1 {
                let p = self.px[row + x];
                sum[0] += p[0] as u32;
                sum[1] += p[1] as u32;
                sum[2] += p[2] as u32;
            }
            count += (x1 - r.x0) as u32;
        }
        if count == 0 {
            return [0, 0, 0];
        }
        [
            (sum[0] / count) as u8,
            (sum[1] / count) as u8,
            (sum[2] / count) as u8,
        ]
    }

    /// Mean of the whole frame, in the same gamma-encoded space as [`ScreenGrid::mean`].
    ///
    /// Kept for the one-colour status readout, where a rough average is all "what is the strip doing"
    /// needs. **Not** the fallback for screen mode any more — see [`ScreenGrid::frame_color`].
    pub fn mean_all(&self) -> [u8; 3] {
        self.mean(Region { x0: 0, y0: 0, x1: self.w, y1: self.h })
    }

    /// **The colour an LED is actually given.** A region reduced the way HyperHDR reduces it.
    ///
    /// Four steps, in this order, because the order is HyperHDR's and changing it changes the answer:
    ///
    /// 1. **Average in linear light.** Every cell is decoded through [`SRGB_TO_LINEAR`], summed in
    ///    `u64` and divided once. This is the step that was missing, and it is the whole reason the
    ///    wall looked washed out — see that table's note.
    /// 2. **Re-encode to sRGB.** The inverse EOTF, in `f32` rather than a table: this runs 99 times a
    ///    frame against the ~2,000 lookups step 1 does, so a table would be memory for nothing.
    /// 3. **Apply [`SCREEN_GAMMA`]**, in the encoded domain, matching
    ///    `InfiniteProcessing::applyyAllProcessingSteps` — which calls `srgbLinearToNonlinear` and
    ///    *then* `applyUserGamma`. Doing it before the encode would be a different curve entirely.
    /// 4. **Lift to [`BACKLIGHT_FLOOR`]** if the whole colour would otherwise be black.
    ///
    /// A pure colour is a fixed point of all four steps: an all-red region decodes to 1.0, averages to
    /// 1.0, re-encodes to 1.0 and `1.0^gamma` is 1.0. That property is what
    /// `a_pure_colour_region_survives_the_reduction_fully_saturated` pins, and it is the one thing a
    /// saturation-preserving reduction must never get wrong.
    ///
    /// Black for an empty or out-of-range region — which cannot happen from [`led_region`], but is the
    /// safe answer if it ever does. Note that the floor is *not* applied to that case: black here means
    /// "no region", not "a dark region", and the two should not look the same.
    /// The picture, with the black bars removed — or `None` when there is nothing to remove.
    ///
    /// `None` for `unknown` too: a frame that was black everywhere the detector looked carries no
    /// information about where the picture is, and cropping on a guess would be worse than not cropping.
    ///
    /// Refuses to leave less than a third of either dimension. `detect_border` already caps each side at
    /// [`MAX_BORDER_PCT`], so this is the second, independent guard — the one that holds if the caller
    /// passes a border this module did not compute, e.g. a stale one held across a resolution change.
    pub fn cropped(&self, b: Border) -> Option<ScreenGrid> {
        if b.unknown || b.is_none() {
            return None;
        }
        let (dx, dy) = (b.left_right, b.top_bottom);
        let (nw, nh) = (self.w.saturating_sub(2 * dx), self.h.saturating_sub(2 * dy));
        if nw * 3 < self.w || nh * 3 < self.h || nw == 0 || nh == 0 {
            return None;
        }
        let mut px = Vec::with_capacity(nw * nh);
        for y in 0..nh {
            let row = (y + dy) * self.w + dx;
            px.extend_from_slice(&self.px[row..row + nw]);
        }
        Some(ScreenGrid { w: nw, h: nh, px })
    }

    pub fn region_color(&self, r: Region) -> [u8; 3] {
        let x1 = r.x1.min(self.w);
        let y1 = r.y1.min(self.h);
        if r.x0 >= x1 || r.y0 >= y1 {
            return [0, 0, 0];
        }
        let lut = &*SRGB_TO_LINEAR;
        // u64 rather than u32: 65535 per cell per channel overflows u32 at 65537 cells, and a
        // whole-frame region on a larger grid than today's would reach that. The cast costs nothing.
        let mut sum = [0u64; 3];
        let mut count = 0u64;
        for y in r.y0..y1 {
            let row = y * self.w;
            for x in r.x0..x1 {
                let p = self.px[row + x];
                sum[0] += lut[p[0] as usize] as u64;
                sum[1] += lut[p[1] as usize] as u64;
                sum[2] += lut[p[2] as usize] as u64;
            }
            count += (x1 - r.x0) as u64;
        }
        let gamma = *SCREEN_GAMMA;
        let mut shaped = [0f32; 3];
        for c in 0..3 {
            let linear = sum[c] as f32 / count as f32 / 65535.0;
            shaped[c] = linear_to_srgb(linear).powf(gamma);
        }
        // The floor, on the whole colour rather than per channel — see BACKLIGHT_FLOOR.
        if (shaped[0] + shaped[1] + shaped[2]) / 3.0 < BACKLIGHT_FLOOR {
            shaped = [BACKLIGHT_FLOOR; 3];
        }
        let mut out = [0u8; 3];
        for c in 0..3 {
            out[c] = (shaped[c] * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        out
    }

    /// The whole frame reduced as one colour, for the honest fallback when the geometry table does not
    /// describe the strip that is plugged in.
    ///
    /// Deliberately [`ScreenGrid::region_color`] and not [`ScreenGrid::mean_all`]: a strip of an
    /// unexpected length should get a *worse-positioned* picture, not a worse-looking one.
    pub fn frame_color(&self) -> [u8; 3] {
        self.region_color(Region { x0: 0, y0: 0, x1: self.w, y1: self.h })
    }
}

/// Linear light → sRGB, the inverse of [`SRGB_TO_LINEAR`]'s curve. Both halves of the standard EOTF,
/// including the linear segment near black — dropping that segment is the classic way to make the
/// bottom two counts of the range misbehave, and near-black is most of what bias lighting shows.
fn linear_to_srgb(l: f32) -> f32 {
    let l = l.clamp(0.0, 1.0);
    if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

/// Split `len` into `parts` and return part `k` as a half-open range.
///
/// Multiply-then-divide rather than computing a width and multiplying, so the parts tile `0..len`
/// exactly: no gap and no overlap even when `parts` does not divide `len`. The top edge is 31 LEDs
/// against a 96-cell grid, so this is the normal case rather than an edge one.
///
/// ## Why a part is widened to at least one cell
///
/// When `parts > len` the exact arithmetic gives some parts **zero** width — `split(16, 32, 20)` is
/// `(10, 10)`. That is arithmetically right and useless: an empty region averages to black, so those
/// LEDs go dark in the middle of a lit run, which reads as a hardware fault rather than as a coarse
/// grid. Found by `a_grid_coarser_than_the_strip_still_gives_every_led_a_region`, which is the whole
/// reason that test exercises sizes smaller than the strip.
///
/// So a part is never narrower than one cell. That sacrifices strict tiling in exactly the case where
/// strict tiling is impossible — with 32 LEDs over 16 cells, neighbours *must* share cells — and
/// overlapping neighbours is the honest rendering of a grid too coarse to separate them. Whenever
/// `parts <= len`, which is every real configuration (96x54 against 32 and 18), nothing is widened and
/// the tiling is exact.
fn split(len: usize, parts: usize, k: usize) -> (usize, usize) {
    if parts == 0 || len == 0 {
        return (0, 0);
    }
    let k = k.min(parts - 1);
    let a = (k * len / parts).min(len - 1);
    let b = ((k + 1) * len / parts).max(a + 1).min(len);
    (a, b)
}

/// How thick the black bars around the picture are, in grid cells.
///
/// `unknown` means the frame was black everywhere the detector looked, so *no* claim is made — a fade
/// to black must not be mistaken for a 33% letterbox and permanently shrink the sampled area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Border {
    /// Bars at the **top and bottom** — the letterbox case. Cells in the y direction.
    pub top_bottom: usize,
    /// Bars at the **left and right** — pillarboxing, 4:3 content on a 16:9 screen. Cells in x.
    pub left_right: usize,
    pub unknown: bool,
}

impl Border {
    pub fn none() -> Self {
        Self { top_bottom: 0, left_right: 0, unknown: false }
    }
    pub fn is_none(&self) -> bool {
        !self.unknown && self.top_bottom == 0 && self.left_right == 0
    }
}

/// A cell counts as black below this, per channel. HyperHDR's `threshold` default is 5%, and
/// `calculateThreshold` turns that into `ceil(0.05 * 255)` = 13.
///
/// Deliberately not zero. The capture is scaled down with a multi-tap filter, so the black of a
/// letterbox bar arrives as 2–6 rather than 0, and a zero threshold would find no border at all.
const BLACK_LEVEL: u8 = 13;

/// Never trust a border deeper than a third of the frame.
///
/// HyperHDR's detector scans only the first 33% from each edge and this is the same limit expressed as
/// a cap. It is what stops a very dark scene — a night shot, a black website — from being read as a
/// gigantic border and collapsing the sampled region to a sliver.
const MAX_BORDER_PCT: usize = 33;

/// One cell of slack, taken off every detected border.
///
/// HyperHDR calls this `blurRemoveCnt` and defaults it to 1. The reason is the same here and worse:
/// 1920x1080 is scaled to 96x54 with `bilinear2`, so the boundary row between bar and picture is a
/// *blend* of the two. Sampling it drags a dark smear into the average, which is precisely the washed-out
/// look the border detection exists to remove. One cell is 1/54 of the height — about 1.9%.
const BLUR_REMOVE: usize = 1;

/// Where the black bars are, by HyperHDR's own algorithm.
///
/// Ported from `BlackBorderDetector::process` (the `default` mode, which is the one the user's own
/// HyperHDR database selects). The shape is worth preserving exactly:
///
/// * scan inward from each edge, at most [`MAX_BORDER_PCT`] of that dimension;
/// * probe **three** points per step, not one — the centre line of the opposite edge plus the 33% and
///   66% lines. One probe down the middle is fooled by any dark object in the centre of the picture,
///   and three points spread across the frame is a cheap, effective answer to that;
/// * a step counts as picture the moment *any* of the three is non-black.
///
/// The `-1` sentinel HyperHDR uses becomes `unknown` here, which is the honest reading: every probe was
/// black, so where the picture starts is not known and nothing should be cropped.
pub fn detect_border(grid: &ScreenGrid) -> Border {
    let (w, h) = (grid.w, grid.h);
    if w < 3 || h < 3 {
        return Border::none();
    }
    let at = |x: usize, y: usize| -> bool {
        let p = grid.px[y * w + x];
        p[0] < BLACK_LEVEL && p[1] < BLACK_LEVEL && p[2] < BLACK_LEVEL
    };

    let x_limit = (w * MAX_BORDER_PCT / 100).max(1);
    let y_limit = (h * MAX_BORDER_PCT / 100).max(1);
    let (x33, x66) = (w / 3, (w / 3) * 2);
    let (y33, y66) = (h / 3, (h / 3) * 2);
    let (xc, yc) = (w / 2, h / 2);
    let (xmax, ymax) = (w - 1, h - 1);

    let mut first_x: Option<usize> = None;
    for x in 0..x_limit {
        if !at(xmax - x, yc) || !at(x, y33) || !at(x, y66) {
            first_x = Some(x);
            break;
        }
    }
    let mut first_y: Option<usize> = None;
    for y in 0..y_limit {
        if !at(xc, ymax - y) || !at(x33, y) || !at(x66, y) {
            first_y = Some(y);
            break;
        }
    }

    match (first_x, first_y) {
        (Some(x), Some(y)) => Border {
            // The blur cell is added *outward* from the picture, so cropping removes it: a border of 6
            // becomes 7, and the smeared boundary row is left outside the sampled area.
            top_bottom: if y > 0 { (y + BLUR_REMOVE).min(y_limit) } else { 0 },
            left_right: if x > 0 { (x + BLUR_REMOVE).min(x_limit) } else { 0 },
            unknown: false,
        },
        // Black everywhere the detector looked. Not a border — no information.
        _ => Border { top_bottom: 0, left_right: 0, unknown: true },
    }
}

/// Holds a border steady across frames, so the sampled area does not twitch.
///
/// Ported in spirit from HyperHDR's `BlackBorderProcessor`, but the *counts* are deliberately not
/// HyperHDR's. It defaults `borderFrameCnt` to 50 frames, which at its 60 fps capture is under a second.
/// This capture runs at **4.6 fps against an idle desktop** and about 30 while something animates, so 50
/// frames would be anywhere from 1.7 to 11 seconds — a control whose behaviour depends on how busy the
/// screen is. Time is the honest unit here, so the hold is a duration.
///
/// Why hysteresis at all: the detector is per-frame and content is not. A dark scene inside a bright film
/// reads as a much bigger border for a moment, and a hard cut to black reads as `unknown`. Reacting to
/// either instantly would make the top LEDs jump between two sampling regions, and a bias light that
/// changes *where* it looks is far more distracting than one that is slightly wrong.
#[derive(Debug)]
pub struct BorderTracker {
    /// What is currently believed, and used for cropping.
    accepted: Border,
    /// A different border, seen recently, not yet believed.
    candidate: Option<(Border, std::time::Instant)>,
    /// How long a new border has to persist before it replaces [`Self::accepted`].
    hold: std::time::Duration,
}

impl Default for BorderTracker {
    fn default() -> Self {
        Self {
            accepted: Border::none(),
            candidate: None,
            // Long enough that a dark shot inside a bright film does not move the sampling area, short
            // enough that starting a video settles before anyone reads the wall as broken. HyperHDR's own
            // default works out to about 0.8 s at its frame rate; this is a little longer because our
            // detector sees a 96x54 grid and is therefore coarser and easier to fool for a frame or two.
            hold: std::time::Duration::from_millis(1200),
        }
    }
}

impl BorderTracker {
    /// Feed one frame's detection in; get back the border to actually crop with.
    ///
    /// `unknown` is **ignored rather than treated as "no border"**, and that is the single most important
    /// line in here. A fade to black, a dark scene, an unlit desktop — all read as `unknown`, and treating
    /// that as "the bars are gone" would uncrop mid-film and then re-crop a second later, every time the
    /// picture went dark. Keeping the last belief through an uninformative frame is what HyperHDR's
    /// `unknownFrameCnt` buys, and doing nothing is the cheaper way to buy it.
    pub fn update(&mut self, seen: Border) -> Border {
        if seen.unknown {
            self.candidate = None;
            return self.accepted;
        }
        if seen == self.accepted {
            self.candidate = None;
            return self.accepted;
        }
        let now = std::time::Instant::now();
        match self.candidate {
            // A different candidate than last frame: start again. This is what makes a *flickering*
            // detection — alternating between two values — never get promoted, because neither one ever
            // survives the hold.
            Some((c, _)) if c != seen => self.candidate = Some((seen, now)),
            Some((_, since)) if now.duration_since(since) >= self.hold => {
                self.accepted = seen;
                self.candidate = None;
            }
            Some(_) => {}
            None => self.candidate = Some((seen, now)),
        }
        self.accepted
    }

    pub fn accepted(&self) -> Border {
        self.accepted
    }

    /// Forget everything. Called when the capture restarts, because a border measured against the old
    /// geometry says nothing about the new one — a resolution change or a different monitor.
    pub fn reset(&mut self) {
        self.accepted = Border::none();
        self.candidate = None;
    }
}

/// Which rectangle of the screen drives LED `i` on a strip of `n` pixels, against a `w`x`h` grid.
///
/// `None` when `n` is not [`LAYOUT_LEDS`] — the hand-counted table then does not describe this strip
/// and every region would be a fabrication. The caller falls back to a whole-screen average, which is
/// still bias lighting, just without the positional claim. Same choice `Layout::for_len` makes and for
/// the same reason: be visibly less clever rather than confidently wrong.
///
/// The four vertical/horizontal cases are written out per segment rather than derived from one
/// perimeter walk, because the strip is not a clean perimeter walk — see the module note above.
pub fn led_region(i: usize, n: usize, w: usize, h: usize) -> Option<Region> {
    if n != LAYOUT_LEDS || i >= n || w == 0 || h == 0 {
        return None;
    }
    // At least one cell deep, however coarse the grid. A zero-depth band would return black and read
    // as a dead LED.
    let band_v = (h * HORIZ_EDGE_DEPTH_PCT / 100).max(1); // depth of the top/bottom bands
    let band_h = (w * VERT_EDGE_DEPTH_PCT / 100).max(1); // depth of the left/right bands

    const RIGHT_EDGE_START: usize = BOTTOM_RIGHT_RUN;
    const TOP_START: usize = BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN;
    const LEFT_EDGE_START: usize = TOP_START + TOP_LEN;
    const BOTTOM_LEFT_START: usize = LEFT_EDGE_START + LEFT_EDGE_LEN;
    const BOTTOM_LEN: usize = BOTTOM_LEFT_RUN + BOTTOM_RIGHT_RUN;

    if i < RIGHT_EDGE_START || i >= BOTTOM_LEFT_START {
        // ── The bottom edge, which is the whole reason this is not a loop over a perimeter ──
        //
        // Two index runs, physically adjacent but numerically far apart. Walking the bottom left to
        // right the order is 79..99 then 0..12, so position along the bottom is:
        //   * the bottom-left run's own offset, for 79..99          → 0..20
        //   * that run's whole length plus the offset, for 0..12    → 20..32
        // This is the same fact `BOTTOM_MID_SPLIT` encodes, reached independently; the test
        // `the_bottom_walk_agrees_with_the_side_split` pins the two together so they cannot drift.
        let pos = if i >= BOTTOM_LEFT_START {
            i - BOTTOM_LEFT_START
        } else {
            BOTTOM_LEFT_RUN + i
        };
        let (x0, x1) = split(w, BOTTOM_LEN, pos);
        return Some(Region { x0, y0: h - band_v, x1, y1: h });
    }
    if i < TOP_START {
        // Right edge. Index increases *upward*, and the grid's y increases downward, so the position
        // has to be flipped once here — the same reversal `left_edge_from_bottom` exists for.
        let pos = i - RIGHT_EDGE_START; // 0 at the bottom
        let (a, b) = split(h, RIGHT_EDGE_LEN, pos);
        return Some(Region { x0: w - band_h, y0: h - b, x1: w, y1: h - a });
    }
    if i < LEFT_EDGE_START {
        // Top, running right to left: LED 30 is the top-right corner and 60 the top-left.
        let pos = (TOP_START + TOP_LEN - 1) - i; // 0 at the left
        let (x0, x1) = split(w, TOP_LEN, pos);
        return Some(Region { x0, y0: 0, x1, y1: band_v });
    }
    // Left edge. Index increases *downward*, so 78 is the bottom and 61 the top — the opposite of the
    // right edge, and the detail that makes a shared loop over both edges wrong.
    let pos = (LEFT_EDGE_START + LEFT_EDGE_LEN - 1) - i; // 0 at the bottom
    let (a, b) = split(h, LEFT_EDGE_LEN, pos);
    Some(Region { x0: 0, y0: h - b, x1: band_h, y1: h - a })
}

/// Where the top edge sits in the strip's index space, and its centre.
///
/// Derived from the same hand-counted runs `led_region` walks, not restated: `TOP_START` is
/// `BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN` = 30 and `TOP_LEN` is 31, so the top edge is 30..=60 and its
/// centre is 45. A test pins these against the layout so the two cannot drift apart.
pub const TOP_EDGE_START: usize = BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN;
pub const TOP_EDGE_LEN: usize = TOP_LEN;
pub const TOP_EDGE_CENTRE: usize = TOP_EDGE_START + TOP_LEN / 2;

/// Where the **bottom** edge sits — the run nearest the desk, and the one the keyboard light uses.
///
/// The top edge is one range and this is two, which is the whole difficulty and the reason it is a
/// function rather than a `START`/`LEN` pair. The strip enters the frame on the bottom edge 12 LEDs in
/// from the bottom-right corner and leaves it at the bottom-left, so walking the bottom physically
/// left to right the indices are `79..=98` and then `0..=11`: 32 pixels in two runs that are adjacent
/// on the desk and at opposite ends of the index space. `led_region` already walks it this way, and
/// `BOTTOM_MID_SPLIT` already encodes the same fact for the stereo split; this is the third statement
/// of it and the test below pins all three together.
///
/// Returned in **physical left-to-right order**, not index order, so anything that later wants a
/// sub-span of the bottom (the middle 60%, say) can take a slice of this rather than re-deriving the
/// seam.
///
/// Empty for any strip that is not [`LAYOUT_LEDS`], the same refusal `led_region` and `ripple_over`
/// make: if the hand count no longer describes the hardware then there is no honest "bottom edge", and
/// lighting a guessed range in a user's room is worse than lighting nothing.
pub fn bottom_edge(n: usize) -> Vec<usize> {
    if n != LAYOUT_LEDS {
        return Vec::new();
    }
    const BOTTOM_LEFT_START: usize = BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN + TOP_LEN + LEFT_EDGE_LEN;
    (BOTTOM_LEFT_START..LAYOUT_LEDS).chain(0..BOTTOM_RIGHT_RUN).collect()
}

/// How many LEDs the bottom edge has. 32 on this strip, against a top edge of 31.
pub const BOTTOM_EDGE_LEN: usize = BOTTOM_LEFT_RUN + BOTTOM_RIGHT_RUN;

/// Hold the bottom edge at `rgb`, in place, as a **floor** rather than a replacement.
///
/// See `integration::keylight` for what this is for. The one decision that lives here: a bottom-edge
/// pixel is only raised, never lowered. Comparing peaks rather than compositing, because the point of
/// the feature is a known amount of light on the keyboard — a blend would make the amount depend on
/// the picture, which is the thing it exists to be independent of. And comparing rather than assigning,
/// because a source that is already painting that edge brighter than this is doing the job: switching
/// on a light must not be able to make the keyboard darker.
///
/// `calibration`'s `backlight_threshold` is the same test on the whole frame; this is that floor
/// restricted to one region and stated as a colour instead of a fraction.
pub fn keylight_over(px: &mut [[u8; 3]], rgb: [u8; 3]) {
    let want = *rgb.iter().max().unwrap_or(&0);
    if want == 0 {
        return;
    }
    for i in bottom_edge(px.len()) {
        let have = *px[i].iter().max().unwrap_or(&0);
        if have < want {
            px[i] = rgb;
        }
    }
}

/// How wide the travelling band is, in LEDs. Narrow enough to read as a moving front rather than the
/// whole edge brightening; wide enough that at 31 LEDs it is not a single flickering dot.
const RIPPLE_SIGMA: f32 = 1.9;

/// Paint a notification ripple over an existing frame, in place.
///
/// **This replaces a whole-strip flash while something is streaming, and that is the point of it.** A
/// flash sets all 99 LEDs to one colour, which is fine when nothing else is using the strip and
/// destructive when the strip is a bias light — the picture you were watching vanishes for half a
/// second. `docs/BACKLOG.md` #42 asked for a ripple on the top edge instead, and specified the
/// geometry: indices 30–60, centre 45.
///
/// `phase` runs 0 → 1 across the flash's lifetime. Two fronts leave the centre together and travel
/// outward, because distance is measured as `|i - centre|` — one expression, both directions, and they
/// cannot drift out of symmetry.
///
/// The envelope fades to nothing as `phase` reaches 1 so the ripple *ends* rather than being cut off
/// mid-brightness, which on a strip reads as a dropped frame.
///
/// Composited, never assigned: the base pixel survives in proportion to how little the ripple claims,
/// so a bright picture stays bright between the fronts.
pub fn ripple_over(px: &mut [[u8; 3]], rgb: [u8; 3], phase: f32) {
    if px.len() != LAYOUT_LEDS {
        // The index table does not describe this strip, so there is no honest "top edge" to draw on.
        // Same refusal `led_region` makes, for the same reason.
        return;
    }
    let phase = phase.clamp(0.0, 1.0);
    let half = (TOP_EDGE_LEN / 2) as f32;
    // The front travels a little past the end, so the last LED gets a full pass rather than being
    // clipped as the envelope closes.
    let front = phase * (half + RIPPLE_SIGMA);
    let envelope = 1.0 - phase;
    if envelope <= 0.0 {
        return;
    }
    for k in 0..TOP_EDGE_LEN {
        let i = TOP_EDGE_START + k;
        let d = (i as f32 - TOP_EDGE_CENTRE as f32).abs();
        let z = (d - front) / RIPPLE_SIGMA;
        let a = (-0.5 * z * z).exp() * envelope;
        if a <= 0.002 {
            continue;
        }
        for c in 0..3 {
            let base = px[i][c] as f32;
            let want = rgb[c] as f32;
            px[i][c] = (base + (want - base) * a).clamp(0.0, 255.0).round() as u8;
        }
    }
}

/// The colour the strip glows while Orbit is listening.
///
/// A cool blue-white, chosen to be unmistakably *not* a notification: notification colours come from the
/// app's class and cover the warm end, so a listening glow in that range would read as "you have a
/// message" at a glance. This one has no other meaning anywhere in the system.
const LISTEN_RGB: [u8; 3] = [90, 190, 255];

/// How long one breath takes, in seconds.
///
/// Slow on purpose. Anything under a second reads as an alarm, and this is meant to say "go on, I am
/// listening" — a held, calm pulse rather than a blink.
const LISTEN_BREATH_SECS: f32 = 1.6;

/// Paint the listening glow over an existing frame, in place.
///
/// Asked for as *"a reaction for the wake word for the moments its listening, like the lights glowing in
/// animation"*.
///
/// Composited into the ambient frame for exactly the reason the ripple is: on this backend the last
/// frame sent wins, so anything issued as its own command is overwritten within 50 ms. See
/// [`ripple_over`].
///
/// It breathes on the **top edge**, the same 30–60 span the notification ripple uses. That is
/// deliberate: one region of the strip becomes "the strip talking to you", so a glance at the top edge
/// answers both "did something arrive" and "is it listening" without having to learn two places. The two
/// cannot collide in practice — a notification ripple during a capture would be composited after this
/// and simply wins the frame, which is the right priority.
///
/// The centre is brightest and it falls off towards the ends, so the glow reads as centred on the strip
/// rather than as the whole edge switching on.
pub fn listen_glow(px: &mut [[u8; 3]], elapsed_secs: f32) {
    if px.len() != LAYOUT_LEDS {
        return;
    }
    // A raised sine, so the breath never goes fully dark — it should look like it is holding its breath,
    // not flickering. 0.35 at the trough, 1.0 at the peak.
    let t = (elapsed_secs / LISTEN_BREATH_SECS) * std::f32::consts::TAU;
    let breath = 0.35 + 0.65 * (0.5 - 0.5 * t.cos());
    let half = (TOP_EDGE_LEN / 2) as f32;
    for k in 0..TOP_EDGE_LEN {
        let i = TOP_EDGE_START + k;
        let d = (i as f32 - TOP_EDGE_CENTRE as f32).abs() / half.max(1.0);
        // Cosine taper rather than a gaussian: it reaches exactly zero at the ends, so the glow does not
        // stop abruptly a pixel before the corner.
        let shape = (1.0 - d).clamp(0.0, 1.0);
        let a = breath * shape * shape;
        if a <= 0.002 {
            continue;
        }
        for c in 0..3 {
            let base = px[i][c] as f32;
            let want = LISTEN_RGB[c] as f32;
            px[i][c] = (base + (want - base) * a).clamp(0.0, 255.0).round() as u8;
        }
    }
}

/// The listening colour as a flat wash, for the one case with no picture to composite over — a music
/// mode that has not received a band value yet. Dimmed, because a full-brightness wall to say "I am
/// listening" is louder than the thing it is reporting.
pub fn listen_wash() -> [u8; 3] {
    [LISTEN_RGB[0] / 3, LISTEN_RGB[1] / 3, LISTEN_RGB[2] / 3]
}

/// A full screen-following frame. Pure, so the mapping is testable without a strip *or* a screen —
/// which is the only reason the geometry above can be trusted, since nothing about it is visible by
/// eye until it is already wrong.
pub fn screen_pixels(n: usize, grid: &ScreenGrid) -> Vec<[u8; 3]> {
    screen_pixels_bordered(n, grid, Border::none())
}

/// The same mapping, but measuring the edge bands from the **picture** rather than from the screen.
///
/// This is the fix for *"top and bottom - if there is black there, but the video is playing, then the
/// strip should pick the colors"*. The arithmetic, on this grid, is why it mattered so much: a 2.35:1
/// film in a 16:9 window puts a bar about 12% of the height at the top and bottom, which is 6–7 of the
/// 54 grid rows. The top band is `HORIZ_EDGE_DEPTH_PCT` = 15% deep, or 8 rows. So roughly **four fifths
/// of what the top LEDs averaged was the letterbox**, and they went nearly black while the side LEDs —
/// whose 5% band never leaves the picture — stayed correct. Exactly the reported asymmetry.
///
/// Cropping rather than deepening the band is the right shape, and not only because it adapts to 2.35:1,
/// 21:9, 4:3 pillarboxing and full-screen without a number to tune. Deepening the top band would also
/// change what a *full-screen* picture looks like, which is not broken and should not move. Crop leaves
/// the depths — read from the user's own HyperHDR configuration — meaning exactly what they meant.
///
/// Everything downstream is untouched: `led_region` receives a smaller grid and its geometry, splits and
/// averages are the tested ones.
pub fn screen_pixels_bordered(n: usize, grid: &ScreenGrid, border: Border) -> Vec<[u8; 3]> {
    match grid.cropped(border) {
        Some(inner) => screen_pixels_raw(n, &inner),
        None => screen_pixels_raw(n, grid),
    }
}

fn screen_pixels_raw(n: usize, grid: &ScreenGrid) -> Vec<[u8; 3]> {
    let fallback = grid.frame_color();
    (0..n)
        .map(|i| match led_region(i, n, grid.w, grid.h) {
            Some(r) => grid.region_color(r),
            None => fallback,
        })
        .collect()
}

/// How long a cached pixel count stays trusted.
const COUNT_TTL_SECS: u64 = 300;

/// First and second attempt timeouts for the optional HTTP reads.
///
/// Measured on this strip: `/json/state` answers in about 1.1 s when idle and took 5.4 s while HyperHDR was
/// retrying against it. Two attempts with a longer second one distinguishes "busy" from "absent" without
/// making an ambient frame wait on either.
const STATE_TIMEOUT_FIRST: std::time::Duration = std::time::Duration::from_secs(3);
const STATE_TIMEOUT_RETRY: std::time::Duration = std::time::Duration::from_secs(8);

/// Name resolution is the only reachability check the UDP path actually needs.
const RESOLVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WledStatus {
    /// Whether realtime frames can be *sent*.
    ///
    /// **Not "the strip is there".** This is true whenever the host resolves, because the UDP path does
    /// not need anything to answer — and UDP is fire-and-forget, so it stays true for any routable
    /// address with nothing behind it. On a different network a pinned private address like
    /// `192.168.1.30` may not even be the right device.
    ///
    /// Anything drawing a status indicator wants [`WledStatus::answered`] instead. Reported 2026-08-27:
    /// the desktop popup's strip light was green while the strip was two networks away, because it read
    /// this field and this field was telling the truth about a different question.
    pub reachable: bool,
    /// Whether the strip's HTTP server actually replied.
    ///
    /// The only evidence in this struct that a device exists. When false, `leds`, `brightness`, `live`
    /// and `on` are all unknown rather than defaulted — which is the other way to detect this, and a
    /// worse one, because it asks a caller to infer presence from absence.
    #[serde(default)]
    pub answered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leds: Option<usize>,
    /// Whether WLED currently reports itself as showing live data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brightness: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
    /// Frames this process has sent.
    pub frames_sent: u64,
}

pub struct Wled {
    host: String,
    /// Cached pixel count and when it was read, packed so both move together.
    leds: AtomicU32,
    leds_read_at: AtomicU64,
    frames: AtomicU64,
    /// One socket for the life of the driver. A fresh socket per frame would cost a syscall pair and a
    /// port allocation twenty-five times a second for no benefit.
    sock: tokio::sync::OnceCell<UdpSocket>,
    /// Output shaping, applied in [`Self::send_frame`] — the one funnel every realtime frame passes
    /// through, whatever produced it. Loaded from disk at construction and swappable at runtime.
    calibration: std::sync::RwLock<crate::integration::calibration::Calibration>,
    /// The [`AntiFlicker`](crate::integration::calibration::AntiFlicker) deadband's per-LED memory.
    ///
    /// A plain `std::sync::Mutex` and not a tokio one on purpose: it is held across a pure array walk
    /// with no `await` inside, which is precisely the case an async mutex is the wrong tool for.
    flicker: std::sync::Mutex<crate::integration::calibration::AntiFlicker>,
    /// The keyboard light, applied in [`Self::send_frame`] after calibration — see
    /// `integration::keylight` for why it lives at the end of that funnel and nowhere else.
    keylight: std::sync::RwLock<crate::integration::keylight::KeyLight>,
}

impl Wled {
    /// `ORBIT_WLED` overrides the host, so a second strip or a test stub can be pointed at.
    ///
    /// The default is the mDNS name rather than a literal address: this device's IP is handed out by DHCP,
    /// and hard-coding what it happened to be is how an integration breaks silently on a router reboot.
    pub fn new() -> Arc<Self> {
        let host = std::env::var("ORBIT_WLED").unwrap_or_else(|_| "wled.local".to_string());
        Self::with_host(host)
    }

    pub fn with_host(host: String) -> Arc<Self> {
        Arc::new(Self {
            host,
            leds: AtomicU32::new(0),
            leds_read_at: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            sock: tokio::sync::OnceCell::new(),
            calibration: std::sync::RwLock::new(crate::integration::calibration::load()),
            flicker: std::sync::Mutex::new(Default::default()),
            keylight: std::sync::RwLock::new(crate::integration::keylight::load()),
        })
    }

    pub fn calibration(&self) -> crate::integration::calibration::Calibration {
        self.calibration.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replace the calibration and persist it.
    ///
    /// The deadband memory is dropped at the same time: it holds values produced by the *old* settings,
    /// and comparing new output against those would hold the first frame or two of the new look back —
    /// which reads as the change not having applied.
    pub fn set_calibration(
        &self,
        c: crate::integration::calibration::Calibration,
    ) -> Result<(), String> {
        crate::integration::calibration::save(&c)?;
        *self.calibration.write().unwrap_or_else(|e| e.into_inner()) = c;
        self.flicker.lock().unwrap_or_else(|e| e.into_inner()).reset();
        Ok(())
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn keylight(&self) -> crate::integration::keylight::KeyLight {
        self.keylight.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replace the keyboard light's settings and persist them.
    ///
    /// The deadband memory is *not* dropped, unlike [`Self::set_calibration`]: the keyboard light is
    /// applied after the deadband and writes a constant, so it can neither be held back by stale
    /// history nor produce any.
    pub fn set_keylight(
        &self,
        k: crate::integration::keylight::KeyLight,
    ) -> Result<(), String> {
        crate::integration::keylight::save(&k)?;
        *self.keylight.write().unwrap_or_else(|e| e.into_inner()) = k;
        Ok(())
    }

    /// Frames this process has sent, ever.
    ///
    /// Exposed for the keyboard light's keeper, which uses it to answer "is anything else streaming?"
    /// without a timestamp: if the count has not moved since the keeper's own last frame then nothing
    /// else is sending, and the strip is about to fall back to its own effect and lose the light.
    pub fn frames_sent(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    async fn socket(&self) -> std::io::Result<&UdpSocket> {
        self.sock
            .get_or_try_init(|| async {
                // Bound to an ephemeral port on all interfaces. Not connected: `send_to` re-resolves the
                // destination, which matters because the strip is addressed by mDNS name and its address
                // can change under DHCP.
                UdpSocket::bind(("0.0.0.0", 0)).await
            })
            .await
    }

    /// Pixel count, cached. Read from `/json/state`, never `/json/info` — see the module note.
    pub async fn led_count(&self) -> usize {
        let now = now_secs();
        let cached = self.leds.load(Ordering::Relaxed) as usize;
        if cached > 0 && now.saturating_sub(self.leds_read_at.load(Ordering::Relaxed)) < COUNT_TTL_SECS
        {
            return cached;
        }
        let n = match self.state_json().await {
            Some(v) => v["seg"][0]["stop"]
                .as_u64()
                .filter(|n| *n > 0 && *n <= 4096)
                .map(|n| n as usize)
                .unwrap_or(DEFAULT_LEDS),
            None => DEFAULT_LEDS,
        };
        self.leds.store(n as u32, Ordering::Relaxed);
        self.leds_read_at.store(now, Ordering::Relaxed);
        n
    }

    /// The host with an explicit port, which `http::get` requires — it hands the string straight to
    /// `TcpStream::connect`. The UDP path needs the bare name, so the two are kept apart rather than
    /// storing one string that is wrong for one of them.
    /// GET one of the strip's JSON endpoints, parsed.
    ///
    /// Public because the `lights` plugin reports the strip's *own* view of itself to the phone rather
    /// than what the daemon last streamed at it. Those differ whenever anything else has touched the
    /// strip — the physical knob, its web UI — and the device is the authority on its own brightness.
    pub async fn json_get(&self, path: &str) -> anyhow::Result<serde_json::Value> {
        let r = super::http::get(&self.http_host(), path).await?;
        if r.status != 200 {
            anyhow::bail!("{path} answered HTTP {}", r.status);
        }
        Ok(serde_json::from_str(&r.body)?)
    }

    /// POST a JSON patch to the strip.
    ///
    /// A patch, not a full state: WLED's `/json/state` merges what it is given, so sending `{"bri":128}`
    /// changes brightness and leaves the effect, palette and power alone. Sending a whole state object
    /// would silently reset whatever the caller did not think to include.
    pub async fn json_post(&self, path: &str, patch: serde_json::Value) -> Result<(), String> {
        let body = patch.to_string();
        match super::http::post_json(&self.http_host(), path, &body).await {
            Ok(r) if r.status == 200 => Ok(()),
            // The strip stalls roughly one request in three (see `integration::light`), so a failure here
            // is worth reporting with its status rather than retried silently — the caller decides.
            Ok(r) => Err(format!("{path} answered HTTP {}", r.status)),
            Err(e) => Err(format!("{} did not answer: {e}", self.host)),
        }
    }

    fn http_host(&self) -> String {
        if self.host.contains(':') {
            self.host.clone()
        } else {
            format!("{}:80", self.host)
        }
    }

    /// Where realtime frames go: the host with [`REALTIME_PORT`], whatever port the *HTTP* host names.
    ///
    /// `ORBIT_WLED` is documented as accepting "a second strip or a test stub", and a stub cannot bind
    /// port 80 without root — so in practice it is given a `host:port`. That worked for every HTTP call
    /// ([`Wled::http_host`] passes it through) and silently broke the one path that matters:
    /// `format!("{host}:{REALTIME_PORT}")` produced `127.0.0.1:8080:21324`, which does not resolve, so
    /// `addressable()` reported the strip absent and ambient lighting refused to start against a stub
    /// that was answering perfectly. Found by pointing a stub at it.
    ///
    /// The port is stripped rather than honoured because the realtime port is not configurable in WLED.
    /// An IPv6 literal keeps its brackets: the last colon in `[::1]:8080` is a port separator and the
    /// ones inside are not, which is the whole reason this is not a `split(':')`.
    fn udp_target(&self) -> String {
        let host = self.host.trim();
        let bare = if let Some(end) = host.strip_prefix('[').and_then(|_| host.find(']')) {
            // `[addr]` or `[addr]:port` — keep the bracketed form, which is what a socket address
            // parser needs anyway.
            &host[..=end]
        } else {
            match host.rsplit_once(':') {
                // Only a trailing *number* is a port. A bare IPv6 address has colons and no port.
                Some((left, right)) if right.parse::<u16>().is_ok() => left,
                _ => host,
            }
        };
        format!("{bare}:{REALTIME_PORT}")
    }

    /// The strip's own primary colour, as it is showing it right now.
    ///
    /// Read so the keyboard light can sit **on top of** whatever the strip was displaying instead of
    /// replacing it with black. The keeper has to send a full frame to hold the realtime channel, and its
    /// first version filled that frame with zeros — so switching the keyboard light on while the strip
    /// showed a static colour blanked the strip and left only the lit edge. Switching a light on should
    /// not turn another one off.
    ///
    /// `None` whenever the device does not answer, which is an ordinary outcome here — this ESP32-C3's
    /// HTTP server stalls unpredictably. The caller falls back to black, which is the old behaviour and
    /// still shows the keyboard light.
    pub async fn primary_colour(&self) -> Option<[u8; 3]> {
        let v = self.state_json().await?;
        let col = v.get("seg")?.get(0)?.get("col")?.get(0)?;
        let n = |i: usize| -> Option<u8> { col.get(i)?.as_u64().map(|x| x.min(255) as u8) };
        Some([n(0)?, n(1)?, n(2)?])
    }

    /// Best-effort read of `/json/state`. `None` is an ordinary outcome, not an error.
    ///
    /// This device's HTTP server stalls unpredictably — the same weakness that stopped HyperHDR working —
    /// so nothing important is allowed to depend on it. It is used to enrich a status report and to learn
    /// the pixel count, both of which have working fallbacks.
    async fn state_json(&self) -> Option<serde_json::Value> {
        // Two attempts: measured latency on this strip swings between about 1 s and 5 s, so a single short
        // timeout reports "unreachable" for a device that is merely busy.
        for timeout in [STATE_TIMEOUT_FIRST, STATE_TIMEOUT_RETRY] {
            let Ok(Ok(r)) = tokio::time::timeout(
                timeout,
                super::http::get(&self.http_host(), "/json/state"),
            )
            .await
            else {
                continue;
            };
            if r.status != 200 {
                return None;
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&r.body) {
                return Some(v);
            }
        }
        None
    }

    /// Whether the strip is addressable, judged by name resolution rather than by HTTP.
    ///
    /// This is the load-bearing distinction. Realtime UDP has no handshake, so there is nothing to
    /// "connect" to and no reply to wait for — if the name resolves, frames can be sent. Judging
    /// reachability by `/json/state` instead would hand the flaky HTTP server a veto over the path that
    /// deliberately avoids it, and the light would stop working whenever the strip was merely busy.
    pub async fn addressable(&self) -> bool {
        let target = self.udp_target();
        match tokio::time::timeout(RESOLVE_TIMEOUT, tokio::net::lookup_host(target)).await {
            Ok(Ok(mut addrs)) => addrs.next().is_some(),
            _ => false,
        }
    }

    /// Paint every pixel the same colour.
    pub async fn set_all(&self, rgb: [u8; 3]) -> anyhow::Result<()> {
        let n = self.led_count().await;
        self.send_frame(&vec![rgb; n]).await
    }

    /// Paint the whole strip as a stereo image: left-of-screen pixels for the left channel, right for
    /// the right. "Perimeter mode" in the ambient engine.
    ///
    /// This used to split at `n.div_ceil(2)` and give the *first* half to the left channel, and it was
    /// mirrored — indices 0-49 are physically on the right of the screen, so the left channel lit the
    /// right-hand side and vice versa. Worth being explicit about why it survived: the code was
    /// symmetric, total, off-by-one-free and unit-tested, and nothing about it looked wrong. Only the
    /// hand count in `docs/LED_STRIP_LAYOUT.md` could show it, because the fault was in an assumption
    /// the code never stated — that the index midpoint is the middle of the screen. It is not: the two
    /// sides are 49 pixels (0-44 and 95-98) and 50 pixels (45-94).
    ///
    /// The strip is still written in full, which was the good property of the old version: the two
    /// ranges are contiguous and cover `0..n`, so there is no dark pixel anywhere.
    pub async fn set_halves(&self, left: [u8; 3], right: [u8; 3]) -> anyhow::Result<()> {
        let n = self.led_count().await;
        self.send_frame(&halves_frame(n, left, right)).await
    }

    /// Light only the two vertical edges, each a VU meter growing up from the bottom of the screen with
    /// its own channel. "Edge VU mode" in the ambient engine.
    ///
    /// The top and bottom runs go dark, which is the point of the mode rather than an omission — it
    /// gives two clean columns either side of the monitor instead of a wash all the way round.
    ///
    /// Both edges are 18 pixels, so the two meters have equal resolution even though the strip's two
    /// *sides* do not. The direction handling lives in [`Layout::left_edge_from_bottom`]; see the note
    /// there for the failure this avoids.
    pub async fn set_edge_vu(&self, left: [u8; 3], right: [u8; 3]) -> anyhow::Result<()> {
        let n = self.led_count().await;
        self.send_frame(&edge_vu_frame(n, left, right)).await
    }

    /// Frequency-positioned brightness (#43). See [`spectrum_frame`].
    pub async fn set_spectrum(&self, left: [u8; 3], right: [u8; 3]) -> anyhow::Result<()> {
        let n = self.led_count().await;
        self.send_frame(&spectrum_frame(n, left, right)).await
    }

    /// Paint an explicit pixel list. Trimmed or padded to the strip length.
    pub async fn set_pixels(&self, px: &[[u8; 3]]) -> anyhow::Result<()> {
        let n = self.led_count().await;
        let mut frame = px.to_vec();
        frame.resize(n, [0, 0, 0]);
        self.send_frame(&frame).await
    }

    /// The one place a frame becomes bytes on the wire — so the one place output shaping belongs.
    ///
    /// Every producer funnels through here: a static colour, both music modes, and screen following. Doing
    /// calibration at each of those instead would be four copies of the same stage and four chances for
    /// one of them to drift.
    ///
    /// Note what is *not* affected: `clear()` does not send a frame at all (it stops sending), and the
    /// suspend handler turns the strip off over HTTP. So a backlight floor cannot keep the strip lit when
    /// something has actually asked for it to be off — it only lifts genuinely dark *content*.
    ///
    /// The keyboard light ([`crate::integration::keylight`]) is applied here for exactly that reason and
    /// inherits exactly that limit: it survives every source because every source ends up here, and it
    /// stops existing the moment nothing is sending — which is why it has a keeper task in `main`.
    async fn send_frame(&self, px: &[[u8; 3]]) -> anyhow::Result<()> {
        let cal = self.calibration.read().unwrap_or_else(|e| e.into_inner()).clone();
        let key = self.keylight();
        // Borrowed unchanged in the overwhelmingly common case: nothing configured, so nothing copied.
        let shaped: Option<Vec<[u8; 3]>> = if cal.is_identity() && !cal.anti_flicker && key.is_dark()
        {
            None
        } else {
            let mut v: Vec<[u8; 3]> = if cal.is_identity() {
                px.to_vec()
            } else {
                px.iter().map(|p| cal.apply(*p)).collect()
            };
            if cal.anti_flicker {
                // After calibration, never before: the deadband exists to stop the *emitted* byte
                // oscillating, and the emitted byte is the calibrated one.
                self.flicker.lock().unwrap_or_else(|e| e.into_inner()).filter(&mut v);
            }
            if !key.is_dark() {
                // Last of all, so the floor is genuinely a floor — the same position, and the same
                // reason, as `Calibration::apply`'s step 5. Everything above it is about reproducing
                // the source faithfully; this is a deliberate refusal to reproduce it on one edge.
                keylight_over(&mut v, key.rgb());
            }
            Some(v)
        };
        let px: &[[u8; 3]] = shaped.as_deref().unwrap_or(px);

        let mut buf = Vec::with_capacity(2 + px.len() * 3);
        buf.push(PROTO_DRGB);
        buf.push(HOLD_SECS);
        for p in px {
            buf.extend_from_slice(p);
        }
        let sock = self.socket().await?;
        let target = self.udp_target();
        // Timed, because name resolution happens inside `send_to` and mDNS can hang. A dropped ambient
        // frame is nothing; a wedged ambient loop is a stuck light.
        let sent = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            sock.send_to(&buf, &target),
        )
        .await
        .map_err(|_| anyhow::anyhow!("timed out sending to {target}"))??;
        if sent != buf.len() {
            anyhow::bail!("short write to {target}: {sent} of {} bytes", buf.len());
        }
        self.frames.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Hand the strip back.
    ///
    /// Deliberately does nothing but stop sending. WLED restores its own effect [`HOLD_SECS`] after the
    /// last frame, so there is no state to save and none to get wrong — the same property the HyperHDR
    /// priority model was chosen for. Writing black instead would be worse: a black strip is a *decision*,
    /// and it would override the effect the user actually wants back.
    pub async fn clear(&self) -> anyhow::Result<()> {
        tracing::debug!(
            "released the strip; WLED restores its own effect in ~{HOLD_SECS}s"
        );
        Ok(())
    }

    pub async fn status(&self) -> WledStatus {
        let frames = self.frames.load(Ordering::Relaxed);
        match self.state_json().await {
            // Still reachable if the name resolves: the UDP path does not need this endpoint. Reported
            // with a reason so the distinction between "busy" and "absent" is visible rather than guessed.
            None => {
                let addressable = self.addressable().await;
                WledStatus {
                    reachable: addressable,
                    // Nothing replied. Whether or not frames can be flung at the address, no device has
                    // been observed.
                    answered: false,
                    reason: Some(if addressable {
                        format!(
                            "{} resolves and can be sent realtime frames, but its HTTP server did not \
                             answer — so pixel count and brightness are unknown",
                            self.host
                        )
                    } else {
                        format!("{} does not resolve", self.host)
                    }),
                    host: Some(self.host.clone()),
                    frames_sent: frames,
                    ..Default::default()
                }
            }
            Some(v) => WledStatus {
                reachable: true,
                answered: true,
                reason: None,
                host: Some(self.host.clone()),
                leds: v["seg"][0]["stop"].as_u64().map(|n| n as usize),
                live: v["live"].as_bool(),
                brightness: v["bri"].as_u64().map(|b| b as u8),
                on: v["on"].as_bool(),
                frames_sent: frames,
            },
        }
    }

    /// Prove override and release without leaving the strip changed.
    ///
    /// Unlike the ESP self-test this *does* actuate — there is no way to prove a light responds without
    /// lighting it. It is safe to repeat: the only lasting effect is the release, and WLED restores its own
    /// effect by itself, so even a panic halfway leaves the strip recovering on its own.
    pub async fn self_test(&self) -> String {
        // Gated on resolution only. An earlier version required `/json/state` to answer first and so
        // reported FAIL on a strip it could drive perfectly well — the exact mistake this driver exists to
        // avoid, made one layer up.
        if !self.addressable().await {
            return format!("FAIL — {} does not resolve, so no frames can be sent", self.host);
        }
        let leds = self.led_count().await;
        let mut steps = Vec::new();
        for (name, rgb) in [
            ("red", [255u8, 0, 0]),
            ("green", [0, 255, 0]),
            ("blue", [0, 0, 255]),
        ] {
            match self.set_all(rgb).await {
                Ok(()) => steps.push(format!("{name} ok")),
                Err(e) => return format!("FAIL — could not set {name}: {e}"),
            }
            // Long enough to be visible, short enough that a self-test is not an event.
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        }
        // Ask the device whether it actually took the data. This is the only real confirmation available
        // — a UDP send succeeding proves nothing about the far end — and it is reported as unconfirmed
        // rather than assumed when the read fails.
        let confirmed = self.live_confirmation().await;
        let _ = self.clear().await;
        format!(
            "PASS — WLED at {} took {} frames across {} LEDs ({}). {} Released; WLED restores its own \
             effect in ~{}s, so nothing was saved or needs undoing.",
            self.host,
            steps.len(),
            leds,
            steps.join(", "),
            confirmed,
            HOLD_SECS,
        )
    }

    /// Did the strip report itself as showing our live data?
    ///
    /// `live`, `lm` and `lip` come from `/json/info` — the endpoint that stalls — so this is attempted
    /// while frames are still being held and its failure is reported honestly rather than treated as a
    /// test failure.
    async fn live_confirmation(&self) -> String {
        let r = tokio::time::timeout(
            STATE_TIMEOUT_RETRY,
            super::http::get(&self.http_host(), "/json/info"),
        )
        .await;
        match r {
            Ok(Ok(resp)) if resp.status == 200 => {
                match serde_json::from_str::<serde_json::Value>(&resp.body) {
                    Ok(v) if v["live"].as_bool() == Some(true) => format!(
                        "The strip confirms it: live=true via {}, source {}.",
                        v["lm"].as_str().unwrap_or("?"),
                        v["lip"].as_str().unwrap_or("?")
                    ),
                    Ok(_) => "The strip did not report itself as live, so it may have ignored the \
                              frames — check that realtime UDP is enabled."
                        .to_string(),
                    Err(_) => "Could not parse the strip's own report, so this is unconfirmed.".to_string(),
                }
            }
            _ => "Unconfirmed: the strip's HTTP server did not answer, which does not affect the UDP \
                  path but does mean it could not be asked."
                .to_string(),
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    /// `ORBIT_WLED` is documented as taking a test stub, and a stub cannot have port 80 without root,
    /// so a `host:port` has to work on *both* paths. It used not to: the HTTP calls honoured the port
    /// and the realtime path appended a second one, producing an address that does not resolve.
    #[test]
    fn a_host_with_a_port_still_streams_to_the_realtime_port() {
        let t = |host: &str| super::Wled::with_host(host.to_string()).udp_target();
        assert_eq!(t("192.168.1.30"), "192.168.1.30:21324");
        assert_eq!(t("wled.local"), "wled.local:21324");
        // The case that was broken.
        assert_eq!(t("127.0.0.1:8080"), "127.0.0.1:21324");
        // A bare IPv6 address is full of colons and has no port; a bracketed one may have both.
        assert_eq!(t("[::1]"), "[::1]:21324");
        assert_eq!(t("[::1]:8080"), "[::1]:21324");
        // Not every trailing colon-something is a port. A hostname cannot end in `:name`, but if one
        // did, treating it as a port would silently address the wrong machine.
        assert_eq!(t("strip:notaport"), "strip:notaport:21324");
    }

    use super::*;

    /// The wire format is the whole contract with the device; a mistake here is a dark or wrong strip.
    #[test]
    fn a_drgb_frame_is_shaped_the_way_wled_expects() {
        let px = [[1u8, 2, 3], [4, 5, 6]];
        let mut buf = Vec::new();
        buf.push(PROTO_DRGB);
        buf.push(HOLD_SECS);
        for p in &px {
            buf.extend_from_slice(p);
        }
        assert_eq!(buf, vec![2, HOLD_SECS, 1, 2, 3, 4, 5, 6]);
        // Two header bytes then three per pixel — the size a 99-LED strip must fit in one datagram.
        assert_eq!(2 + 99 * 3, 299);
        assert!(2 + 99 * 3 < 1472, "a full frame must fit in one un-fragmented datagram");
    }

    const LEFTC: [u8; 3] = [0, 255, 0];
    const RIGHTC: [u8; 3] = [255, 0, 255];
    const DARK: [u8; 3] = [0, 0, 0];

    /// The table in `docs/LED_STRIP_LAYOUT.md`, asserted rather than trusted.
    ///
    /// If someone re-counts the strip and edits the segment lengths, this is what tells them the derived
    /// boundaries moved too — the doc's own consistency checks (99 total, 45 against 54 sides) in code.
    #[test]
    fn the_layout_constants_still_describe_the_counted_strip() {
        assert_eq!(LAYOUT_LEDS, 99, "the strip's own seg[0].len is 99");
        assert_eq!(SIDE_SPLIT, 45, "the left of the screen starts at index 45");
        let l = Layout::for_len(LAYOUT_LEDS);
        assert!(l.measured);
        // The bottom edge splits on its own pixel count, not on where the strip's seam happens to fall.
        // 79..95 is the left half of the bottom (16 of its 32), and 95..99 is the remainder, which is
        // physically right of centre despite carrying the strip's highest indices.
        assert_eq!(BOTTOM_MID_SPLIT, 95);
        for i in 0..45 {
            assert!(!l.left_side.contains(&i), "index {i} should light the right of the screen");
        }
        for i in 95..99 {
            assert!(
                !l.left_side.contains(&i),
                "index {i} is right of the bottom's centre and must follow the right channel"
            );
        }
        for i in 45..95 {
            assert!(l.left_side.contains(&i), "index {i} should light the left of the screen");
        }
        assert_eq!(l.right_edge, 12..30);
        assert_eq!(l.left_edge, 61..79);
        let right_count = LAYOUT_LEDS - l.left_side.len();
        assert_eq!(right_count + l.left_side.len(), LAYOUT_LEDS);
        // Unequal on purpose: a 12-pixel bottom-right run against a 20-pixel bottom-left one.
        // 49/50 rather than the old 45/54: the four pixels moved across are what makes the bottom edge
        // equal. The one-pixel difference that remains is the top's 31 pixels, which cannot halve.
        assert_eq!((right_count, l.left_side.len()), (49, 50));

        // The point of the whole change: each edge is now split by its own count.
        let bottom: Vec<usize> = (79..99).chain(0..12).collect();
        let bottom_left = bottom.iter().filter(|i| l.left_side.contains(i)).count();
        let bottom_right = bottom.len() - bottom_left;
        assert_eq!(
            (bottom_left, bottom_right),
            (16, 16),
            "the bottom edge must halve on its own pixel count — it was 20/12"
        );
        assert_eq!(l.right_edge.len(), l.left_edge.len(), "the two meters must have equal resolution");
        assert_eq!(BOTTOM_RIGHT_RUN + BOTTOM_LEFT_RUN, TOP_LEN + 1, "the loop must close on the bottom");
    }

    /// The regression guard that was missing when the channels were mirrored.
    ///
    /// Stated as "which physical side did this channel land on", because that is the thing that was
    /// wrong — not any property of the split that the old midpoint code failed to satisfy.
    #[test]
    fn the_left_channel_lands_on_the_left_of_the_screen() {
        let px = halves_frame(LAYOUT_LEDS, LEFTC, RIGHTC);
        assert_eq!(px.len(), LAYOUT_LEDS);
        for i in 45..BOTTOM_MID_SPLIT {
            assert_eq!(px[i], LEFTC, "index {i} is on the left of the screen and must follow left audio");
        }
        for i in 0..45 {
            assert_eq!(px[i], RIGHTC, "index {i} is on the right of the screen and must follow right audio");
        }
        // The four pixels at the very end of the strip. They carry the highest indices and sit on the
        // *right* of the screen, because the bottom-left run crosses the bottom's centre before it runs
        // out — which is precisely what the old contiguous split could not express.
        for i in BOTTOM_MID_SPLIT..LAYOUT_LEDS {
            assert_eq!(
                px[i], RIGHTC,
                "index {i} is right of the bottom's centre and must follow right audio"
            );
        }
        // The specific pixels the original mirrored code got wrong: 45-49 were given to the left channel
        // by `div_ceil(99/2) = 50` while sitting on the right of the screen.
        assert!((45..50).all(|i| px[i] == LEFTC), "45-49 are left-of-screen; the midpoint split missed them");
        // Both ends of the strip are now on the right, since the seam sits right of the bottom's centre.
        assert_eq!(px[0], px[LAYOUT_LEDS - 1], "both ends of the strip light the right of the screen");
    }

    /// A strip that is fully lit has no dark pixel, whatever its length.
    #[test]
    fn perimeter_mode_writes_every_pixel() {
        for n in [1usize, 2, 45, 46, 99, 120] {
            let px = halves_frame(n, LEFTC, RIGHTC);
            assert_eq!(px.len(), n);
            assert!(!px.contains(&DARK), "{n} LEDs: perimeter mode left a pixel dark");
        }
    }

    /// The direction trap: both meters must grow *upward*, on edges whose indices run opposite ways.
    #[test]
    fn both_edge_meters_grow_up_from_the_bottom_of_the_screen() {
        let l = Layout::for_len(LAYOUT_LEDS);
        // Bottom-to-top order, from the layout doc: up the right side, down the left.
        assert_eq!(l.right_edge_from_bottom().next(), Some(12));
        assert_eq!(l.right_edge_from_bottom().last(), Some(29));
        assert_eq!(l.left_edge_from_bottom().next(), Some(78));
        assert_eq!(l.left_edge_from_bottom().last(), Some(61));

        // A quarter-scale meter must sit at the bottom of both edges. Filling both edges from their low
        // index would put the left-hand meter at the top instead — the bug that looks intentional.
        let quarter = [64u8, 0, 0];
        let px = edge_vu_frame(LAYOUT_LEDS, quarter, quarter);
        let lit = |r: std::ops::Range<usize>| r.filter(|i| px[*i] != DARK).collect::<Vec<_>>();
        assert_eq!(lit(12..30), vec![12, 13, 14, 15, 16], "right meter must start at index 12 and climb");
        assert_eq!(lit(61..79), vec![74, 75, 76, 77, 78], "left meter must start at index 78 and descend");
    }

    /// Edge mode is edges only: the top and bottom runs stay dark, and each channel stays on its own side.
    #[test]
    fn edge_mode_darkens_the_top_and_bottom_runs_and_does_not_cross_channels() {
        let px = edge_vu_frame(LAYOUT_LEDS, LEFTC, RIGHTC);
        for i in (0..12).chain(30..61).chain(79..99) {
            assert_eq!(px[i], DARK, "index {i} is on a horizontal run and must be dark in edge mode");
        }
        assert!((12..30).all(|i| px[i] == RIGHTC), "the right edge follows right audio");
        assert!((61..79).all(|i| px[i] == LEFTC), "the left edge follows left audio");
    }

    /// A hard-panned mix must leave one edge completely dark, or the mode is not showing the stereo image.
    #[test]
    fn a_hard_panned_channel_leaves_the_other_edge_dark() {
        let px = edge_vu_frame(LAYOUT_LEDS, DARK, RIGHTC);
        assert!((61..79).all(|i| px[i] == DARK), "silent left channel must not light the left edge");
        assert!((12..30).any(|i| px[i] != DARK), "loud right channel must light the right edge");
    }

    // ── Screen-following geometry ───────────────────────────────────────────────────────────────
    //
    // These are the regression guards for a mapping that is invisible by eye. The stereo split was
    // wrong for as long as it was only checkable by looking at the strip; this mapping has the same
    // property, so it is pinned against the layout document instead.

    const GW: usize = 96;
    const GH: usize = 54;

    /// A grid whose left half is red and right half is blue.
    fn left_red_right_blue() -> ScreenGrid {
        let px = (0..GW * GH)
            .map(|k| if k % GW < GW / 2 { [255, 0, 0] } else { [0, 0, 255] })
            .collect();
        ScreenGrid { w: GW, h: GH, px }
    }

    /// A grid whose top half is green and bottom half is white.
    fn top_green_bottom_white() -> ScreenGrid {
        let px = (0..GW * GH)
            .map(|k| if k / GW < GH / 2 { [0, 255, 0] } else { [255, 255, 255] })
            .collect();
        ScreenGrid { w: GW, h: GH, px }
    }

    /// The single most valuable test here: the screen mapping and the stereo split are two
    /// *independent* derivations of where the bottom edge's centre is, and they must agree.
    ///
    /// `led_region` walks the bottom edge as "the bottom-left run then the bottom-right run" and
    /// derives each LED's x position from that. `Layout::is_right` gets there a completely different
    /// way, via `BOTTOM_MID_SPLIT`. If either drifts, bias lighting and audio stereo would disagree
    /// about which side of the screen a pixel is on — and each would look self-consistent.
    #[test]
    fn the_bottom_walk_agrees_with_the_side_split() {
        for i in 0..LAYOUT_LEDS {
            let r = led_region(i, LAYOUT_LEDS, GW, GH).expect("every LED must map somewhere");
            let centre_x = (r.x0 + r.x1) / 2;
            // Regions on the vertical edges sit hard against x=0 or x=w, so they are unambiguous too.
            let region_says_right = centre_x >= GW / 2;
            let layout_says_right = Layout::is_right(i, LAYOUT_LEDS);
            assert_eq!(
                region_says_right, layout_says_right,
                "LED {i}: the screen region ({r:?}, centre x {centre_x}) and Layout::is_right \
                 disagree about which side of the screen this pixel lights"
            );
        }
    }

    /// The corners, read straight off `docs/LED_STRIP_LAYOUT.md`. These four are the anchors the rest
    /// of the mapping hangs off, so they are asserted by position rather than by index arithmetic.
    #[test]
    fn the_named_corners_land_in_the_right_corners_of_the_screen() {
        let at = |i: usize| led_region(i, LAYOUT_LEDS, GW, GH).unwrap();
        // LED 11 ends the bottom-right run, at the bottom-right corner.
        let br = at(11);
        assert_eq!(br.x1, GW, "LED 11 is the bottom-right corner");
        assert_eq!(br.y1, GH);
        // LED 12 starts the right edge at the bottom, 29 ends it at the top.
        assert_eq!(at(12).y1, GH, "the right edge starts at the bottom of the screen");
        assert_eq!(at(29).y0, 0, "the right edge ends at the top of the screen");
        assert_eq!(at(12).x1, GW);
        // LED 30 is the top-right corner, 60 the top-left — the top runs right to left.
        assert_eq!(at(30).x1, GW, "LED 30 is the top-*right* corner");
        assert_eq!(at(30).y0, 0);
        assert_eq!(at(60).x0, 0, "LED 60 is the top-left corner");
        assert_eq!(at(60).y0, 0);
        // LED 61 starts the left edge at the top, 78 ends it at the bottom.
        assert_eq!(at(61).y0, 0, "the left edge starts at the top — its index runs downward");
        assert_eq!(at(78).y1, GH, "the left edge ends at the bottom");
        assert_eq!(at(78).x0, 0);
        // LED 79 is the bottom-left corner.
        assert_eq!(at(79).x0, 0, "LED 79 is the bottom-left corner");
        assert_eq!(at(79).y1, GH);
    }

    /// The two vertical edges run in opposite index directions. This is the bug that "looks like a
    /// deliberate design choice" if it is got wrong, so it is asserted directly rather than implied.
    #[test]
    fn the_two_vertical_edges_climb_in_opposite_index_directions() {
        let at = |i: usize| led_region(i, LAYOUT_LEDS, GW, GH).unwrap();
        // Right edge: a higher index must be higher up the screen, i.e. a *smaller* y.
        for i in 12..29 {
            assert!(
                at(i + 1).y0 < at(i).y0,
                "right edge: LED {} should be above LED {i}",
                i + 1
            );
        }
        // Left edge: a higher index must be *lower* down the screen, i.e. a larger y.
        for i in 61..78 {
            assert!(
                at(i + 1).y0 > at(i).y0,
                "left edge: LED {} should be below LED {i}",
                i + 1
            );
        }
    }

    /// End to end through the real frame builder: a left-red/right-blue screen must light the left of
    /// the strip red and the right blue, using the same `left_side` set the audio path uses.
    #[test]
    fn a_split_screen_lights_the_matching_sides_of_the_strip() {
        let frame = screen_pixels(LAYOUT_LEDS, &left_red_right_blue());
        assert_eq!(frame.len(), LAYOUT_LEDS);
        let layout = Layout::for_len(LAYOUT_LEDS);
        for (i, px) in frame.iter().enumerate() {
            // Only judge LEDs whose region lies wholly within one half. The handful straddling the
            // screen's centre line legitimately average to a blend, and demanding purity there would
            // be asserting an arbitrary rounding rather than the geometry.
            let r = led_region(i, LAYOUT_LEDS, GW, GH).unwrap();
            let straddles = r.x0 < GW / 2 && r.x1 > GW / 2;
            if straddles {
                continue;
            }
            if layout.left_side.contains(&i) {
                assert_eq!(px, &[255, 0, 0], "LED {i} lights the left of the screen; expected red");
            } else {
                assert_eq!(px, &[0, 0, 255], "LED {i} lights the right of the screen; expected blue");
            }
        }
    }

    /// Top LEDs must follow the top of the screen and bottom LEDs the bottom. Trivial to state and
    /// exactly the kind of thing a flipped y axis breaks silently — the grid arrives with row 0 at the
    /// top, while every physical description in the layout document is bottom-up.
    #[test]
    fn the_top_of_the_strip_follows_the_top_of_the_screen() {
        let frame = screen_pixels(LAYOUT_LEDS, &top_green_bottom_white());
        // The top run, well clear of the corners.
        for i in 35..56 {
            assert_eq!(frame[i], [0, 255, 0], "LED {i} is on the top run; expected the green half");
        }
        // The bottom, both runs, away from the corners.
        for i in [2, 5, 8, 85, 90] {
            assert_eq!(frame[i], [255, 255, 255], "LED {i} is on the bottom; expected the white half");
        }
    }

    /// Every LED must get a region, and the regions must tile each edge without gaps — a gap is a dark
    /// pixel in the middle of a lit run, which reads as a hardware fault.
    #[test]
    fn every_led_maps_to_a_non_empty_region() {
        for i in 0..LAYOUT_LEDS {
            let r = led_region(i, LAYOUT_LEDS, GW, GH)
                .unwrap_or_else(|| panic!("LED {i} has no screen region"));
            assert!(!r.is_empty(), "LED {i} has an empty region: {r:?}");
            assert!(r.x1 <= GW && r.y1 <= GH, "LED {i} region {r:?} leaves the grid");
        }
        // The bottom edge's 32 regions must tile the full width exactly once.
        let mut xs: Vec<(usize, usize)> = (79..99)
            .chain(0..12)
            .map(|i| {
                let r = led_region(i, LAYOUT_LEDS, GW, GH).unwrap();
                (r.x0, r.x1)
            })
            .collect();
        assert_eq!(xs.first().unwrap().0, 0, "the bottom edge must start at the screen's left");
        assert_eq!(xs.last().unwrap().1, GW, "the bottom edge must end at the screen's right");
        for w in xs.windows(2) {
            assert_eq!(w[0].1, w[1].0, "gap or overlap in the bottom edge: {:?}", w);
        }
        xs.clear();
    }

    /// A coarse grid must still work. 99 LEDs against a grid smaller than the strip is the case where
    /// a naive `w / parts` width collapses to zero and every LED reads black.
    #[test]
    fn a_grid_coarser_than_the_strip_still_gives_every_led_a_region() {
        for (w, h) in [(16usize, 9usize), (8, 8), (1, 1), (31, 18)] {
            for i in 0..LAYOUT_LEDS {
                let r = led_region(i, LAYOUT_LEDS, w, h)
                    .unwrap_or_else(|| panic!("LED {i} lost its region at {w}x{h}"));
                assert!(!r.is_empty(), "LED {i} region empty at {w}x{h}: {r:?}");
            }
        }
    }

    /// A strip that is not the one the table was measured on gets an honest whole-screen wash rather
    /// than a fabricated geometry. Same policy as `Layout::for_len`.
    #[test]
    fn an_unmeasured_strip_length_falls_back_to_a_whole_screen_average_rather_than_guessing() {
        assert_eq!(led_region(0, 60, GW, GH), None, "a 60-LED strip is not the measured one");
        let grid = left_red_right_blue();
        let frame = screen_pixels(60, &grid);
        assert_eq!(frame.len(), 60);
        let wash = grid.frame_color();
        assert!(
            frame.iter().all(|p| *p == wash),
            "an unmeasured strip should be a uniform wash, not a positional guess"
        );
        // Half red, half blue is a purple; the point is that it is neither pure colour. The value is
        // worth stating because it is the whole change in one number: the gamma-space mean gave
        // [127, 0, 127], a muddy half-brightness. Half the *light* of pure red re-encodes to 188, and
        // 188/255 to the power 1.5 is 161 — a purple that reads as a colour rather than as a dimmer.
        assert_eq!(wash, [161, 0, 161]);
        assert_eq!(grid.mean_all(), [127, 0, 127], "the old arithmetic, for contrast");
    }

    /// A short or torn frame must be refused rather than reinterpreted. Accepting it would shift every
    /// row and tilt the whole image, which looks like a mapping bug rather than a read bug.
    #[test]
    fn a_frame_of_the_wrong_length_is_refused() {
        assert!(ScreenGrid::from_rgb(2, 2, &[0; 12]).is_some());
        assert!(ScreenGrid::from_rgb(2, 2, &[0; 11]).is_none(), "a short frame must not be accepted");
        assert!(ScreenGrid::from_rgb(2, 2, &[0; 13]).is_none());
        assert!(ScreenGrid::from_rgb(0, 2, &[]).is_none(), "a zero dimension is not a frame");
    }

    /// The region average must be a true mean over the whole band, not a corner sample. This is the
    /// property that separates a real area average from the 2-tap bilinear the pipeline deliberately
    /// avoids — see `stream::pipeline::screen_grab`.
    #[test]
    fn a_region_average_is_the_mean_of_every_cell_in_it() {
        // A 2x2 grid: one white cell and three black ones averages to a quarter brightness.
        let g = ScreenGrid {
            w: 2,
            h: 2,
            px: vec![[255, 255, 255], [0, 0, 0], [0, 0, 0], [0, 0, 0]],
        };
        assert_eq!(g.mean(Region { x0: 0, y0: 0, x1: 2, y1: 2 }), [63, 63, 63]);
        assert_eq!(g.mean(Region { x0: 0, y0: 0, x1: 1, y1: 1 }), [255, 255, 255]);
        // Out of range clamps rather than panicking: a grid can change size between frames.
        assert_eq!(g.mean(Region { x0: 0, y0: 0, x1: 99, y1: 99 }), [63, 63, 63]);
        assert_eq!(g.mean(Region { x0: 5, y0: 5, x1: 9, y1: 9 }), [0, 0, 0]);
    }

    /// **The test this whole change exists for.** A region of one saturated colour must come out of the
    /// reduction as that colour, at full strength.
    ///
    /// It sounds too obvious to test, and it is exactly the property a reduction can lose while still
    /// looking plausible. Every step is a candidate: the linear decode, the re-encode, the gamma, the
    /// rounding, the backlight floor. Each one has a fixed point at both ends of the range, and if any
    /// one of them drifts by a count then pure red arrives at the strip as 254 and every colour on the
    /// wall is quietly desaturated. A `LazyLock` table is also read by every test in this file at once,
    /// so this doubles as the check that it was built and not merely allocated.
    #[test]
    fn a_pure_colour_region_survives_the_reduction_fully_saturated() {
        for colour in [
            [255u8, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [255, 255, 0],
            [0, 255, 255],
            [255, 0, 255],
            [255, 255, 255],
        ] {
            let g = ScreenGrid { w: 4, h: 4, px: vec![colour; 16] };
            assert_eq!(
                g.region_color(Region { x0: 0, y0: 0, x1: 4, y1: 4 }),
                colour,
                "{colour:?} must survive the reduction unchanged"
            );
        }
        // Black is the other fixed point, and it comes back as the backlight floor rather than zero —
        // one count, deliberately, so a dark screen is distinguishable from a dead strip.
        let g = ScreenGrid { w: 4, h: 4, px: vec![[0, 0, 0]; 16] };
        assert_eq!(g.region_color(Region { x0: 0, y0: 0, x1: 4, y1: 4 }), [1, 1, 1]);
    }

    /// A saturated colour against black must not be averaged into mud — the actual complaint that
    /// started this, stated as an inequality rather than as an opinion.
    ///
    /// Half pure red and half black. In gamma space that is 127: the LED emits a dark red at half
    /// nominal. In linear light it is half the *light* of pure red, and this asserts the reduction
    /// gives meaningfully more than the old arithmetic did while staying fully saturated in hue.
    #[test]
    fn a_saturated_colour_against_black_keeps_its_strength() {
        // Left half pure red, right half black.
        let px: Vec<[u8; 3]> = (0..16)
            .map(|k| if k % 4 < 2 { [255, 0, 0] } else { [0, 0, 0] })
            .collect();
        let g = ScreenGrid { w: 4, h: 4, px };
        let all = Region { x0: 0, y0: 0, x1: 4, y1: 4 };

        let old = g.mean(all);
        let new = g.region_color(all);
        assert_eq!(old, [127, 0, 0], "the old arithmetic, pinned so the comparison stays honest");
        assert_eq!(new, [161, 0, 0]);
        assert!(
            new[0] as u32 * 100 > old[0] as u32 * 125,
            "the reduction must recover at least a quarter more strength than the gamma-space mean; \
             got {new:?} against {old:?}"
        );
        // Hue is untouched: the other two channels are exactly zero, not merely "low". The backlight
        // floor does not apply — the colour as a whole is well above it, so only a fully black region
        // gets lifted.
        assert_eq!((new[1], new[2]), (0, 0));
    }

    /// The gamma stage must *widen* the ratios between channels, because that is the half of "richer"
    /// that has nothing to do with brightness.
    ///
    /// A region of one uniform unsaturated-ish colour, so the linear average is a no-op and the only
    /// thing under test is the transfer curve. HSV saturation must come out higher than it went in.
    #[test]
    fn the_output_curve_raises_saturation_rather_than_only_brightness() {
        let sat = |p: [u8; 3]| {
            let (hi, lo) = (*p.iter().max().unwrap() as f32, *p.iter().min().unwrap() as f32);
            if hi == 0.0 { 0.0 } else { 1.0 - lo / hi }
        };
        let src = [192u8, 192, 96];
        let g = ScreenGrid { w: 2, h: 2, px: vec![src; 4] };
        let out = g.region_color(Region { x0: 0, y0: 0, x1: 2, y1: 2 });
        assert!(
            sat(out) > sat(src) * 1.2,
            "saturation should rise by more than a fifth: {:?} ({:.3}) -> {out:?} ({:.3})",
            src,
            sat(src),
            sat(out)
        );
        // And it is darker, which is the trade being made knowingly: contrast is bought with brightness.
        assert!(out[0] < src[0], "the curve should darken a mid-tone: {out:?} vs {src:?}");
    }

    /// The linear decode table must be the sRGB EOTF and not an approximation, because "close enough"
    /// here is a colour cast nobody can trace. Checked against the standard's own piecewise formula,
    /// and at the three points that matter: both ends and the kink at 0.04045.
    #[test]
    fn the_linear_table_is_the_real_srgb_curve() {
        let lut = &*SRGB_TO_LINEAR;
        assert_eq!(lut[0], 0, "black must decode to exactly zero");
        assert_eq!(lut[255], 65535, "white must decode to exactly full scale");
        for i in 0..256usize {
            let s = i as f32 / 255.0;
            let want = if s <= 0.040_45 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) };
            let want = (want * 65535.0 + 0.5) as u16;
            assert_eq!(lut[i], want, "entry {i} is not the sRGB EOTF");
        }
        // 128 is the entry worth naming: a "half grey" is 21.4% of the light, not 50%. Averaging bytes
        // as though it were 50% is the whole bug this table fixes.
        assert!(
            (14_000..14_500).contains(&lut[128]),
            "mid grey should be about 21.5% of full light, got {}",
            lut[128] as f32 / 655.35
        );
        // Round-trip: the encode must invert the decode to within a count across the range.
        for i in 0..256usize {
            let back = (linear_to_srgb(lut[i] as f32 / 65535.0) * 255.0).round() as i32;
            assert!((back - i as i32).abs() <= 1, "{i} round-tripped to {back}");
        }
    }

    /// The two band depths must stay different, and the side band must be the shallow one.
    ///
    /// Pinned as a *property* rather than as two numbers because collapsing them back to a single
    /// constant is the specific regression that would silently reintroduce the original bug — a left
    /// LED averaging 288 px of a 1920 px screen instead of 96.
    #[test]
    fn the_side_bands_are_shallower_than_the_top_and_bottom_ones() {
        assert!(
            VERT_EDGE_DEPTH_PCT < HORIZ_EDGE_DEPTH_PCT,
            "the side bands sample the width, which is the long axis; 15% of it reaches the centre"
        );
        // On the real grid: 4 columns for a side LED against 8 rows for a top one.
        let side = led_region(BOTTOM_RIGHT_RUN + 5, LAYOUT_LEDS, GW, GH).unwrap();
        let top = led_region(BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN + 15, LAYOUT_LEDS, GW, GH).unwrap();
        assert_eq!(side.x1 - side.x0, 4, "a side LED's band should be 4 of 96 columns");
        assert_eq!(top.y1 - top.y0, 8, "a top LED's band should be 8 of 54 rows");
        // The side band must not reach a third of the way across, which 15% did.
        assert!((side.x1 - side.x0) * 6 < GW, "the side band reaches too far into the picture");
    }

    /// `tools/screen-color-probe.py` reproduces this reduction in Python to measure it, and a copy that
    /// has drifted measures nothing. This is the other half of that pairing: if a constant here moves,
    /// this test names the file that has to move with it.
    #[test]
    fn the_probe_constants_match_this_module() {
        // Values as written in tools/screen-color-probe.py.
        assert_eq!((HORIZ_EDGE_DEPTH_PCT, VERT_EDGE_DEPTH_PCT), (15, 5));
        assert_eq!(DEFAULT_SCREEN_GAMMA, 1.5);
        assert_eq!(BACKLIGHT_FLOOR, 0.0039);
        assert_eq!((GW, GH), (96, 54));
        assert_eq!(LAYOUT_LEDS, 99);
    }

    /// `split` must tile exactly whenever it can, because a rounding error is a dark or double-lit
    /// pixel. "Whenever it can" means `parts <= len`; see the note on `split` for the other case.
    #[test]
    fn split_tiles_its_range_with_no_gap_and_no_overlap() {
        for (len, parts) in [(96usize, 31usize), (54, 18), (96, 32), (7, 5), (18, 18)] {
            assert!(parts <= len, "this case is meant to be the exactly-tileable regime");
            let mut prev_end = 0;
            for k in 0..parts {
                let (a, b) = split(len, parts, k);
                assert_eq!(a, prev_end, "gap at part {k} of {parts} over {len}");
                assert!(b > a, "part {k} of {parts} over {len} is empty");
                prev_end = b;
            }
            assert_eq!(prev_end, len, "{parts} parts did not cover {len}");
        }
        assert_eq!(split(10, 0, 0), (0, 0), "zero parts must not divide by zero");
        assert_eq!(split(0, 5, 0), (0, 0), "zero length must not underflow");
    }

    /// More parts than cells cannot tile, so the guarantee weakens to "every part is non-empty and
    /// inside the range" — never to "some parts are black". This is the regression guard for the bug
    /// the coarse-grid test found.
    #[test]
    fn split_never_returns_an_empty_part_even_with_more_parts_than_cells() {
        for (len, parts) in [(16usize, 32usize), (1, 18), (9, 18), (5, 31), (3, 99)] {
            let mut last_end = 0usize;
            let mut last_start = 0usize;
            for k in 0..parts {
                let (a, b) = split(len, parts, k);
                assert!(b > a, "part {k} of {parts} over {len} is empty: ({a}, {b})");
                assert!(b <= len, "part {k} of {parts} over {len} leaves the range");
                // Still monotonic, so the parts walk the edge in order even while overlapping.
                assert!(a >= last_start, "part {k} of {parts} over {len} started before its neighbour");
                last_start = a;
                last_end = b;
            }
            assert_eq!(last_end, len, "the last part must still reach the end of {len}");
        }
    }

    /// Meter height rounds up, so quiet is short rather than absent.
    #[test]
    fn meter_height_never_hides_a_channel_that_is_making_a_sound() {
        assert_eq!(meter_height(DARK, 18), 0, "black is the one thing that must not light a pixel");
        assert_eq!(meter_height([1, 0, 0], 18), 1, "barely audible must still show one pixel");
        assert_eq!(meter_height([255, 255, 255], 18), 18);
        assert_eq!(meter_height([128, 0, 0], 18), 10);
        // Height follows the brightest component, because the engine encodes loudness as brightness.
        assert_eq!(meter_height([0, 0, 200], 18), meter_height([200, 0, 0], 18));
        assert_eq!(meter_height([255, 255, 255], 0), 0, "an empty edge cannot be lit");
    }

    /// A strip that is not the one the layout was measured on must not panic or claim to be understood.
    #[test]
    fn an_unexpected_pixel_count_is_clamped_and_flagged_rather_than_guessed() {
        for n in [0usize, 1, 30, 50, 99, 300] {
            let l = Layout::for_len(n);
            assert_eq!(l.measured, n == LAYOUT_LEDS, "{n} LEDs: measured flag is wrong");
            for r in [&l.right_edge, &l.left_edge] {
                assert!(r.end <= n, "{n} LEDs: range {r:?} runs off the strip");
                assert!(r.start <= r.end, "{n} LEDs: range {r:?} is inverted");
            }
            // Indexing is what would panic, so exercise it.
            let _ = halves_frame(n, LEFTC, RIGHTC);
            let _ = edge_vu_frame(n, LEFTC, RIGHTC);
        }
    }

    /// A short pixel list must not leave the tail of the strip showing stale colour.
    #[test]
    fn a_short_pixel_list_is_padded_rather_than_truncating_the_strip() {
        let n = 8;
        let mut frame = vec![[9u8, 9, 9], [8, 8, 8]];
        frame.resize(n, [0, 0, 0]);
        assert_eq!(frame.len(), n);
        assert_eq!(frame[2], [0, 0, 0]);
        assert_eq!(frame[0], [9, 9, 9]);
    }

    #[test]
    fn the_default_host_is_a_name_not_a_dhcp_address() {
        // Hard-coding the address it happened to have is how this breaks on a router reboot.
        let w = Wled::new();
        assert!(
            w.host() == "wled.local" || std::env::var("ORBIT_WLED").is_ok(),
            "default host should be the mDNS name, got {}",
            w.host()
        );
    }
    // ── Letterbox detection ─────────────────────────────────────────────────
    //
    // *"top and bottom - if there is black there, but the video is playing, then the strip should pick
    // the colors, right?"* — yes, and the whole point of testing it here is that nothing about it is
    // visible until it is already wrong on a wall.

    /// A grid with `bar` rows of black at top and bottom and `fill` everywhere else.
    fn letterboxed(w: usize, h: usize, bar: usize, fill: [u8; 3]) -> ScreenGrid {
        let mut px = vec![[0u8, 0, 0]; w * h];
        for y in bar..(h - bar) {
            for x in 0..w {
                px[y * w + x] = fill;
            }
        }
        ScreenGrid { w, h, px }
    }

    fn pillarboxed(w: usize, h: usize, bar: usize, fill: [u8; 3]) -> ScreenGrid {
        let mut px = vec![[0u8, 0, 0]; w * h];
        for y in 0..h {
            for x in bar..(w - bar) {
                px[y * w + x] = fill;
            }
        }
        ScreenGrid { w, h, px }
    }

    fn solid(w: usize, h: usize, fill: [u8; 3]) -> ScreenGrid {
        ScreenGrid { w, h, px: vec![fill; w * h] }
    }

    #[test]
    fn a_full_screen_picture_has_no_border() {
        let b = detect_border(&solid(96, 54, [200, 60, 40]));
        assert!(b.is_none(), "{b:?}");
        // And nothing is cropped, so a picture that was never letterboxed cannot change appearance.
        assert!(solid(96, 54, [200, 60, 40]).cropped(b).is_none());
    }

    /// The reported case. A 2.35:1 film in 16:9 is a bar of about 12% — 6.5 of 54 rows.
    #[test]
    fn a_letterboxed_film_is_detected_top_and_bottom_only() {
        let b = detect_border(&letterboxed(96, 54, 7, [180, 40, 30]));
        assert!(!b.unknown);
        // 7 found, plus one cell of blur slack.
        assert_eq!(b.top_bottom, 8);
        assert_eq!(b.left_right, 0, "a letterbox has no side bars: {b:?}");
    }

    #[test]
    fn pillarboxing_is_detected_on_the_other_axis() {
        let b = detect_border(&pillarboxed(96, 54, 12, [40, 90, 200]));
        assert_eq!(b.left_right, 13);
        assert_eq!(b.top_bottom, 0, "{b:?}");
    }

    /// The measurement that proves the fix. Before cropping, the top LEDs average mostly bar.
    #[test]
    fn the_top_leds_read_the_picture_instead_of_the_bar() {
        let fill = [200u8, 50, 20];
        let grid = letterboxed(96, 54, 7, fill);
        let n = LAYOUT_LEDS;

        // Uncropped: the top band is 15% of 54 = 8 rows, of which 7 are black.
        let before = screen_pixels_bordered(n, &grid, Border::none());
        let top_before = before[BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN + 10];
        assert!(
            top_before[0] < 60,
            "the bug: a top LED should be nearly black before cropping, got {top_before:?}"
        );

        // Cropped: the same LED now sees only picture.
        //
        // Compared against a **full-screen** frame of the same colour rather than against `fill`
        // itself, because `region_color` averages in linear light and re-applies gamma (see
        // `ScreenGrid::mean`) — so even a uniform patch of [200,50,20] correctly comes out [177,22,6].
        // The claim worth making is not "the LED equals the fill" but "a letterboxed picture lights
        // this LED exactly as a full-screen picture of the same colour would", which is the user's
        // actual expectation and is gamma-agnostic.
        let reference = screen_pixels_bordered(n, &solid(96, 54, fill), Border::none());
        let after = screen_pixels_bordered(n, &grid, detect_border(&grid));

        let top_i = BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN + 10;
        assert_eq!(
            after[top_i], reference[top_i],
            "after cropping, a top LED should match the full-screen case"
        );
        assert!(after[top_i][0] > 150, "and it should be bright: {:?}", after[top_i]);

        // And the sides, which were never broken, must not have moved.
        let side_i = BOTTOM_RIGHT_RUN + 5;
        assert_eq!(before[side_i], reference[side_i], "the side LEDs were already correct");
        assert_eq!(after[side_i], reference[side_i], "and cropping must not disturb them");
    }

    #[test]
    fn an_all_black_frame_is_unknown_and_never_cropped() {
        let b = detect_border(&solid(96, 54, [0, 0, 0]));
        assert!(b.unknown, "{b:?}");
        assert!(solid(96, 54, [0, 0, 0]).cropped(b).is_none());
    }

    /// A very dark scene must not be read as an enormous border. Both the detector's scan limit and
    /// `cropped`'s own guard exist for this; either alone would do, and having both is the point.
    #[test]
    fn a_border_can_never_eat_more_than_two_thirds_of_the_frame() {
        // A bar far deeper than the 33% scan limit reads as unknown, because the detector never sees
        // picture within the range it looks at.
        let b = detect_border(&letterboxed(96, 54, 25, [200, 200, 200]));
        assert!(b.unknown, "a bar past the scan limit is unknown, not huge: {b:?}");

        // And a hand-made absurd border is refused by the crop itself.
        let absurd = Border { top_bottom: 20, left_right: 40, unknown: false };
        assert!(solid(96, 54, [10, 10, 10]).cropped(absurd).is_none());
    }

    /// Dark but not black must still count as picture — the threshold is 13, not 0.
    #[test]
    fn a_dim_picture_is_picture_not_border() {
        let b = detect_border(&letterboxed(96, 54, 7, [20, 20, 20]));
        assert_eq!(b.top_bottom, 8, "a dim scene is still a scene: {b:?}");
    }

    /// Real bars do not arrive as exact zero: the capture is scaled with a multi-tap filter, so they
    /// come through as a few counts. Below the threshold, they must still read as border.
    #[test]
    fn a_bar_that_is_nearly_black_still_counts_as_border() {
        let mut g = letterboxed(96, 54, 7, [180, 40, 30]);
        for y in 0..7 {
            for x in 0..96 {
                g.px[y * 96 + x] = [4, 3, 5];
                g.px[(53 - y) * 96 + x] = [4, 3, 5];
            }
        }
        let b = detect_border(&g);
        assert_eq!(b.top_bottom, 8, "{b:?}");
    }

    #[test]
    fn cropping_keeps_the_picture_and_nothing_else() {
        let g = letterboxed(20, 20, 4, [7, 8, 9]);
        let c = g.cropped(Border { top_bottom: 4, left_right: 0, unknown: false }).unwrap();
        assert_eq!((c.w, c.h), (20, 12));
        assert!(c.px.iter().all(|p| *p == [7, 8, 9]), "a cropped grid should be all picture");
    }

    // ── Holding the border steady ───────────────────────────────────────────

    #[test]
    fn a_new_border_is_not_believed_immediately() {
        let mut t = BorderTracker::default();
        let bar = Border { top_bottom: 8, left_right: 0, unknown: false };
        // First sight changes nothing: the sampled area must not move on one frame's evidence.
        assert!(t.update(bar).is_none());
        assert!(t.accepted().is_none());
    }

    #[test]
    fn a_border_that_persists_is_adopted() {
        let mut t = BorderTracker { hold: std::time::Duration::from_millis(0), ..Default::default() };
        let bar = Border { top_bottom: 8, left_right: 0, unknown: false };
        t.update(bar);
        assert_eq!(t.update(bar), bar, "a second consistent frame past the hold should adopt it");
    }

    /// The one that matters most. A dark scene reads as `unknown`, and `unknown` must never uncrop —
    /// otherwise the sampling area jumps out and back every time a film goes dark.
    #[test]
    fn an_unknown_frame_never_disturbs_the_accepted_border() {
        let mut t = BorderTracker { hold: std::time::Duration::from_millis(0), ..Default::default() };
        let bar = Border { top_bottom: 8, left_right: 0, unknown: false };
        t.update(bar);
        t.update(bar);
        assert_eq!(t.accepted(), bar);

        let dark = Border { top_bottom: 0, left_right: 0, unknown: true };
        assert_eq!(t.update(dark), bar, "a dark frame must keep the border");
        assert_eq!(t.update(dark), bar);
        assert_eq!(t.accepted(), bar);
    }

    /// A detection alternating between two values must promote neither — that is a flickering sample
    /// region, which is more distracting than a slightly wrong one.
    #[test]
    fn an_alternating_detection_is_never_promoted() {
        let mut t = BorderTracker { hold: std::time::Duration::from_millis(30), ..Default::default() };
        let a = Border { top_bottom: 8, left_right: 0, unknown: false };
        let b = Border { top_bottom: 3, left_right: 0, unknown: false };
        for _ in 0..20 {
            t.update(a);
            t.update(b);
        }
        assert!(t.accepted().is_none(), "neither should ever settle: {:?}", t.accepted());
    }

    #[test]
    fn a_reset_forgets_the_border() {
        let mut t = BorderTracker { hold: std::time::Duration::from_millis(0), ..Default::default() };
        let bar = Border { top_bottom: 8, left_right: 0, unknown: false };
        t.update(bar);
        t.update(bar);
        t.reset();
        assert!(t.accepted().is_none());
    }

    // ── The notification ripple (#42) ────────────────────────────────────────

    #[test]
    fn the_top_edge_constants_match_the_layout() {
        // The backlog specified 30-60 centre 45 from the hand-counted runs; these are derived from
        // the same constants `led_region` uses, so this pins the two together.
        assert_eq!(TOP_EDGE_START, 30);
        assert_eq!(TOP_EDGE_LEN, 31);
        assert_eq!(TOP_EDGE_CENTRE, 45);
        assert_eq!(TOP_EDGE_START + TOP_EDGE_LEN - 1, 60);
    }

    /// The whole reason this exists rather than a whole-strip flash: everything that is not the top
    /// edge must be left exactly as the picture had it.
    #[test]
    fn a_ripple_never_touches_a_pixel_outside_the_top_edge() {
        let base = [40u8, 50, 60];
        for phase in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
            let mut px = vec![base; LAYOUT_LEDS];
            ripple_over(&mut px, [255, 0, 0], phase);
            for (i, p) in px.iter().enumerate() {
                let on_top = (TOP_EDGE_START..TOP_EDGE_START + TOP_EDGE_LEN).contains(&i);
                if !on_top {
                    assert_eq!(*p, base, "phase {phase}: LED {i} should be untouched");
                }
            }
        }
    }

    #[test]
    fn the_ripple_starts_at_the_centre() {
        let mut px = vec![[0u8, 0, 0]; LAYOUT_LEDS];
        ripple_over(&mut px, [255, 255, 255], 0.0);
        let centre = px[TOP_EDGE_CENTRE][0];
        assert!(centre > 200, "the centre should be bright at phase 0, got {centre}");
        // And the ends of the edge should be dark, or it is not a ripple.
        assert!(px[TOP_EDGE_START][0] < 20, "left end: {:?}", px[TOP_EDGE_START]);
        assert!(px[TOP_EDGE_START + TOP_EDGE_LEN - 1][0] < 20);
    }

    /// The front has to actually travel, and symmetrically.
    #[test]
    fn the_front_moves_outward_and_stays_symmetric() {
        let mut prev_peak = 0usize;
        for (n, phase) in [0.0f32, 0.3, 0.6, 0.85].iter().enumerate() {
            let mut px = vec![[0u8, 0, 0]; LAYOUT_LEDS];
            ripple_over(&mut px, [255, 255, 255], *phase);
            // Brightest LED on the right half, as a distance from centre.
            let peak = (TOP_EDGE_CENTRE..TOP_EDGE_START + TOP_EDGE_LEN)
                .max_by_key(|i| px[*i][0])
                .unwrap()
                - TOP_EDGE_CENTRE;
            if n > 0 {
                assert!(peak >= prev_peak, "phase {phase}: front went backwards ({prev_peak} -> {peak})");
            }
            prev_peak = peak;
            // Symmetry: the mirrored LED must match exactly, since distance is |i - centre|.
            for d in 1..=(TOP_EDGE_LEN / 2) {
                assert_eq!(
                    px[TOP_EDGE_CENTRE + d], px[TOP_EDGE_CENTRE - d],
                    "phase {phase}: asymmetric at distance {d}"
                );
            }
        }
    }

    /// It must end at nothing. A ripple cut off mid-brightness reads as a dropped frame.
    #[test]
    fn the_ripple_ends_clean() {
        let base = [77u8, 88, 99];
        let mut px = vec![base; LAYOUT_LEDS];
        ripple_over(&mut px, [255, 0, 0], 1.0);
        assert!(px.iter().all(|p| *p == base), "phase 1 should leave the frame untouched");
    }

    #[test]
    fn the_ripple_composites_rather_than_replacing() {
        // A bright picture must survive between the fronts. At mid-phase the centre is behind the
        // front, so it should still be mostly the picture's own colour.
        let base = [0u8, 200, 0];
        let mut px = vec![base; LAYOUT_LEDS];
        ripple_over(&mut px, [255, 0, 0], 0.7);
        let c = px[TOP_EDGE_CENTRE];
        assert!(c[1] > 150, "the picture's green should mostly survive at the centre: {c:?}");
    }

    /// Same refusal as `led_region`: an unmeasured strip length has no known top edge.
    #[test]
    fn an_unknown_strip_length_is_left_alone() {
        let mut px = vec![[1u8, 2, 3]; 50];
        ripple_over(&mut px, [255, 0, 0], 0.5);
        assert!(px.iter().all(|p| *p == [1, 2, 3]));
    }

    // ── Frequency-positioned brightness (#43) ────────────────────────────────

    #[test]
    fn the_centroid_follows_the_band_with_the_energy() {
        // All bass, all mid, all treble.
        assert_eq!(spectrum_centroid([255, 0, 0]), Some(0.0));
        assert_eq!(spectrum_centroid([0, 255, 0]), Some(0.5));
        assert_eq!(spectrum_centroid([0, 0, 255]), Some(1.0));
        // A balanced spectrum sits in the middle.
        let c = spectrum_centroid([100, 100, 100]).unwrap();
        assert!((c - 0.5).abs() < 1e-5, "{c}");
    }

    /// Silence has no centroid. Returning 0.5 would park a bright spot at mid-height through every
    /// quiet passage, which reads as the mode being stuck.
    #[test]
    fn silence_has_no_position_at_all() {
        assert_eq!(spectrum_centroid([0, 0, 0]), None);
    }

    #[test]
    fn heights_run_bottom_to_top_and_both_edges_agree() {
        let h = led_heights(LAYOUT_LEDS);
        // The top run is the top.
        for i in TOP_EDGE_START..TOP_EDGE_START + TOP_EDGE_LEN {
            assert_eq!(h[i], 1.0, "LED {i} is on the top edge");
        }
        // Both vertical edges must climb, not just one — they run in opposite index directions and a
        // range-based implementation inverts one of them silently.
        let layout = Layout::for_len(LAYOUT_LEDS);
        for indices in [
            layout.right_edge_from_bottom().collect::<Vec<_>>(),
            layout.left_edge_from_bottom().collect::<Vec<_>>(),
        ] {
            let hs: Vec<f32> = indices.iter().map(|i| h[*i]).collect();
            for w in hs.windows(2) {
                assert!(w[1] > w[0], "an edge should climb from the bottom: {hs:?}");
            }
            assert!(hs[0] > 0.0 && *hs.last().unwrap() < 1.0, "edges sit between the runs: {hs:?}");
        }
    }

    /// The headline behaviour: bass lights the bottom, treble lights the top.
    #[test]
    fn the_bright_region_moves_with_the_frequency() {
        let bass = spectrum_frame(LAYOUT_LEDS, [255, 0, 0], [255, 0, 0]);
        let treble = spectrum_frame(LAYOUT_LEDS, [0, 0, 255], [0, 0, 255]);

        // A bottom-run pixel: bright under bass.
        let bottom = 5usize;
        assert!(bass[bottom][0] > 200, "bass should light the bottom: {:?}", bass[bottom]);

        // A top-edge pixel: bright under treble, in blue.
        let top = TOP_EDGE_CENTRE;
        assert!(treble[top][2] > 200, "treble should light the top: {:?}", treble[top]);

        // And each should be near the floor at the other end.
        let floor_max = (255.0 * SPECTRUM_FLOOR * 1.35) as u8;
        assert!(bass[top][0] < floor_max, "bass must not light the top: {:?}", bass[top]);
        assert!(treble[bottom][2] < floor_max, "treble must not light the bottom: {:?}", treble[bottom]);
    }

    /// *"we will lit entire strip but not with high brightness"* — nothing is fully dark while there
    /// is signal, or the mode is just edge-VU with extra steps.
    #[test]
    fn the_whole_strip_stays_lit_at_the_floor() {
        let px = spectrum_frame(LAYOUT_LEDS, [200, 0, 0], [200, 0, 0]);
        for (i, p) in px.iter().enumerate() {
            assert!(p[0] > 0, "LED {i} went fully dark: {p:?}");
        }
    }

    /// The property `halves_frame` exists to have, and it must survive into this mode.
    #[test]
    fn a_hard_panned_mix_still_looks_hard_panned() {
        let px = spectrum_frame(LAYOUT_LEDS, [255, 0, 0], [0, 0, 0]);
        let layout = Layout::for_len(LAYOUT_LEDS);
        for (i, p) in px.iter().enumerate() {
            if layout.left_side.contains(&i) {
                assert!(p[0] > 0, "left LED {i} should carry the left channel: {p:?}");
            } else {
                assert_eq!(*p, [0, 0, 0], "right LED {i} should be silent: {p:?}");
            }
        }
    }

    #[test]
    fn silence_draws_the_floor_and_nothing_brighter() {
        let px = spectrum_frame(LAYOUT_LEDS, [0, 0, 0], [0, 0, 0]);
        assert!(px.iter().all(|p| *p == [0, 0, 0]), "true silence is dark, not a dim wash");
    }

    // ── The listening glow ───────────────────────────────────────────────────

    #[test]
    fn the_glow_stays_on_the_top_edge() {
        let base = [30u8, 30, 30];
        for t in [0.0f32, 0.4, 0.8, 1.2, 1.6] {
            let mut px = vec![base; LAYOUT_LEDS];
            listen_glow(&mut px, t);
            for (i, p) in px.iter().enumerate() {
                if !(TOP_EDGE_START..TOP_EDGE_START + TOP_EDGE_LEN).contains(&i) {
                    assert_eq!(*p, base, "t={t}: LED {i} should be untouched");
                }
            }
        }
    }

    /// It has to actually move, or it is not an animation.
    #[test]
    fn the_glow_breathes() {
        let mut seen: Vec<u8> = Vec::new();
        for step in 0..8 {
            let mut px = vec![[0u8, 0, 0]; LAYOUT_LEDS];
            listen_glow(&mut px, step as f32 * LISTEN_BREATH_SECS / 8.0);
            seen.push(px[TOP_EDGE_CENTRE][2]);
        }
        let lo = *seen.iter().min().unwrap();
        let hi = *seen.iter().max().unwrap();
        assert!(hi - lo > 60, "the breath should be clearly visible: {seen:?}");
    }

    /// It must never go fully dark mid-breath — that reads as a flicker or a dropped frame, not as
    /// "listening".
    #[test]
    fn the_breath_never_reaches_zero_at_the_centre() {
        for step in 0..24 {
            let mut px = vec![[0u8, 0, 0]; LAYOUT_LEDS];
            listen_glow(&mut px, step as f32 * LISTEN_BREATH_SECS / 24.0);
            assert!(
                px[TOP_EDGE_CENTRE][2] > 20,
                "step {step}: the centre went dark: {:?}",
                px[TOP_EDGE_CENTRE]
            );
        }
    }

    #[test]
    fn the_glow_is_centred_and_fades_to_the_ends() {
        let mut px = vec![[0u8, 0, 0]; LAYOUT_LEDS];
        // Peak of the breath.
        listen_glow(&mut px, LISTEN_BREATH_SECS / 2.0);
        let centre = px[TOP_EDGE_CENTRE][2];
        let end = px[TOP_EDGE_START][2];
        assert!(centre > end, "centre {centre} should beat the end {end}");
        assert_eq!(end, 0, "the taper should reach zero at the corner");
        // Symmetric, same reason as the ripple.
        for d in 1..=(TOP_EDGE_LEN / 2) {
            assert_eq!(px[TOP_EDGE_CENTRE + d], px[TOP_EDGE_CENTRE - d], "asymmetric at {d}");
        }
    }

    /// A notification during a capture must win the frame — a message arriving is news, "still
    /// listening" is not.
    #[test]
    fn a_ripple_composited_after_the_glow_wins() {
        let mut px = vec![[0u8, 0, 0]; LAYOUT_LEDS];
        listen_glow(&mut px, LISTEN_BREATH_SECS / 2.0);
        let glow = px[TOP_EDGE_CENTRE];
        ripple_over(&mut px, [255, 0, 0], 0.0);
        assert_ne!(px[TOP_EDGE_CENTRE], glow, "the ripple should be visible over the glow");
        assert!(px[TOP_EDGE_CENTRE][0] > 150, "and it should be the ripple's red");
    }

    #[test]
    fn an_unknown_strip_length_is_left_alone_by_the_glow() {
        let mut px = vec![[9u8, 9, 9]; 40];
        listen_glow(&mut px, 0.5);
        assert!(px.iter().all(|p| *p == [9, 9, 9]));
    }

    // ── The keyboard light (#63) ─────────────────────────────────────────────
    //
    // Getting this range wrong lights the wrong edge of the monitor, which is invisible in the code
    // and obvious in the room. So the bottom edge is pinned three ways: against the hand-counted
    // segment lengths, against `led_region`'s own bottom walk, and against the stereo split's
    // `BOTTOM_MID_SPLIT`. All four statements of the same fact have to agree.

    #[test]
    fn the_bottom_edge_is_the_two_runs_nearest_the_desk() {
        let b = bottom_edge(LAYOUT_LEDS);
        assert_eq!(b.len(), BOTTOM_EDGE_LEN);
        assert_eq!(BOTTOM_EDGE_LEN, 32, "12 + 20, against a top edge of 31");
        // Physically left to right: the bottom-left run first, then round the seam into 0..12.
        let expected: Vec<usize> = (79..99).chain(0..12).collect();
        assert_eq!(b, expected, "the walk must be left to right across the desk, not in index order");
        // Nothing on a vertical edge or the top can be in it.
        for i in TOP_EDGE_START..(TOP_EDGE_START + TOP_EDGE_LEN) {
            assert!(!b.contains(&i), "index {i} is on the top edge and must not be lit as the bottom");
        }
        let l = Layout::for_len(LAYOUT_LEDS);
        for i in l.right_edge.clone().chain(l.left_edge.clone()) {
            assert!(!b.contains(&i), "index {i} is on a vertical edge");
        }
    }

    /// `led_region` decides which part of the *screen* an LED sits next to. Every index the keyboard
    /// light claims must be one it puts in the bottom band — otherwise one of the two is wrong about
    /// where the desk is.
    #[test]
    fn every_keyboard_light_index_is_one_led_region_calls_the_bottom() {
        const W: usize = 96;
        const H: usize = 54;
        for i in bottom_edge(LAYOUT_LEDS) {
            let r = led_region(i, LAYOUT_LEDS, W, H).expect("a measured strip has a region for {i}");
            assert_eq!(r.y1, H, "index {i} must reach the bottom of the frame, got {r:?}");
            assert!(r.y0 > H / 2, "index {i} must be in the lower band, got {r:?}");
        }
        // And the complement: no index outside the bottom edge is in that band.
        let bottom = bottom_edge(LAYOUT_LEDS);
        for i in 0..LAYOUT_LEDS {
            if bottom.contains(&i) {
                continue;
            }
            let r = led_region(i, LAYOUT_LEDS, W, H).unwrap();
            assert!(
                r.y0 == 0 || r.x0 == 0 || r.x1 == W,
                "index {i} is not on the bottom edge, so it must be on the top or a side: {r:?}"
            );
        }
    }

    /// The bottom edge halves evenly, which is the same fact `BOTTOM_MID_SPLIT` encodes. If a future
    /// re-count breaks one it must break both.
    #[test]
    fn the_keyboard_light_range_agrees_with_the_stereo_split() {
        let l = Layout::for_len(LAYOUT_LEDS);
        let b = bottom_edge(LAYOUT_LEDS);
        let left = b.iter().filter(|i| l.left_side.contains(i)).count();
        assert_eq!((left, b.len() - left), (16, 16));
    }

    #[test]
    fn an_unmeasured_strip_gets_no_keyboard_light_at_all() {
        assert!(bottom_edge(50).is_empty(), "a strip the table does not describe has no honest bottom");
        let mut px = vec![[0u8, 0, 0]; 50];
        keylight_over(&mut px, [200, 120, 40]);
        assert!(px.iter().all(|p| *p == [0, 0, 0]), "a guessed range must not be lit");
    }

    #[test]
    fn the_keyboard_light_lifts_a_dark_bottom_edge_and_touches_nothing_else() {
        let mut px = vec![[3u8, 3, 4]; LAYOUT_LEDS];
        let warm = [200u8, 120, 40];
        keylight_over(&mut px, warm);
        let bottom = bottom_edge(LAYOUT_LEDS);
        for i in 0..LAYOUT_LEDS {
            if bottom.contains(&i) {
                assert_eq!(px[i], warm, "index {i} is on the bottom edge and must be lit");
            } else {
                assert_eq!(px[i], [3, 3, 4], "index {i} must keep the picture");
            }
        }
    }

    /// The property that makes this safe to leave switched on: it is a floor, so it can only ever add
    /// light. A white page keeps its white bottom edge.
    #[test]
    fn a_bottom_edge_already_brighter_than_the_light_is_left_alone() {
        let mut px = vec![[255u8, 255, 255]; LAYOUT_LEDS];
        keylight_over(&mut px, [200, 120, 40]);
        assert!(
            px.iter().all(|p| *p == [255, 255, 255]),
            "switching a light on must never make the keyboard darker"
        );
        // Just below the light's peak, so it is lifted; just above, so it is not.
        let warm = [200u8, 120, 40];
        let mut px = vec![[0u8, 0, 0]; LAYOUT_LEDS];
        px[0] = [0, 0, 199];
        px[1] = [0, 0, 201];
        keylight_over(&mut px, warm);
        assert_eq!(px[0], warm, "199 is below the light's peak of 200");
        assert_eq!(px[1], [0, 0, 201], "201 is above it and is the source's business");
    }

    #[test]
    fn a_black_keyboard_light_is_not_a_black_floor() {
        let mut px = vec![[10u8, 10, 10]; LAYOUT_LEDS];
        keylight_over(&mut px, [0, 0, 0]);
        assert!(px.iter().all(|p| *p == [10, 10, 10]), "brightness 0 must apply nothing");
    }

    /// End to end through the settings type, because that is the path `send_frame` takes.
    #[test]
    fn the_configured_light_reaches_the_configured_pixels() {
        let k = crate::integration::keylight::KeyLight { on: true, brightness: 180, warmth: 0.65 };
        let mut px = vec![[0u8, 0, 0]; LAYOUT_LEDS];
        keylight_over(&mut px, k.rgb());
        assert_eq!(px[79], k.rgb(), "the bottom-left corner");
        assert_eq!(px[11], k.rgb(), "the bottom-right corner");
        assert_eq!(px[12], [0, 0, 0], "one past it, up the right edge");
        assert_eq!(px[78], [0, 0, 0], "one before it, up the left edge");
        // Warm: red is the strongest channel and blue the weakest.
        let rgb = k.rgb();
        assert!(rgb[0] > rgb[1] && rgb[1] > rgb[2], "the light must be warm, got {rgb:?}");
    }
}
