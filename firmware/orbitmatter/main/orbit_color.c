// Implementation notes live next to the thing they explain. The header carries the overview and the
// list of what was left out.
//
// Every block below names the FastLED file it came from. The reference tree is
// ~/orbit-references/fastled at d5e9f0d8 (2026-09-08). Where FastLED has several implementations of
// the same function behind `#if`s — an AVR assembly one, a C one, a `FASTLED_SCALE8_FIXED == 0`
// legacy one — the branch taken here is the one a modern 32-bit build compiles, and the choice is
// stated. Nothing here was written from memory.

#include "orbit_color.h"

// ── Waveforms ─────────────────────────────────────────────────────────────────────────────────────
// FastLED src/platforms/shared/trig8.h

/// FastLED's `b_m16_interleave`: base and slope for each of four 16-step sections of the quarter
/// wave, interleaved. Copied verbatim; the values are a fit, not a formula, so they cannot be
// re-derived.
static const uint8_t k_b_m16_interleave[] = {0, 49, 49, 41, 90, 27, 117, 10};

uint8_t orbit_sin8(uint8_t theta)
{
    uint8_t offset = theta;
    if (theta & 0x40) {
        offset = (uint8_t)(255 - offset);
    }
    offset &= 0x3F;  // 0..63

    uint8_t secoffset = offset & 0x0F;  // 0..15
    if (theta & 0x40) {
        ++secoffset;
    }

    uint8_t section = (uint8_t)(offset >> 4);  // 0..3
    uint8_t s2 = (uint8_t)(section * 2);
    uint8_t b = k_b_m16_interleave[s2];
    uint8_t m16 = k_b_m16_interleave[s2 + 1];

    uint8_t mx = (uint8_t)((m16 * secoffset) >> 4);

    // Signed on purpose: the second half of the wave is the first half negated *before* the +128
    // recentring. Doing it unsigned gives a wave that is wrong for theta >= 128.
    int8_t y = (int8_t)mx + (int8_t)b;
    if (theta & 0x80) {
        y = (int8_t)(-y);
    }

    return (uint8_t)(y + 128);
}

uint8_t orbit_cos8(uint8_t theta)
{
    return orbit_sin8((uint8_t)(theta + 64));
}

int16_t orbit_sin16(uint16_t theta)
{
    static const uint16_t base[] = {0, 6393, 12539, 18204, 23170, 27245, 30273, 32137};
    static const uint8_t slope[] = {49, 48, 44, 38, 31, 23, 14, 4};

    uint16_t offset = (uint16_t)((theta & 0x3FFF) >> 3);  // 0..2047
    if (theta & 0x4000) {
        offset = (uint16_t)(2047 - offset);
    }

    uint8_t section = (uint8_t)(offset / 256);  // 0..7
    uint16_t b = base[section];
    uint8_t m = slope[section];

    // The narrowing to uint8_t before the halving is FastLED's, and it is not redundant: it keeps the
    // multiply inside a byte on AVR. Widening it here would change the result for offsets over 255.
    uint8_t secoffset8 = (uint8_t)(offset) / 2;

    uint16_t mx = (uint16_t)(m * secoffset8);
    int16_t y = (int16_t)(mx + b);

    if (theta & 0x8000) {
        y = (int16_t)(-y);
    }

    return y;
}

// FastLED src/lib8tion.h

uint8_t orbit_ease8_in_out_quad(uint8_t i)
{
    uint8_t j = i;
    if (j & 0x80) {
        j = (uint8_t)(255 - j);
    }
    uint8_t jj = orbit_scale8(j, j);
    uint8_t jj2 = (uint8_t)(jj << 1);
    if (i & 0x80) {
        jj2 = (uint8_t)(255 - jj2);
    }
    return jj2;
}

uint8_t orbit_ease8_in_out_cubic(uint8_t i)
{
    uint8_t ii = orbit_scale8(i, i);
    uint8_t iii = orbit_scale8(ii, i);

    uint16_t r1 = (uint16_t)((3 * (uint16_t)ii) - (2 * (uint16_t)iii));

    uint8_t result = (uint8_t)r1;
    // 3x^2 - 2x^3 reaches exactly 256 at the top of the range. FastLED clamps by testing bit 8
    // rather than comparing, which is the same thing and one instruction on AVR.
    if (r1 & 0x100) {
        result = 255;
    }
    return result;
}

uint8_t orbit_quadwave8(uint8_t in)
{
    return orbit_ease8_in_out_quad(orbit_triwave8(in));
}

uint8_t orbit_cubicwave8(uint8_t in)
{
    return orbit_ease8_in_out_cubic(orbit_triwave8(in));
}

// ── Beat generators ───────────────────────────────────────────────────────────────────────────────
// FastLED src/fl/math/beat.h, with `millis()` lifted into a parameter. See the header for why the
// 32-bit overflow is kept.

uint16_t orbit_beat88(uint32_t now_ms, uint16_t bpm_88, uint32_t timebase)
{
    return (uint16_t)((((uint32_t)(now_ms - timebase)) * (uint32_t)bpm_88 * 280u) >> 16);
}

uint16_t orbit_beat16(uint32_t now_ms, uint16_t bpm, uint32_t timebase)
{
    // FastLED's convenience: a value under 256 is read as plain BPM and promoted to Q8.8. It means
    // you cannot ask for 300 BPM through this entry point — 300 would be taken as Q8.8 already, i.e.
    // about 1.17 BPM. Use orbit_beat88 for anything that fast.
    if (bpm < 256) {
        bpm = (uint16_t)(bpm << 8);
    }
    return orbit_beat88(now_ms, bpm, timebase);
}

uint8_t orbit_beat8(uint32_t now_ms, uint16_t bpm, uint32_t timebase)
{
    return (uint8_t)(orbit_beat16(now_ms, bpm, timebase) >> 8);
}

uint16_t orbit_beatsin16(uint32_t now_ms, uint16_t bpm, uint16_t lowest, uint16_t highest,
                         uint32_t timebase, uint16_t phase_offset)
{
    uint16_t beat = orbit_beat16(now_ms, bpm, timebase);
    uint16_t beatsin = (uint16_t)(orbit_sin16((uint16_t)(beat + phase_offset)) + 32768);
    uint16_t rangewidth = (uint16_t)(highest - lowest);
    uint16_t scaledbeat = orbit_scale16(beatsin, rangewidth);
    uint16_t result = (uint16_t)(lowest + scaledbeat);
    if (result > highest) {
        result = highest;
    }
    return result;
}

uint8_t orbit_beatsin8(uint32_t now_ms, uint16_t bpm, uint8_t lowest, uint8_t highest,
                       uint32_t timebase, uint8_t phase_offset)
{
    uint8_t beat = orbit_beat8(now_ms, bpm, timebase);
    uint8_t beatsin = orbit_sin8((uint8_t)(beat + phase_offset));
    uint8_t rangewidth = (uint8_t)(highest - lowest);
    uint8_t scaledbeat = orbit_scale8(beatsin, rangewidth);
    uint8_t result = (uint8_t)(lowest + scaledbeat);
    if (result > highest) {
        result = highest;
    }
    return result;
}

// ── HSV to RGB ────────────────────────────────────────────────────────────────────────────────────
// FastLED src/hsv2rgb.cpp.hpp, `hsv2rgb_rainbow`.

/// FastLED's section constants, kept under their own names so the ramps below read as they do in the
/// original.
#define K255 255
#define K171 171
#define K170 170
#define K85 85

orbit_rgb_t orbit_hsv2rgb_rainbow(orbit_hsv_t hsv)
{
    // ── How this differs from the textbook conversion, and why ────────────────────────────────────
    //
    // A textbook HSV→RGB divides the hue circle into six equal 60° sectors and ramps one channel
    // linearly across each. FastLED divides it into **eight** 32-step sections and hand-places the
    // colour at each boundary: red, orange, yellow, green, aqua, blue, purple, pink. Three
    // consequences, all of which you can see on a strip and none of which you can see in a diff:
    //
    //   1. **The primaries move.** Pure green is at hue 96 and pure blue at hue 160, not the textbook
    //      85 and 170. Only red stays at 0. Anything that computes a hue arithmetically — "the
    //      complement is hue + 128", "three evenly spaced hues are 0, 85, 170" — lands somewhere
    //      other than where the textbook says. Reproduced exactly, because a palette generated one
    //      way and rendered the other has a visible seam.
    //
    //   2. **Orange and yellow are compressed and dimmed.** Sections 1 and 2 ramp between 171 and 255
    //      rather than 0 and 255 (the `Y1` branch below). FastLED's own comment: "'pure' yellow is
    //      perceived to be 93% as bright as white", so rendering it at full 255/255/0 makes it glare
    //      and swamp its neighbours. `Y1 = 1, Y2 = 0` is FastLED's shipped default and is hardcoded
    //      here; the `Y2` strong-boost branch and the `G2`/`Gscale` green-attenuation knobs are
    //      compile-time-off in FastLED and are not ported, since carrying dead branches into a file
    //      this size would be worse than the note saying they exist.
    //
    //   3. **Saturation is not a linear mix towards white.** Below, `desat` is squared through
    //      `scale8_video` before use, so the last few steps away from full saturation barely wash
    //      out at all. FastLED changed this in 2021; the line it replaced (`satscale = sat`) is still
    //      in their source as a comment.
    //
    // The `FORCE_REFERENCE` macro and the AVR register-clobber asm in the original are pure codegen
    // hints for avr-gcc and have no meaning here, so they are gone. `scale8_LEAVING_R1_DIRTY` is
    // AVR's "skip restoring the zero register between calls" optimisation and is arithmetically
    // identical to `scale8` on this target — the `FASTLED_SCALE8_FIXED == 1` form. Confirmed against
    // src/platforms/shared/scale8.h rather than assumed.

    uint8_t hue = hsv.h;
    uint8_t sat = hsv.s;
    uint8_t val = hsv.v;

    uint8_t offset = hue & 0x1F;  // 0..31, position within the section
    uint8_t offset8 = (uint8_t)(offset << 3);

    uint8_t third = orbit_scale8(offset8, (256 / 3));  // max 85

    uint8_t r, g, b;

    if (!(hue & 0x80)) {
        if (!(hue & 0x40)) {
            if (!(hue & 0x20)) {
                // section 0: R -> O
                r = (uint8_t)(K255 - third);
                g = third;
                b = 0;
            } else {
                // section 1: O -> Y  (Y1 boost)
                r = K171;
                g = (uint8_t)(K85 + third);
                b = 0;
            }
        } else {
            if (!(hue & 0x20)) {
                // section 2: Y -> G  (Y1 boost)
                uint8_t twothirds = orbit_scale8(offset8, ((256 * 2) / 3));  // max 170
                r = (uint8_t)(K171 - twothirds);
                g = (uint8_t)(K170 + third);
                b = 0;
            } else {
                // section 3: G -> A
                r = 0;
                g = (uint8_t)(K255 - third);
                b = third;
            }
        }
    } else {
        if (!(hue & 0x40)) {
            if (!(hue & 0x20)) {
                // section 4: A -> B
                uint8_t twothirds = orbit_scale8(offset8, ((256 * 2) / 3));  // max 170
                r = 0;
                g = (uint8_t)(K171 - twothirds);
                b = (uint8_t)(K85 + twothirds);
            } else {
                // section 5: B -> P
                r = third;
                g = 0;
                b = (uint8_t)(K255 - third);
            }
        } else {
            if (!(hue & 0x20)) {
                // section 6: P -> K
                r = (uint8_t)(K85 + third);
                g = 0;
                b = (uint8_t)(K171 - third);
            } else {
                // section 7: K -> R
                r = (uint8_t)(K170 + third);
                g = 0;
                b = (uint8_t)(K85 - third);
            }
        }
    }

    if (sat != 255) {
        if (sat == 0) {
            r = 255;
            g = 255;
            b = 255;
        } else {
            uint8_t desat = (uint8_t)(255 - sat);
            desat = orbit_scale8_video(desat, desat);

            uint8_t satscale = (uint8_t)(255 - desat);

            r = orbit_scale8(r, satscale);
            g = orbit_scale8(g, satscale);
            b = orbit_scale8(b, satscale);

            // Adding the floor after scaling is what pulls the colour towards white rather than
            // towards grey. It cannot overflow: satscale + desat == 255, so the sum is at most 255.
            uint8_t brightness_floor = desat;
            r = (uint8_t)(r + brightness_floor);
            g = (uint8_t)(g + brightness_floor);
            b = (uint8_t)(b + brightness_floor);
        }
    }

    if (val != 255) {
        // Squared, like saturation, and for the same reason — plus `scale8_video` here is what stops
        // a low but non-zero value from snapping straight to black.
        val = orbit_scale8_video(val, val);
        if (val == 0) {
            r = 0;
            g = 0;
            b = 0;
        } else {
            r = orbit_scale8(r, val);
            g = orbit_scale8(g, val);
            b = orbit_scale8(b, val);
        }
    }

    return orbit_rgb_make(r, g, b);
}

// ── Pixel operations ──────────────────────────────────────────────────────────────────────────────
// FastLED src/platforms/scale8.h (nscale8x3, nscale8x3_video), src/crgb.cpp.hpp,
// src/fl/gfx/fill.cpp.hpp, src/fl/gfx/colorutils.cpp.hpp.

orbit_rgb_t orbit_rgb_nscale8(orbit_rgb_t c, uint8_t scale)
{
    uint16_t scale_fixed = (uint16_t)(scale + 1);
    c.r = (uint8_t)(((uint16_t)c.r * scale_fixed) >> 8);
    c.g = (uint8_t)(((uint16_t)c.g * scale_fixed) >> 8);
    c.b = (uint8_t)(((uint16_t)c.b * scale_fixed) >> 8);
    return c;
}

orbit_rgb_t orbit_rgb_nscale8_video(orbit_rgb_t c, uint8_t scale)
{
    uint8_t nonzeroscale = (scale != 0) ? 1 : 0;
    c.r = (c.r == 0) ? 0 : (uint8_t)((((int)c.r * (int)scale) >> 8) + nonzeroscale);
    c.g = (c.g == 0) ? 0 : (uint8_t)((((int)c.g * (int)scale) >> 8) + nonzeroscale);
    c.b = (c.b == 0) ? 0 : (uint8_t)((((int)c.b * (int)scale) >> 8) + nonzeroscale);
    return c;
}

orbit_rgb_t orbit_rgb_add(orbit_rgb_t a, orbit_rgb_t b)
{
    return orbit_rgb_make(orbit_qadd8(a.r, b.r), orbit_qadd8(a.g, b.g), orbit_qadd8(a.b, b.b));
}

orbit_rgb_t orbit_rgb_blend(orbit_rgb_t p1, orbit_rgb_t p2, uint8_t amount_of_p2)
{
    // FastLED's `nblend` short-circuits both endpoints before touching blend8. Kept, because it is
    // the only thing that makes `blend(a, b, 255) == b` exactly for every input.
    if (amount_of_p2 == 0) {
        return p1;
    }
    if (amount_of_p2 == 255) {
        return p2;
    }
    return orbit_rgb_make(orbit_blend8(p1.r, p2.r, amount_of_p2),
                          orbit_blend8(p1.g, p2.g, amount_of_p2),
                          orbit_blend8(p1.b, p2.b, amount_of_p2));
}

orbit_rgb_t orbit_rgb_lerp8(orbit_rgb_t a, orbit_rgb_t b, uint8_t amount_of_b)
{
    return orbit_rgb_make(orbit_lerp8by8(a.r, b.r, amount_of_b),
                          orbit_lerp8by8(a.g, b.g, amount_of_b),
                          orbit_lerp8by8(a.b, b.b, amount_of_b));
}

void orbit_fill_solid(orbit_rgb_t *leds, uint16_t count, orbit_rgb_t color)
{
    for (uint16_t i = 0; i < count; i++) {
        leds[i] = color;
    }
}

void orbit_fill_rainbow(orbit_rgb_t *leds, uint16_t count, uint8_t initial_hue, uint8_t delta_hue)
{
    orbit_hsv_t hsv = orbit_hsv_make(initial_hue, 240, 255);
    for (uint16_t i = 0; i < count; i++) {
        leds[i] = orbit_hsv2rgb_rainbow(hsv);
        hsv.h = (uint8_t)(hsv.h + delta_hue);  // wraps, which is the point
    }
}

void orbit_fade_to_black_by(orbit_rgb_t *leds, uint16_t count, uint8_t fade_by)
{
    uint8_t scale = (uint8_t)(255 - fade_by);
    for (uint16_t i = 0; i < count; i++) {
        leds[i] = orbit_rgb_nscale8(leds[i], scale);
    }
}

// ── Palettes ──────────────────────────────────────────────────────────────────────────────────────
// FastLED src/colorpalettes.cpp.hpp, with the CRGB named-colour constants resolved from
// src/fl/gfx/crgb.h (they are the HTML/X11 names, e.g. DarkBlue == 0x00008B).
//
// The hex literals are kept in the source next to each entry so this table can be diffed against
// FastLED's by eye. Where FastLED wrote a colour name, the name is in the trailing comment.

/// Split a 0xRRGGBB literal into the three bytes of an `orbit_rgb_t` initialiser. Only useful in a
/// static initialiser, which is the only place it is used.
#define RGB8(hex)                                                                             \
    {                                                                                         \
        (uint8_t)(((hex) >> 16) & 0xFF), (uint8_t)(((hex) >> 8) & 0xFF), (uint8_t)((hex)&0xFF) \
    }

const orbit_palette16_t ORBIT_PALETTE_RAINBOW = {{
    RGB8(0xFF0000), RGB8(0xD52A00), RGB8(0xAB5500), RGB8(0xAB7F00),
    RGB8(0xABAB00), RGB8(0x56D500), RGB8(0x00FF00), RGB8(0x00D52A),
    RGB8(0x00AB55), RGB8(0x0056AA), RGB8(0x0000FF), RGB8(0x2A00D5),
    RGB8(0x5500AB), RGB8(0x7F0081), RGB8(0xAB0055), RGB8(0xD5002B),
}};

/// Rainbow with every other entry black. Note that with `ORBIT_LINEARBLEND` this does not give hard
/// stripes — it gives eight ramps to black and back, which is what makes it read as "bands" rather
/// than as a broken rainbow.
const orbit_palette16_t ORBIT_PALETTE_RAINBOW_STRIPE = {{
    RGB8(0xFF0000), RGB8(0x000000), RGB8(0xAB5500), RGB8(0x000000),
    RGB8(0xABAB00), RGB8(0x000000), RGB8(0x00FF00), RGB8(0x000000),
    RGB8(0x00AB55), RGB8(0x000000), RGB8(0x0000FF), RGB8(0x000000),
    RGB8(0x5500AB), RGB8(0x000000), RGB8(0xAB0055), RGB8(0x000000),
}};

/// FastLED's own description: "everything but the greens, which tend to make people's skin look
/// unhealthy. This palette is good for lighting at a club or party, where it'll be shining on
/// people." Which is exactly the case behind a monitor, and is why it is the default party choice.
const orbit_palette16_t ORBIT_PALETTE_PARTY = {{
    RGB8(0x5500AB), RGB8(0x84007C), RGB8(0xB5004B), RGB8(0xE5001B),
    RGB8(0xE81700), RGB8(0xB84700), RGB8(0xAB7700), RGB8(0xABAB00),
    RGB8(0xAB5500), RGB8(0xDD2200), RGB8(0xF2000E), RGB8(0xC2003E),
    RGB8(0x8F0071), RGB8(0x5F00A1), RGB8(0x2F00D0), RGB8(0x0007F9),
}};

const orbit_palette16_t ORBIT_PALETTE_CLOUD = {{
    RGB8(0x0000FF),  // Blue
    RGB8(0x00008B),  // DarkBlue
    RGB8(0x00008B),  // DarkBlue
    RGB8(0x00008B),  // DarkBlue
    RGB8(0x00008B),  // DarkBlue
    RGB8(0x00008B),  // DarkBlue
    RGB8(0x00008B),  // DarkBlue
    RGB8(0x00008B),  // DarkBlue
    RGB8(0x0000FF),  // Blue
    RGB8(0x00008B),  // DarkBlue
    RGB8(0x87CEEB),  // SkyBlue
    RGB8(0x87CEEB),  // SkyBlue
    RGB8(0xADD8E6),  // LightBlue
    RGB8(0xFFFFFF),  // White
    RGB8(0xADD8E6),  // LightBlue
    RGB8(0x87CEEB),  // SkyBlue
}};

const orbit_palette16_t ORBIT_PALETTE_LAVA = {{
    RGB8(0x000000),  // Black
    RGB8(0x800000),  // Maroon
    RGB8(0x000000),  // Black
    RGB8(0x800000),  // Maroon
    RGB8(0x8B0000),  // DarkRed
    RGB8(0x8B0000),  // DarkRed
    RGB8(0x800000),  // Maroon
    RGB8(0x8B0000),  // DarkRed
    RGB8(0x8B0000),  // DarkRed
    RGB8(0x8B0000),  // DarkRed
    RGB8(0xFF0000),  // Red
    RGB8(0xFFA500),  // Orange
    RGB8(0xFFFFFF),  // White
    RGB8(0xFFA500),  // Orange
    RGB8(0xFF0000),  // Red
    RGB8(0x8B0000),  // DarkRed
}};

const orbit_palette16_t ORBIT_PALETTE_OCEAN = {{
    RGB8(0x191970),  // MidnightBlue
    RGB8(0x00008B),  // DarkBlue
    RGB8(0x191970),  // MidnightBlue
    RGB8(0x000080),  // Navy
    RGB8(0x00008B),  // DarkBlue
    RGB8(0x0000CD),  // MediumBlue
    RGB8(0x2E8B57),  // SeaGreen
    RGB8(0x008080),  // Teal
    RGB8(0x5F9EA0),  // CadetBlue
    RGB8(0x0000FF),  // Blue
    RGB8(0x008B8B),  // DarkCyan
    RGB8(0x6495ED),  // CornflowerBlue
    RGB8(0x7FFFD4),  // Aquamarine
    RGB8(0x2E8B57),  // SeaGreen
    RGB8(0x00FFFF),  // Aqua
    RGB8(0x87CEFA),  // LightSkyBlue
}};

const orbit_palette16_t ORBIT_PALETTE_FOREST = {{
    RGB8(0x006400),  // DarkGreen
    RGB8(0x006400),  // DarkGreen
    RGB8(0x556B2F),  // DarkOliveGreen
    RGB8(0x006400),  // DarkGreen
    RGB8(0x008000),  // Green
    RGB8(0x228B22),  // ForestGreen
    RGB8(0x6B8E23),  // OliveDrab
    RGB8(0x008000),  // Green
    RGB8(0x2E8B57),  // SeaGreen
    RGB8(0x66CDAA),  // MediumAquamarine
    RGB8(0x32CD32),  // LimeGreen
    RGB8(0x9ACD32),  // YellowGreen
    RGB8(0x90EE90),  // LightGreen
    RGB8(0x7CFC00),  // LawnGreen
    RGB8(0x66CDAA),  // MediumAquamarine
    RGB8(0x228B22),  // ForestGreen
}};

const orbit_palette16_t ORBIT_PALETTE_HEAT = {{
    RGB8(0x000000), RGB8(0x330000), RGB8(0x660000), RGB8(0x990000),
    RGB8(0xCC0000), RGB8(0xFF0000), RGB8(0xFF3300), RGB8(0xFF6600),
    RGB8(0xFF9900), RGB8(0xFFCC00), RGB8(0xFFFF00), RGB8(0xFFFF33),
    RGB8(0xFFFF66), RGB8(0xFFFF99), RGB8(0xFFFFCC), RGB8(0xFFFFFF),
}};

#undef RGB8

orbit_palette16_t orbit_palette_from_rgb(orbit_rgb_t color)
{
    orbit_palette16_t pal;
    for (int i = 0; i < 16; i++) {
        pal.entries[i] = color;
    }
    return pal;
}

orbit_palette16_t orbit_palette_from_hsv(orbit_hsv_t color)
{
    return orbit_palette_from_rgb(orbit_hsv2rgb_rainbow(color));
}

// FastLED src/fl/gfx/colorutils.cpp.hpp, `ColorFromPalette(const CRGBPalette16&, ...)`.

orbit_rgb_t orbit_color_from_palette(const orbit_palette16_t *pal, uint8_t index, uint8_t brightness,
                                     orbit_blend_t blend_type)
{
    if (blend_type == ORBIT_LINEARBLEND_NOWRAP) {
        // Squash 0..255 into 0..239 so the low nibble never has an entry-15-to-entry-0 blend to do.
        index = orbit_map8(index, 0, 239);
    }

    uint8_t hi4 = (uint8_t)(index >> 4);
    uint8_t lo4 = index & 0x0F;

    const orbit_rgb_t *entry = &pal->entries[hi4];

    bool blend = (lo4 != 0) && (blend_type != ORBIT_NOBLEND);

    uint8_t red1 = entry->r;
    uint8_t green1 = entry->g;
    uint8_t blue1 = entry->b;

    if (blend) {
        // The wrap. Entry 15 blends back to entry 0, which is why a palette with unrelated first and
        // last entries has a visible seam in the top sixteenth of its range. `LINEARBLEND_NOWRAP`
        // exists precisely to avoid it.
        const orbit_rgb_t *next = (hi4 == 15) ? &pal->entries[0] : (entry + 1);

        // lo4 is 1..15, so f2 is 16..240 and never reaches 255: the blend can get very close to the
        // next entry but only *arrives* at it when the index reaches the next multiple of 16 and
        // takes the no-blend path above. That is why entries land exactly on multiples of 16.
        uint8_t f2 = (uint8_t)(lo4 << 4);
        uint8_t f1 = (uint8_t)(255 - f2);

        red1 = (uint8_t)(orbit_scale8(red1, f1) + orbit_scale8(next->r, f2));
        green1 = (uint8_t)(orbit_scale8(green1, f1) + orbit_scale8(next->g, f2));
        blue1 = (uint8_t)(orbit_scale8(blue1, f1) + orbit_scale8(next->b, f2));
    }

    if (brightness != 255) {
        if (brightness) {
            // FastLED's comment is "adjust for rounding". brightness is 1..254 here, so the ++ cannot
            // overflow. It is also why brightness 128 gives 129/255 of the channel, not 128 — an
            // off-by-one that only matters if a test compares against a hand-computed scale8.
            ++brightness;
            if (red1) {
                red1 = orbit_scale8(red1, brightness);
            }
            if (green1) {
                green1 = orbit_scale8(green1, brightness);
            }
            if (blue1) {
                blue1 = orbit_scale8(blue1, brightness);
            }
        } else {
            red1 = 0;
            green1 = 0;
            blue1 = 0;
        }
    }

    return orbit_rgb_make(red1, green1, blue1);
}
