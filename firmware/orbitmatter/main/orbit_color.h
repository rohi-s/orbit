// FastLED's colour and palette primitives, ported to plain C11 with no ESP-IDF and no FastLED.
//
// ── Why this file exists ──────────────────────────────────────────────────────────────────────────
//
// `firmware/orbitnode/ORBITNODE_v0.1/effects.h` is the effects engine being carried over to this
// firmware, and it is written entirely in FastLED's vocabulary: `CHSV`, `CRGBPalette16`,
// `ColorFromPalette`, `scale8`, `nscale8_video`, `beatsin8`, `triwave8`, `qadd8`. FastLED is a C++
// Arduino library that wants to own the LED driver; this firmware drives the strip through ESP-IDF's
// RMT and cannot take it. So the maths comes across and the library does not.
//
// ── Why the values were copied and not derived ────────────────────────────────────────────────────
//
// Every algorithm and every palette table here was read out of the FastLED source
// (github.com/FastLED/FastLED at d5e9f0d8, shallow-cloned to ~/orbit-references/fastled) rather than
// reconstructed. That is the project's standing rule and it earns its keep loudly here: an 8-bit
// rounding rule that is off by one, or a palette entry that is 0xD52A00 instead of 0xD42B01, is
// invisible in a diff and plainly visible on a light strip. The specific FastLED file each block came
// from is named in `orbit_color.c` above the block.
//
// The three places FastLED's behaviour is *not* what a reasonable person would guess, all of which
// have tests in `test/test_orbit_color.c`:
//
//   * `scale8(i, 255) == i`, exactly, because FastLED multiplies by `scale + 1` and not by `scale`
//     (`FASTLED_SCALE8_FIXED`, on by default since 3.2). The naive `(i * scale) >> 8` loses the top
//     of the range — a strip at "full brightness" that is actually at 254/255 on every channel.
//   * `hsv2rgb_rainbow` is **not** the textbook HSV conversion. Pure green sits at hue 96 and pure
//     blue at hue 160, not at 85 and 170, and yellow is rendered dim on purpose. See the long comment
//     on `orbit_hsv2rgb_rainbow` in the .c file.
//   * `fill_rainbow` uses saturation 240, not 255, so its "pure red" is (255, 1, 1).
//
// ── What is deliberately not here ─────────────────────────────────────────────────────────────────
//
// `inoise8` (Perlin noise, used by `fxNoise` and `fxFireFlicker`) and `random8`/`random16` (FastLED's
// `rand16seed` LCG, used by the sparkle family). Neither is a colour primitive, both carry their own
// state or tables, and both deserve their own module and their own tests. The effects engine will
// need them; it will not get them from this file.
//
// ── Style ─────────────────────────────────────────────────────────────────────────────────────────
//
// The scalar helpers are `static inline` in this header rather than out of line in the .c, which is
// how FastLED ships them too (`LIB8STATIC` expands to `static inline`). They sit in the innermost
// loop of every effect — `ColorFromPalette` alone calls `scale8` nine times per pixel — and ESP-IDF
// does not build with LTO by default, so out-of-line would mean a real call each time on a core that
// is also holding Wi-Fi, Matter and an HTTP server.

#pragma once

#include <stdbool.h>
#include <stdint.h>

#include "orbit_state.h"  // orbit_rgb_t

#ifdef __cplusplus
extern "C" {
#endif

// ── Colour types ──────────────────────────────────────────────────────────────────────────────────

/// FastLED's `CHSV`. Hue is 0..255 around the wheel, **not** 0..359 and not the textbook wheel — see
/// `orbit_hsv2rgb_rainbow`.
typedef struct {
    uint8_t h;
    uint8_t s;
    uint8_t v;
} orbit_hsv_t;

static inline orbit_rgb_t orbit_rgb_make(uint8_t r, uint8_t g, uint8_t b)
{
    orbit_rgb_t c;
    c.r = r;
    c.g = g;
    c.b = b;
    return c;
}

static inline orbit_hsv_t orbit_hsv_make(uint8_t h, uint8_t s, uint8_t v)
{
    orbit_hsv_t c;
    c.h = h;
    c.s = s;
    c.v = v;
    return c;
}

// ── 8-bit scaling ─────────────────────────────────────────────────────────────────────────────────
//
// From FastLED `src/platforms/shared/scale8.h`, taking the `FASTLED_SCALE8_FIXED == 1` branch
// throughout. `src/fastled_config.h` line 46 sets that to 1 unconditionally, so it is what every
// build of FastLED since 3.2 actually runs; the `== 0` branch is a compatibility escape hatch for
// sketches that depended on the old truncation and is not reproduced here.

/// Scale a byte by a fraction of 256. `scale == 255` is the identity.
///
/// The `1 +` is the whole point. Without it `scale8(255, 255)` is 254 and nothing can reach full
/// brightness; with it the mapping is exact at both ends.
static inline uint8_t orbit_scale8(uint8_t i, uint8_t scale)
{
    return (uint8_t)(((uint16_t)i * (1 + (uint16_t)scale)) >> 8);
}

/// The "video" variant: a non-zero input with a non-zero scale never becomes zero.
///
/// Note it does **not** use the `1 +` fixed form — FastLED keeps the plain truncating multiply here
/// and adds one instead, which is a different curve from `orbit_scale8`. `scale8_video(255, 255)` is
/// 254 + 1 = 255, but `scale8_video(128, 128)` is 64 + 1 = 65 where `scale8(128, 128)` is 64.
/// Effects use this one when a dim pixel going fully black would look like a dead LED.
static inline uint8_t orbit_scale8_video(uint8_t i, uint8_t scale)
{
    return (uint8_t)((((int)i * (int)scale) >> 8) + ((i && scale) ? 1 : 0));
}

/// Scale a 16-bit value by a 16-bit fraction. Needed by `orbit_beatsin16`.
static inline uint16_t orbit_scale16(uint16_t i, uint16_t scale)
{
    return (uint16_t)(((uint32_t)i * (1 + (uint32_t)scale)) / 65536);
}

/// Add, saturating at 255. Used wherever two colours are summed onto one pixel.
static inline uint8_t orbit_qadd8(uint8_t i, uint8_t j)
{
    uint32_t t = (uint32_t)i + (uint32_t)j;
    return (uint8_t)(t > 255 ? 255 : t);
}

/// Subtract, saturating at 0.
///
/// `fxBpm` relies on this: `qsub8(beat, i * 8)` rather than `beat - i * 8`, because the plain
/// subtraction promotes to `int`, goes negative past pixel 32, and then wraps back up to near-255
/// when it is narrowed to the brightness argument — the far end of the strip flares instead of
/// fading.
static inline uint8_t orbit_qsub8(uint8_t i, uint8_t j)
{
    int t = (int)i - (int)j;
    return (uint8_t)(t < 0 ? 0 : t);
}

/// Linear interpolation from `a` to `b`.
///
/// Deliberately asymmetric, and FastLED's comment says why: doing it this way keeps every
/// intermediate in 8 bits on AVR. The visible consequence is that `lerp8by8(0, 255, 128)` is 128 but
/// `lerp8by8(255, 0, 128)` is 127 — a gradient and its reverse are not mirror images. Reproduced
/// rather than "fixed", because a palette built one way and read the other must agree with FastLED's
/// own output.
static inline uint8_t orbit_lerp8by8(uint8_t a, uint8_t b, uint8_t frac)
{
    if (b > a) {
        return (uint8_t)(a + orbit_scale8((uint8_t)(b - a), frac));
    }
    return (uint8_t)(a - orbit_scale8((uint8_t)(a - b), frac));
}

/// Blend `a` towards `b`, with rounding. FastLED's `blend8_16bit`.
///
/// FastLED picks between an 8-bit and a 16-bit formula on `SKETCH_HAS_LARGE_MEMORY`
/// (`src/fl/system/sketch_macros.h`); every ESP32 is in the "huge" tier, so the 16-bit one is what
/// this hardware would run and it is the only one ported. Both endpoints are exact:
/// `blend8(a, b, 0) == a` and `blend8(a, b, 255) == b`.
///
/// The cast of a negative `delta` to `uint32_t` is FastLED's, not a slip: the multiply and the add
/// are all modulo 2^32 and the final sum is in range, so the two's-complement wrap cancels out. Left
/// as-is so the arithmetic is byte-identical.
static inline uint8_t orbit_blend8(uint8_t a, uint8_t b, uint8_t amount_of_b)
{
    int16_t delta = (int16_t)((int16_t)b - (int16_t)a);
    uint32_t partial = ((uint32_t)a << 16);
    partial += (uint32_t)delta * (uint32_t)amount_of_b * 257u;
    partial += 0x8000u;
    return (uint8_t)(partial >> 16);
}

/// Map 0..255 onto `range_start..range_end`. Only used for `ORBIT_LINEARBLEND_NOWRAP`.
static inline uint8_t orbit_map8(uint8_t in, uint8_t range_start, uint8_t range_end)
{
    uint8_t range_width = (uint8_t)(range_end - range_start);
    return (uint8_t)(orbit_scale8(in, range_width) + range_start);
}

// ── Waveforms ─────────────────────────────────────────────────────────────────────────────────────
//
// From FastLED `src/platforms/shared/trig8.h` and `src/lib8tion.h`.

/// 8-bit sine approximation. **Its range is 1..255, centred on 128** — it never returns 0, and it is
/// not symmetric about the centre. Effects that assume a clean 0..255 sweep want `triwave8` or
/// `quadwave8` instead.
uint8_t orbit_sin8(uint8_t theta);

/// `sin8(theta + 64)`. Reaches 255 at theta 0.
uint8_t orbit_cos8(uint8_t theta);

/// 16-bit sine approximation, signed, -32767..32767. Needed by `orbit_beatsin16`.
int16_t orbit_sin16(uint16_t theta);

/// Triangle wave. 0..127 ramps 0..254, 128..255 ramps back 254..0. **Never returns 255** — the
/// output is always even.
static inline uint8_t orbit_triwave8(uint8_t in)
{
    if (in & 0x80) {
        in = (uint8_t)(255 - in);
    }
    return (uint8_t)(in << 1);
}

/// Quadratic ease-in/ease-out, FastLED's `ease8InOutQuad`.
uint8_t orbit_ease8_in_out_quad(uint8_t i);

/// Cubic ease-in/ease-out, FastLED's `ease8InOutCubic`. 3x^2 - 2x^3, clamped to 255.
uint8_t orbit_ease8_in_out_cubic(uint8_t i);

/// S-curve wave, quadratic. `ease8InOutQuad(triwave8(in))`.
uint8_t orbit_quadwave8(uint8_t in);

/// S-curve wave, cubic — spends visibly longer at the limits than a sine.
///
/// This is what `fxBreathe` uses instead of `sin8`, because the eye's response is closer to a cube
/// law and a sine breathe lingers at the bright end and snaps through the dark end.
uint8_t orbit_cubicwave8(uint8_t in);

// ── Beat generators ───────────────────────────────────────────────────────────────────────────────
//
// From FastLED `src/fl/math/beat.h`.
//
// **The one deliberate API change in this file.** FastLED's versions call `millis()` internally; a
// pure module cannot, so every one of these takes `now_ms` as its first argument. Everything else,
// including the `timebase` and `phase_offset` parameters and the unsigned overflow, is FastLED's.
//
// The overflow is load-bearing, not a bug: `(now * bpm88 * 280)` is computed in 32 bits and allowed
// to wrap, and because the result is then shifted right 16 and taken as 16 bits, the wrap *is* the
// sawtooth's wrap. Widening to 64 bits would give different, wrong output. The 280/256 ratio is
// FastLED's approximation of 65536/60000, accurate to about 0.05%.

/// 16-bit sawtooth, BPM in Q8.8 fixed point (120 BPM is 120 * 256 = 30720).
uint16_t orbit_beat88(uint32_t now_ms, uint16_t bpm_88, uint32_t timebase);

/// 16-bit sawtooth, BPM in plain decimal.
uint16_t orbit_beat16(uint32_t now_ms, uint16_t bpm, uint32_t timebase);

/// 8-bit sawtooth, BPM in plain decimal.
uint8_t orbit_beat8(uint32_t now_ms, uint16_t bpm, uint32_t timebase);

/// 16-bit sine oscillating between `lowest` and `highest` at `bpm`.
uint16_t orbit_beatsin16(uint32_t now_ms, uint16_t bpm, uint16_t lowest, uint16_t highest,
                         uint32_t timebase, uint16_t phase_offset);

/// 8-bit sine oscillating between `lowest` and `highest` at `bpm`. This is what `fxBpm` drives from.
uint8_t orbit_beatsin8(uint32_t now_ms, uint16_t bpm, uint8_t lowest, uint8_t highest,
                       uint32_t timebase, uint8_t phase_offset);

// ── HSV to RGB ────────────────────────────────────────────────────────────────────────────────────

/// FastLED's `hsv2rgb_rainbow`, from `src/hsv2rgb.cpp.hpp`.
///
/// **Not the textbook conversion**, and the difference is the visible kind. See the comment on the
/// implementation for what FastLED does and why; the short version is that the hue wheel is bent so
/// that the colours humans name sit at even spacings, and yellow is rendered dark on purpose.
orbit_rgb_t orbit_hsv2rgb_rainbow(orbit_hsv_t hsv);

// ── Pixel operations ──────────────────────────────────────────────────────────────────────────────
//
// From FastLED `src/crgb.cpp.hpp`, `src/crgb.hpp`, `src/fl/gfx/fill.cpp.hpp` and
// `src/fl/gfx/colorutils.cpp.hpp`. These are methods on `CRGB` there and free functions here, since
// `orbit_rgb_t` is a plain struct that other code already reads field by field.

/// `CRGB::nscale8`. Scales all three channels; a dim pixel can reach black.
orbit_rgb_t orbit_rgb_nscale8(orbit_rgb_t c, uint8_t scale);

/// `CRGB::nscale8_video`. A pixel with any channel lit keeps that channel lit.
orbit_rgb_t orbit_rgb_nscale8_video(orbit_rgb_t c, uint8_t scale);

/// Add two colours, saturating per channel. `CRGB::operator+=`.
orbit_rgb_t orbit_rgb_add(orbit_rgb_t a, orbit_rgb_t b);

/// `blend(p1, p2, amountOfP2)` — per-channel `orbit_blend8`, with exact endpoints.
orbit_rgb_t orbit_rgb_blend(orbit_rgb_t p1, orbit_rgb_t p2, uint8_t amount_of_p2);

/// `CRGB::lerp8` — per-channel `orbit_lerp8by8`. Cheaper and coarser than `orbit_rgb_blend`, and
/// asymmetric in the direction of travel; prefer `orbit_rgb_blend` for gradients a user will see.
orbit_rgb_t orbit_rgb_lerp8(orbit_rgb_t a, orbit_rgb_t b, uint8_t amount_of_b);

void orbit_fill_solid(orbit_rgb_t *leds, uint16_t count, orbit_rgb_t color);

/// `fill_rainbow`. **Saturation is 240, not 255** — that is FastLED's value, and it is why the first
/// pixel of a rainbow fill is (255, 1, 1) rather than pure red. It takes the harsh edge off the
/// primaries; keeping 255 here would make this fill disagree with every FastLED sketch.
void orbit_fill_rainbow(orbit_rgb_t *leds, uint16_t count, uint8_t initial_hue, uint8_t delta_hue);

/// `fadeToBlackBy`. Note this is the **non-video** scale, so repeated fades do reach black. FastLED's
/// `fadeLightBy`/`fade_video` are the video-scaled variants and are not ported; effects here want the
/// one that finishes.
void orbit_fade_to_black_by(orbit_rgb_t *leds, uint16_t count, uint8_t fade_by);

// ── Palettes ──────────────────────────────────────────────────────────────────────────────────────

/// FastLED's `CRGBPalette16`. Wrapped in a struct so it can be returned by value, as
/// `currentPalette()` in `effects.h` does.
typedef struct {
    orbit_rgb_t entries[16];
} orbit_palette16_t;

typedef enum {
    /// Nearest entry, no interpolation. Sixteen hard bands.
    ORBIT_NOBLEND = 0,
    /// Interpolate between entries, wrapping from entry 15 back to entry 0.
    ORBIT_LINEARBLEND = 1,
    /// Interpolate, but compress the index into 0..239 first so the top of the range does not wrap
    /// round to entry 0. Not used by any effect today; ported because leaving it out would make the
    /// enum silently disagree with FastLED's, and someone would eventually pass a 2.
    ORBIT_LINEARBLEND_NOWRAP = 2,
} orbit_blend_t;

/// The stock palettes, byte-for-byte from FastLED `src/colorpalettes.cpp.hpp`.
///
/// These are the ones `effects.h` actually names. FastLED's `PartyColors_p` and friends are declared
/// `PROGMEM` there for AVR's sake; here they are ordinary `const` in flash.
extern const orbit_palette16_t ORBIT_PALETTE_RAINBOW;
extern const orbit_palette16_t ORBIT_PALETTE_RAINBOW_STRIPE;
extern const orbit_palette16_t ORBIT_PALETTE_PARTY;
extern const orbit_palette16_t ORBIT_PALETTE_CLOUD;
extern const orbit_palette16_t ORBIT_PALETTE_LAVA;
extern const orbit_palette16_t ORBIT_PALETTE_OCEAN;
extern const orbit_palette16_t ORBIT_PALETTE_FOREST;
/// Used by `fxFireFlicker` regardless of the selected palette, because that effect is a fire.
/// FastLED's note applies: feed it 0..240, since the last 15 entries wrap from white back to black.
extern const orbit_palette16_t ORBIT_PALETTE_HEAT;

/// All sixteen entries set to one colour, as `CRGBPalette16(CRGB)` does. This is how the "Primary
/// Color" and "Random Cycle" palette ids are built.
orbit_palette16_t orbit_palette_from_rgb(orbit_rgb_t color);

/// All sixteen entries set to one colour, converted through `orbit_hsv2rgb_rainbow`.
orbit_palette16_t orbit_palette_from_hsv(orbit_hsv_t color);

/// FastLED's `ColorFromPalette(pal, index, brightness, blendType)`.
///
/// Taken by pointer rather than by value: 48 bytes copied per pixel, on a 99-LED strip, at 60 fps, on
/// the busiest core in the project, is not a copy worth making.
///
/// Two behaviours worth knowing before an effect leans on them, both tested:
///   * With `ORBIT_LINEARBLEND`, index 240..255 interpolates from entry 15 back round to entry 0. A
///     palette whose first and last entries are far apart therefore has a seam there.
///   * `brightness` is applied as `scale8(channel, brightness + 1)`, which is why 128 yields 129 and
///     not 128. `brightness == 0` is short-circuited to black.
orbit_rgb_t orbit_color_from_palette(const orbit_palette16_t *pal, uint8_t index, uint8_t brightness,
                                     orbit_blend_t blend_type);

#ifdef __cplusplus
}
#endif
