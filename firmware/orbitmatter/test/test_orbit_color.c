// Native tests for `orbit_color`. Build and run:
//
//     cc -Wall -Wextra -Werror -I../main -o /tmp/tc test_orbit_color.c ../main/orbit_color.c && /tmp/tc
//
// ── Where the expected values came from ───────────────────────────────────────────────────────────
//
// **Not from this implementation.** A test written from your own output only proves the code agrees
// with itself, and every failure mode in this module is of the kind that agrees with itself
// perfectly and looks wrong on the wall.
//
// So real FastLED was built and asked. A throwaway C++ harness against
// ~/orbit-references/fastled at d5e9f0d8 (`#define FASTLED_STUB_IMPL`, including
// hsv2rgb.cpp.hpp, crgb.cpp.hpp, crgb_extra.cpp.hpp, colorpalettes.cpp.hpp,
// fl/gfx/colorutils.cpp.hpp and fl/gfx/fill.cpp.hpp directly, with a stub `fl::millis()`) dumped:
//
//   * `hsv2rgb_rainbow` for all 256 hues at sat 255 and at sat 240, plus a 52x52 sat/value grid;
//   * `ColorFromPalette` for all 8 stock palettes x all 256 indices x {LINEARBLEND 255, NOBLEND 255,
//     LINEARBLEND at brightness 128, LINEARBLEND_NOWRAP at brightness 200};
//   * `sin8`/`cos8`/`triwave8`/`cubicwave8`/`quadwave8` for all 256 inputs and `sin16` across its
//     range;
//   * `scale8`/`scale8_video`/`lerp8by8`/`blend8` over the full 256x256 input grid;
//   * `beat16`/`beatsin8`/`beatsin16` over 200 seconds;
//   * `fill_rainbow`, `nscale8`, `nscale8_video`, `fadeToBlackBy`, `operator+=`, `blend`, `lerp8`,
//     and the single-colour `CRGBPalette16` constructors.
//
// That was 321,920 comparisons and it found nothing, which is the outcome you want and not the one
// you assume. The harness is scratch and is not checked in — reproducing it takes ten minutes and
// pinning a copy of FastLED into this repo does not. What *is* checked in is the subset below: the
// specific values that pin down the behaviour a future edit is most likely to break. Every number in
// this file is FastLED's own output, not a rederivation.
//
// One thing the comparison did catch, though not in the code: hand-arithmetic is unreliable here.
// Working `hsv2rgb_rainbow(85, 255, 255)` through on paper gave (145, 183, 0) — the section offset
// was misread as 5 rather than 21. FastLED says (59, 226, 0). The implementation had been right all
// along. If you change something here and the numbers move, rebuild the harness; do not re-derive.

#include <stdio.h>

#include "orbit_color.h"

static int failures;
static int checks;

#define CHECK(cond, ...)                                   \
    do {                                                   \
        checks++;                                          \
        if (!(cond)) {                                     \
            printf("  FAIL %s:%d — ", __func__, __LINE__); \
            printf(__VA_ARGS__);                           \
            printf("\n");                                  \
            failures++;                                    \
        }                                                  \
    } while (0)

#define CHECK_RGB(c, er, eg, eb)                                                             \
    do {                                                                                     \
        orbit_rgb_t c_ = (c);                                                                \
        CHECK(c_.r == (er) && c_.g == (eg) && c_.b == (eb), "expected (%d,%d,%d), got (%d,%d,%d)", \
              (int)(er), (int)(eg), (int)(eb), (int)c_.r, (int)c_.g, (int)c_.b);             \
    } while (0)

// ── Scaling ───────────────────────────────────────────────────────────────────────────────────────

/// The rounding rule, which is the single most-often-got-wrong thing in this file.
///
/// FastLED multiplies by `scale + 1`, not by `scale` (`FASTLED_SCALE8_FIXED`, default 1 since 3.2).
/// The naive `(i * scale) >> 8` gives 254 for `scale8(255, 255)`, and a strip that can never quite
/// reach full white is the sort of thing that gets blamed on the LEDs.
static void scale8_rounding_edges(void)
{
    CHECK(orbit_scale8(255, 255) == 255, "scale8(255,255) must be 255, got %d",
          orbit_scale8(255, 255));
    CHECK(orbit_scale8(1, 255) == 1, "scale8(i,255) is the identity");
    CHECK(orbit_scale8(200, 255) == 200, "scale8(i,255) is the identity");
    CHECK(orbit_scale8(255, 0) == 0, "a zero scale is black");
    CHECK(orbit_scale8(0, 255) == 0, "black stays black");
    CHECK(orbit_scale8(255, 128) == 128, "scale8(255,128) is 128, got %d", orbit_scale8(255, 128));
    CHECK(orbit_scale8(128, 128) == 64, "scale8(128,128) is 64, got %d", orbit_scale8(128, 128));
    // The truncation that `scale8_video` exists to work around.
    CHECK(orbit_scale8(1, 1) == 0, "scale8(1,1) rounds to zero");
    CHECK(orbit_scale8(255, 1) == 1, "scale8(255,1) is 1");
}

/// `scale8_video` keeps a lit pixel lit — but only if the scale is itself non-zero. Effects that dim
/// a strip towards nothing rely on the first half; effects that dim it *to* nothing must not use it.
///
/// Note it does not use the `1 +` form, so it is a different curve from `scale8`, not just a clamped
/// one: at (128,128) it gives 65 where `scale8` gives 64.
static void scale8_video_never_extinguishes_a_lit_pixel(void)
{
    CHECK(orbit_scale8_video(1, 1) == 1, "a dim pixel survives a dim scale");
    CHECK(orbit_scale8_video(255, 1) == 1, "so does a bright pixel at the dimmest non-zero scale");
    CHECK(orbit_scale8_video(255, 255) == 255, "and the top of the range is still exact");
    CHECK(orbit_scale8_video(128, 128) == 65, "video is a different curve: 65, not 64, got %d",
          orbit_scale8_video(128, 128));
    CHECK(orbit_scale8_video(0, 255) == 0, "black stays black");
    CHECK(orbit_scale8_video(255, 0) == 0, "**a zero scale is still black** — video does not save it");
}

/// `lerp8by8` is asymmetric on purpose: FastLED keeps every intermediate inside 8 bits, which costs
/// it a half-step in one direction. A gradient and its reverse are therefore not mirror images.
static void lerp8by8_is_deliberately_asymmetric(void)
{
    CHECK(orbit_lerp8by8(0, 255, 128) == 128, "forwards: 128");
    CHECK(orbit_lerp8by8(255, 0, 128) == 127, "backwards: 127, not 128, got %d",
          orbit_lerp8by8(255, 0, 128));
    CHECK(orbit_lerp8by8(10, 200, 0) == 10, "frac 0 is the start");
    CHECK(orbit_lerp8by8(10, 200, 255) == 200, "frac 255 is the end");
}

/// `blend8` is the rounded one, and both endpoints must be exact — `orbit_rgb_blend` leans on that
/// to guarantee `blend(a, b, 255) == b` for a gradient's last pixel.
static void blend8_has_exact_endpoints(void)
{
    CHECK(orbit_blend8(10, 200, 0) == 10, "amount 0 keeps a");
    CHECK(orbit_blend8(10, 200, 255) == 200, "amount 255 takes b");
    CHECK(orbit_blend8(0, 255, 128) == 128, "midpoint up");
    CHECK(orbit_blend8(255, 0, 128) == 127, "midpoint down rounds the other way, got %d",
          orbit_blend8(255, 0, 128));
    // The one-step case, which is where the 16-bit formula differs from the older 8-bit one.
    CHECK(orbit_blend8(255, 0, 1) == 254, "one step down from 255 is 254, got %d",
          orbit_blend8(255, 0, 1));
}

static void qadd8_and_qsub8_saturate(void)
{
    CHECK(orbit_qadd8(200, 100) == 255, "addition clamps at 255");
    CHECK(orbit_qadd8(0, 0) == 0, "and does not misbehave at zero");
    CHECK(orbit_qsub8(100, 200) == 0, "subtraction clamps at 0");
    // `fxBpm` on a 99-LED strip: without qsub8 the subtraction goes negative and wraps, and the far
    // end of the strip flares bright instead of fading.
    CHECK(orbit_qsub8(64, 200) == 0, "a pixel past the end of the tail is off, not bright");

    // **Worth knowing before this module is wired in.** `effects.h` writes `qsub8(beat, i * 8)` with
    // `i` a uint16_t. `i * 8` exceeds 255 from pixel 32 onward and is truncated by the uint8_t
    // parameter, so pixel 32 sees 0 and the tail restarts — the flare qsub8 was chosen to prevent
    // happens anyway, one wrap further along. That is a bug in the caller, not here, and this file
    // does not paper over it: the truncation below is FastLED's behaviour too.
    CHECK(orbit_qsub8(64, (uint8_t)(32 * 8)) == 64, "255-and-over arguments truncate, they do not clamp");
}

// ── Waveforms ─────────────────────────────────────────────────────────────────────────────────────

/// `sin8` is a 1..255 wave centred on 128, not an even 0..255 sweep, and it is not symmetric about
/// the centre. Anything that wants to reach exactly 0 wants `triwave8`.
static void sin8_is_not_a_clean_zero_to_255_sweep(void)
{
    CHECK(orbit_sin8(0) == 128, "sin8(0) is the midpoint, got %d", orbit_sin8(0));
    CHECK(orbit_sin8(64) == 255, "sin8(64) peaks at 255, got %d", orbit_sin8(64));
    CHECK(orbit_sin8(128) == 128, "sin8(128) back to the midpoint, got %d", orbit_sin8(128));
    CHECK(orbit_sin8(192) == 1, "**sin8(192) is 1, not 0** — the trough never reaches black, got %d",
          orbit_sin8(192));
    CHECK(orbit_cos8(0) == 255, "cos8 is sin8 shifted a quarter turn");
    CHECK(orbit_sin8(127) == 131, "and it is not symmetric: sin8(127) is 131, got %d",
          orbit_sin8(127));

    int min = 255, max = 0;
    for (int i = 0; i < 256; i++) {
        uint8_t v = orbit_sin8((uint8_t)i);
        if (v < min) min = v;
        if (v > max) max = v;
    }
    CHECK(min == 1 && max == 255, "sin8's range is 1..255, got %d..%d", min, max);
}

/// `triwave8` is the one that does reach 0 — and never reaches 255, because it is `in << 1` and so
/// always even. An effect that tests `== 255` on it waits forever.
static void triwave8_never_reaches_255(void)
{
    CHECK(orbit_triwave8(0) == 0, "starts at 0");
    CHECK(orbit_triwave8(127) == 254, "peaks at 254, got %d", orbit_triwave8(127));
    CHECK(orbit_triwave8(128) == 254, "and holds the peak for one step");
    CHECK(orbit_triwave8(255) == 0, "wraps back to 0, not 255");

    for (int i = 0; i < 256; i++) {
        if (orbit_triwave8((uint8_t)i) == 255) {
            CHECK(false, "triwave8(%d) reached 255, which it must never do", i);
            break;
        }
    }
}

/// The easing curves `fxBreathe` depends on. Values from FastLED.
static void cubicwave8_and_quadwave8_landmarks(void)
{
    CHECK(orbit_cubicwave8(0) == 0, "cubicwave8(0) is 0");
    CHECK(orbit_cubicwave8(64) == 128, "cubicwave8(64) is the midpoint, got %d",
          orbit_cubicwave8(64));
    CHECK(orbit_cubicwave8(127) == 255, "cubicwave8 does reach 255, got %d", orbit_cubicwave8(127));
    CHECK(orbit_quadwave8(64) == 129, "quadwave8(64) is 129, one off the cubic, got %d",
          orbit_quadwave8(64));
    CHECK(orbit_quadwave8(0) == 0, "quadwave8(0) is 0");
}

// ── HSV ───────────────────────────────────────────────────────────────────────────────────────────

/// The headline difference from a textbook HSV conversion, and the reason this file exists rather
/// than a ten-line `hsv2rgb`.
///
/// A textbook conversion puts the three primaries at hue 0, 85 and 170. FastLED's rainbow puts them
/// at 0, **96** and **160**, because it divides the wheel into eight named sections rather than six
/// equal ones. Substituting the textbook version leaves red where it is and moves everything else,
/// which on a strip reads as "the greens went wrong" — not as "the conversion is different".
static void hsv_primaries_are_not_where_the_textbook_puts_them(void)
{
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(0, 255, 255)), 255, 0, 0);
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(96, 255, 255)), 0, 255, 0);
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(160, 255, 255)), 0, 0, 255);

    // And the textbook positions are emphatically not primaries.
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(85, 255, 255)), 59, 226, 0);
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(170, 255, 255)), 26, 0, 229);
}

/// Hue is a byte and the wheel closes. 255 must be a near-red that is continuous with 0.
static void hsv_hue_wraps_at_255(void)
{
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(255, 255, 255)), 253, 0, 2);
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make((uint8_t)(255 + 1), 255, 255)), 255, 0, 0);

    // No discontinuity anywhere on the wheel: adjacent hues never jump by more than a few counts on
    // any channel. This is the property that a mis-sectioned rewrite breaks, and it is visible as a
    // hard edge in a rainbow fill.
    for (int i = 0; i < 256; i++) {
        orbit_rgb_t a = orbit_hsv2rgb_rainbow(orbit_hsv_make((uint8_t)i, 255, 255));
        orbit_rgb_t b = orbit_hsv2rgb_rainbow(orbit_hsv_make((uint8_t)(i + 1), 255, 255));
        int dr = (int)a.r - (int)b.r, dg = (int)a.g - (int)b.g, db = (int)a.b - (int)b.b;
        if (dr < 0) dr = -dr;
        if (dg < 0) dg = -dg;
        if (db < 0) db = -db;
        if (dr > 6 || dg > 6 || db > 6) {
            CHECK(false, "hue %d -> %d jumps by (%d,%d,%d)", i, (i + 1) & 0xFF, dr, dg, db);
            break;
        }
    }
}

/// FastLED renders yellow dark on purpose: "'pure' yellow is perceived to be 93% as bright as
/// white", so full 255/255/0 glares. Hue 64 is (171, 170, 0), not (255, 255, 0). Anyone "fixing"
/// this will make the yellow band of every rainbow effect jump out of the strip.
static void hsv_yellow_is_deliberately_dim(void)
{
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(64, 255, 255)), 171, 170, 0);
}

/// Saturation 0 is white regardless of hue; value 0 is black regardless of everything.
static void hsv_saturation_and_value_extremes(void)
{
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(0, 0, 255)), 255, 255, 255);
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(96, 0, 255)), 255, 255, 255);
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(0, 255, 0)), 0, 0, 0);
    // Value is squared through scale8_video before it is applied, so half value is not half output.
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(0, 255, 128)), 65, 0, 0);
}

// ── Palettes ──────────────────────────────────────────────────────────────────────────────────────

/// Spot-check the tables themselves against `src/colorpalettes.cpp.hpp`. A transcription slip in one
/// entry of one palette is invisible until someone selects that palette.
static void palette_tables_match_fastled(void)
{
    CHECK_RGB(ORBIT_PALETTE_RAINBOW.entries[0], 0xFF, 0x00, 0x00);
    CHECK_RGB(ORBIT_PALETTE_RAINBOW.entries[1], 0xD5, 0x2A, 0x00);
    CHECK_RGB(ORBIT_PALETTE_RAINBOW.entries[6], 0x00, 0xFF, 0x00);
    CHECK_RGB(ORBIT_PALETTE_RAINBOW.entries[15], 0xD5, 0x00, 0x2B);

    CHECK_RGB(ORBIT_PALETTE_PARTY.entries[0], 0x55, 0x00, 0xAB);
    CHECK_RGB(ORBIT_PALETTE_PARTY.entries[15], 0x00, 0x07, 0xF9);

    // Every odd entry of RainbowStripe is black — that is what makes it stripes.
    for (int i = 1; i < 16; i += 2) {
        CHECK_RGB(ORBIT_PALETTE_RAINBOW_STRIPE.entries[i], 0, 0, 0);
    }
    CHECK_RGB(ORBIT_PALETTE_RAINBOW_STRIPE.entries[0], 0xFF, 0x00, 0x00);

    CHECK_RGB(ORBIT_PALETTE_CLOUD.entries[0], 0x00, 0x00, 0xFF);   // Blue
    CHECK_RGB(ORBIT_PALETTE_CLOUD.entries[1], 0x00, 0x00, 0x8B);   // DarkBlue
    CHECK_RGB(ORBIT_PALETTE_CLOUD.entries[13], 0xFF, 0xFF, 0xFF);  // White
    CHECK_RGB(ORBIT_PALETTE_LAVA.entries[0], 0x00, 0x00, 0x00);    // Black
    CHECK_RGB(ORBIT_PALETTE_LAVA.entries[11], 0xFF, 0xA5, 0x00);   // Orange
    CHECK_RGB(ORBIT_PALETTE_LAVA.entries[12], 0xFF, 0xFF, 0xFF);   // White
    CHECK_RGB(ORBIT_PALETTE_OCEAN.entries[0], 0x19, 0x19, 0x70);   // MidnightBlue
    CHECK_RGB(ORBIT_PALETTE_OCEAN.entries[14], 0x00, 0xFF, 0xFF);  // Aqua
    CHECK_RGB(ORBIT_PALETTE_FOREST.entries[0], 0x00, 0x64, 0x00);  // DarkGreen
    CHECK_RGB(ORBIT_PALETTE_FOREST.entries[13], 0x7C, 0xFC, 0x00); // LawnGreen
    CHECK_RGB(ORBIT_PALETTE_HEAT.entries[0], 0x00, 0x00, 0x00);
    CHECK_RGB(ORBIT_PALETTE_HEAT.entries[15], 0xFF, 0xFF, 0xFF);
}

/// Indices that are multiples of 16 take the no-blend path whatever the blend flag, so they return
/// the entry untouched. This is the anchor everything else interpolates between.
static void color_from_palette_hits_entries_on_multiples_of_16(void)
{
    for (int i = 0; i < 16; i++) {
        orbit_rgb_t got =
            orbit_color_from_palette(&ORBIT_PALETTE_PARTY, (uint8_t)(i * 16), 255, ORBIT_LINEARBLEND);
        orbit_rgb_t want = ORBIT_PALETTE_PARTY.entries[i];
        CHECK(got.r == want.r && got.g == want.g && got.b == want.b,
              "index %d should be entry %d exactly", i * 16, i);
    }
}

/// The blend flag, and what it costs to get it wrong: NOBLEND on a 16-entry palette across 99 LEDs
/// is sixteen visible bands.
static void color_from_palette_blends_between_entries(void)
{
    // Rainbow entries 0 and 1 are 0xFF0000 and 0xD52A00; halfway between them, FastLED says:
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 8, 255, ORBIT_LINEARBLEND), 234, 21, 0);
    // NOBLEND snaps back to entry 0.
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 8, 255, ORBIT_NOBLEND), 255, 0, 0);
    // ...and stays there right up to the next multiple of 16.
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 15, 255, ORBIT_NOBLEND), 255, 0, 0);
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 16, 255, ORBIT_NOBLEND), 213, 42, 0);

    // Party is a better witness for a colour that moves on all three channels.
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_PARTY, 8, 255, ORBIT_LINEARBLEND), 108, 0, 147);
}

/// The wrap. Indices 241..255 interpolate from entry 15 back round to entry 0, so a palette whose
/// ends do not meet has a seam there.
///
/// HeatColors is the loud case and FastLED warns about it in its own source: entry 15 is white and
/// entry 0 is black, so the top sixteenth of the range ramps a fire down to nothing. Its advice is to
/// feed that palette 0..240 only, which is why `fxFireFlicker` scales its heat into 20..220.
static void color_from_palette_index_wraps_from_15_to_0(void)
{
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 255, 255, ORBIT_LINEARBLEND), 253, 0, 2);
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 240, 255, ORBIT_LINEARBLEND), 213, 0, 43);

    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_HEAT, 240, 255, ORBIT_LINEARBLEND), 255, 255, 255);
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_HEAT, 248, 255, ORBIT_LINEARBLEND), 127, 127, 127);
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_HEAT, 255, 255, ORBIT_LINEARBLEND), 15, 15, 15);
}

/// `LINEARBLEND_NOWRAP` compresses the index into 0..239 first, so nothing ever blends past entry 15.
static void color_from_palette_nowrap_avoids_the_seam(void)
{
    orbit_rgb_t top =
        orbit_color_from_palette(&ORBIT_PALETTE_HEAT, 255, 255, ORBIT_LINEARBLEND_NOWRAP);
    CHECK(top.r > 200 && top.g > 200 && top.b > 200,
          "NOWRAP at the top of the range must stay near white, got (%d,%d,%d)", top.r, top.g,
          top.b);
    // FastLED's exact value at brightness 200, index 255, on the rainbow palette.
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 255, 200, ORBIT_LINEARBLEND_NOWRAP),
              165, 0, 35);
}

/// The brightness argument is `scale8(channel, brightness + 1)`, so 128 gives 129 and not 128. Worth
/// pinning: it is the difference between this and a hand-rolled `scale8(c, bri)`.
static void color_from_palette_brightness_rounding(void)
{
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 0, 255, ORBIT_LINEARBLEND), 255, 0, 0);
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 0, 128, ORBIT_LINEARBLEND), 129, 0, 0);
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 0, 0, ORBIT_LINEARBLEND), 0, 0, 0);
    CHECK_RGB(orbit_color_from_palette(&ORBIT_PALETTE_RAINBOW, 8, 128, ORBIT_LINEARBLEND), 118, 10, 0);
}

/// The "Primary Color" and "Random Cycle" palette ids in `effects.h` are built this way.
///
/// **This test was written wrong the first time**, asserting that every index returns the palette's
/// colour exactly. It does not, and neither does FastLED: interpolating between two *identical*
/// entries can lose a count, because `scale8(c, f1) + scale8(c, f2)` truncates twice and f1 + f2 is
/// 255, not 256. (17, 200, 3) comes back as (16, 200, 2) at most indices — checked against real
/// FastLED across all 256, which agrees exactly, including which indices are exact and which are not.
///
/// So a strip filled from a single-colour palette is imperceptibly darker than the same colour drawn
/// with `fill_solid`, and 1/16th of it is not. That is FastLED's behaviour and it is reproduced, not
/// corrected: correcting it here would make Orbit's "Primary Color" palette disagree with every
/// other FastLED-derived rendering of the same idea.
static void a_single_colour_palette_is_flat(void)
{
    orbit_palette16_t pal = orbit_palette_from_rgb(orbit_rgb_make(17, 200, 3));
    for (int i = 0; i < 16; i++) {
        CHECK_RGB(pal.entries[i], 17, 200, 3);
    }
    // Exact on the entry boundaries...
    for (int i = 0; i < 256; i += 16) {
        CHECK_RGB(orbit_color_from_palette(&pal, (uint8_t)i, 255, ORBIT_LINEARBLEND), 17, 200, 3);
    }
    // ...and one count down in between, which is FastLED's own answer.
    CHECK_RGB(orbit_color_from_palette(&pal, 7, 255, ORBIT_LINEARBLEND), 16, 200, 2);
    CHECK_RGB(orbit_color_from_palette(&pal, 8, 255, ORBIT_LINEARBLEND), 16, 200, 2);
    CHECK_RGB(orbit_color_from_palette(&pal, 255, 255, ORBIT_LINEARBLEND), 17, 200, 2);
    // NOBLEND never interpolates, so it is exact everywhere.
    for (int i = 0; i < 256; i += 7) {
        CHECK_RGB(orbit_color_from_palette(&pal, (uint8_t)i, 255, ORBIT_NOBLEND), 17, 200, 3);
    }

    // The HSV form goes through the rainbow conversion, so hue 40 is not what a textbook says either.
    orbit_palette16_t hpal = orbit_palette_from_hsv(orbit_hsv_make(40, 255, 255));
    orbit_rgb_t expect = orbit_hsv2rgb_rainbow(orbit_hsv_make(40, 255, 255));
    CHECK(hpal.entries[0].r == expect.r && hpal.entries[7].g == expect.g,
          "the HSV palette constructor must use the rainbow conversion");
}

// ── Pixel operations ──────────────────────────────────────────────────────────────────────────────

/// `fill_rainbow` uses saturation **240**, not 255. Its "red" is (255, 1, 1). Setting 255 here would
/// make every rainbow effect disagree with the FastLED sketch it was copied from, in a way that only
/// shows up as slightly harsher primaries.
static void fill_rainbow_uses_saturation_240(void)
{
    orbit_rgb_t buf[3];
    orbit_fill_rainbow(buf, 3, 0, 1);
    CHECK_RGB(buf[0], 255, 1, 1);
    CHECK_RGB(buf[1], 253, 2, 1);
    CHECK_RGB(buf[2], 250, 5, 1);
    // Same conversion, saturation 255, for contrast.
    CHECK_RGB(orbit_hsv2rgb_rainbow(orbit_hsv_make(0, 255, 255)), 255, 0, 0);
}

/// `fadeToBlackBy` uses the non-video scale, so a strip left fading does reach black. The video
/// variant would leave a floor of lit pixels behind, which on a dark wall reads as a fault.
static void fade_to_black_by_actually_reaches_black(void)
{
    orbit_rgb_t px[1] = {{1, 1, 1}};
    orbit_fade_to_black_by(px, 1, 254);
    CHECK_RGB(px[0], 0, 0, 0);

    // The same scale through the video path keeps it lit — this is the distinction being relied on.
    CHECK_RGB(orbit_rgb_nscale8_video(orbit_rgb_make(1, 1, 1), 1), 1, 1, 1);

    // A fade of 0 must be a no-op, not a rounding loss; otherwise a paused effect slowly dims.
    orbit_rgb_t keep[1] = {{11, 244, 5}};
    orbit_fade_to_black_by(keep, 1, 0);
    CHECK_RGB(keep[0], 11, 244, 5);
}

static void rgb_blend_and_add(void)
{
    orbit_rgb_t a = orbit_rgb_make(255, 0, 0);
    orbit_rgb_t b = orbit_rgb_make(0, 0, 255);
    CHECK_RGB(orbit_rgb_blend(a, b, 0), 255, 0, 0);
    CHECK_RGB(orbit_rgb_blend(a, b, 255), 0, 0, 255);
    CHECK_RGB(orbit_rgb_blend(a, b, 128), 127, 0, 128);

    // Adding saturates rather than wrapping — `fxChase` adds onto a fading strip and a wrap there
    // would show as a black pixel exactly where the head is brightest.
    CHECK_RGB(orbit_rgb_add(orbit_rgb_make(200, 10, 0), orbit_rgb_make(100, 10, 0)), 255, 20, 0);
}

// ── Beats ─────────────────────────────────────────────────────────────────────────────────────────

/// The beat generators, including their 32-bit overflow. Values from FastLED with a stubbed
/// `millis()`; the point of pinning them is that a "tidy-up" to 64-bit maths changes every one.
static void beat_generators_match_fastled(void)
{
    CHECK(orbit_beat16(0, 60, 0) == 0, "at t=0 the sawtooth is at 0");
    CHECK(orbit_beat16(997, 60, 0) == 65428, "beat16(997ms, 60bpm) is 65428, got %d",
          orbit_beat16(997, 60, 0));
    CHECK(orbit_beat16(99700, 137, 0) == 62749, "beat16(99700ms, 137bpm) is 62749, got %d",
          orbit_beat16(99700, 137, 0));

    CHECK(orbit_beatsin8(0, 60, 0, 255, 0, 0) == 128, "beatsin8 starts at the midpoint, got %d",
          orbit_beatsin8(0, 60, 0, 255, 0, 0));
    CHECK(orbit_beatsin8(997, 60, 0, 255, 0, 0) == 125, "beatsin8(997ms) is 125, got %d",
          orbit_beatsin8(997, 60, 0, 255, 0, 0));
    CHECK(orbit_beatsin16(997, 137, 100, 60000, 0, 17) == 59442, "beatsin16(997ms) is 59442, got %d",
          orbit_beatsin16(997, 137, 100, 60000, 0, 17));

    // Whatever the phase, the output must stay inside the requested range. `fxBpm` passes 64..255
    // and uses the result as a brightness; a value below the floor would flicker the strip dark.
    for (uint32_t t = 0; t < 40000; t += 313) {
        uint8_t v = orbit_beatsin8(t, 87, 64, 255, 0, 0);
        if (v < 64) {
            CHECK(false, "beatsin8 fell below its floor at t=%u: %d", (unsigned)t, v);
            break;
        }
    }
}

int main(void)
{
    scale8_rounding_edges();
    scale8_video_never_extinguishes_a_lit_pixel();
    lerp8by8_is_deliberately_asymmetric();
    blend8_has_exact_endpoints();
    qadd8_and_qsub8_saturate();

    sin8_is_not_a_clean_zero_to_255_sweep();
    triwave8_never_reaches_255();
    cubicwave8_and_quadwave8_landmarks();

    hsv_primaries_are_not_where_the_textbook_puts_them();
    hsv_hue_wraps_at_255();
    hsv_yellow_is_deliberately_dim();
    hsv_saturation_and_value_extremes();

    palette_tables_match_fastled();
    color_from_palette_hits_entries_on_multiples_of_16();
    color_from_palette_blends_between_entries();
    color_from_palette_index_wraps_from_15_to_0();
    color_from_palette_nowrap_avoids_the_seam();
    color_from_palette_brightness_rounding();
    a_single_colour_palette_is_flat();

    fill_rainbow_uses_saturation_240();
    fade_to_black_by_actually_reaches_black();
    rgb_blend_and_add();

    beat_generators_match_fastled();

    if (failures == 0) {
        printf("  all orbit_color tests passed (%d checks)\n", checks);
        return 0;
    }
    printf("  %d of %d check(s) failed\n", failures, checks);
    return 1;
}
