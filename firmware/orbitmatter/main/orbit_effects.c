#include "orbit_effects.h"

#include <stddef.h>

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Effect and palette names
//
// Transcribed from `firmware/orbitnode/ORBITNODE_v0.1/effects.h`, ids, gaps, "RSVD" spelling and all.
// Every id `daemon/src/integration/light.rs`'s `WLED_EFFECTS` table can ask for is present; if that
// table grows, this one must too, or `orbitctl light effect <name>` starts returning a 400 from /win.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

const orbit_fx_entry_t ORBIT_FX[] = {
    { 0, "Solid" },
    { 1, "Blink" },
    { 2, "Breathe" },
    { 3, "Wipe" },
    { 8, "Colorloop" },
    { 9, "Rainbow" },
    { 10, "Scan" },
    { 12, "Fade" },
    { 13, "Theater" },
    { 15, "Running" },
    { 16, "Saw" },
    { 17, "Twinkle" },
    { 18, "Dissolve" },
    { 20, "Sparkle" },
    { 23, "Strobe" },
    { 25, "Android" },
    { 28, "Chase" },
    { 30, "Colorful" },
    { 42, "Fireworks" },
    { 43, "Rain" },
    { 45, "Fire Flicker" },
    { 46, "Gradient" },
    { 47, "Loading" },
    { 48, "Police" },
    { 68, "BPM" },
    { 70, "Noise" },
    { 88, "Candle" },
    { ORBIT_FX_ROOM_LEVEL, "Orbit Room Level" },
    { ORBIT_FX_ROOM_BANDS, "Orbit Room Bands" },
    { ORBIT_FX_SUNRISE, "Orbit Sunrise" },
};
const uint8_t ORBIT_FX_COUNT = (uint8_t)(sizeof(ORBIT_FX) / sizeof(ORBIT_FX[0]));

const char *const ORBIT_PALETTES[] = {
    "Default",        // 0
    "Random Cycle",   // 1
    "Primary Color",  // 2
    "RSVD",           // 3
    "RSVD",           // 4
    "RSVD",           // 5
    "Party",          // 6
    "Cloud",          // 7
    "Lava",           // 8
    "Ocean",          // 9
    "Forest",         // 10
    "Rainbow",        // 11
    "Rainbow Bands",  // 12
};
const uint8_t ORBIT_PALETTE_COUNT = (uint8_t)(sizeof(ORBIT_PALETTES) / sizeof(ORBIT_PALETTES[0]));

const char *orbit_fx_name(uint8_t id)
{
    for (uint8_t i = 0; i < ORBIT_FX_COUNT; i++) {
        if (ORBIT_FX[i].id == id) return ORBIT_FX[i].name;
    }
    return "RSVD";
}

bool orbit_fx_exists(uint8_t id)
{
    for (uint8_t i = 0; i < ORBIT_FX_COUNT; i++) {
        if (ORBIT_FX[i].id == id) return true;
    }
    return false;
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// FastLED's LCG
//
// From `src/fl/math/random8.h` and `src/lib8tion.cpp.hpp` (FastLED d5e9f0d8), with `rand16seed`
// turned from a file-scope global into an in/out parameter — see `orbit_effects_ctx_t`. The
// constants, the sequence and the high-byte-plus-low-byte mixing in `random8` are FastLED's; the
// mixing in particular is not cosmetic, it is what stops consecutive `random8()` values from marching
// upwards in a visible pattern along a strip.
//
// FastLED's own seed is 1337 (`#define RAND16_SEED 1337`). It is reproduced so a freshly-booted node
// draws the same sparkle sequence it drew on the ESP8266 — not because anyone could tell, but because
// a difference here would be one more thing to rule out when a strip looks wrong.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

#define ORBIT_RAND16_SEED 1337
#define ORBIT_RAND16_2053 ((uint16_t)2053)
#define ORBIT_RAND16_13849 ((uint16_t)13849)

uint16_t orbit_random16(uint16_t *seed)
{
    if (seed == NULL) return 0;
    *seed = (uint16_t)((uint16_t)(*seed * ORBIT_RAND16_2053) + ORBIT_RAND16_13849);
    return *seed;
}

uint8_t orbit_random8(uint16_t *seed)
{
    uint16_t s = orbit_random16(seed);
    // The sum of the high and low bytes, wrapping. FastLED's comment: "for better mixing and
    // non-sequential correlation".
    return (uint8_t)((uint8_t)(s & 0xFF) + (uint8_t)(s >> 8));
}

uint8_t orbit_random8_below(uint16_t *seed, uint8_t lim)
{
    uint8_t r = orbit_random8(seed);
    return (uint8_t)(((uint16_t)r * (uint16_t)lim) >> 8);
}

uint8_t orbit_random8_between(uint16_t *seed, uint8_t min, uint8_t lim)
{
    uint8_t delta = (uint8_t)(lim - min);
    return (uint8_t)(orbit_random8_below(seed, delta) + min);
}

uint16_t orbit_random16_below(uint16_t *seed, uint16_t lim)
{
    uint16_t r = orbit_random16(seed);
    return (uint16_t)(((uint32_t)lim * (uint32_t)r) >> 16);
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Perlin noise
//
// FastLED `src/noise.cpp.hpp`, the 2-D 8-bit path, at d5e9f0d8. Taking the default configuration in
// `src/fastled_config.h`: `FASTLED_NOISE_FIXED 1` (so the easing is `ease8InOutQuad`, which
// `orbit_color.h` already has and has already been checked against FastLED) and
// `FASTLED_NOISE_ALLOW_AVERAGE_TO_OVERFLOW 0`.
//
// The permutation table is Ken Perlin's, copied byte for byte out of FastLED rather than regenerated.
// A single wrong entry is one bright pixel that moves — a "loose connector" for a week. Note it has
// **257** entries: the 257th is a repeat of the first, and it is load-bearing, because the lookups
// below index `p[X + 1]` with `X` an unsigned byte and so can reach 256.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

static const uint8_t ORBIT_NOISE_P[257] = {
    151, 160, 137, 91,  90,  15,  131, 13,  201, 95,  96,  53,  194, 233, 7,   225,
    140, 36,  103, 30,  69,  142, 8,   99,  37,  240, 21,  10,  23,  190, 6,   148,
    247, 120, 234, 75,  0,   26,  197, 62,  94,  252, 219, 203, 117, 35,  11,  32,
    57,  177, 33,  88,  237, 149, 56,  87,  174, 20,  125, 136, 171, 168, 68,  175,
    74,  165, 71,  134, 139, 48,  27,  166, 77,  146, 158, 231, 83,  111, 229, 122,
    60,  211, 133, 230, 220, 105, 92,  41,  55,  46,  245, 40,  244, 102, 143, 54,
    65,  25,  63,  161, 1,   216, 80,  73,  209, 76,  132, 187, 208, 89,  18,  169,
    200, 196, 135, 130, 116, 188, 159, 86,  164, 100, 109, 198, 173, 186, 3,   64,
    52,  217, 226, 250, 124, 123, 5,   202, 38,  147, 118, 126, 255, 82,  85,  212,
    207, 206, 59,  227, 47,  16,  58,  17,  182, 189, 28,  42,  223, 183, 170, 213,
    119, 248, 152, 2,   44,  154, 163, 70,  221, 153, 101, 155, 167, 43,  172, 9,
    129, 22,  39,  253, 19,  98,  108, 110, 79,  113, 224, 232, 178, 185, 112, 104,
    218, 246, 97,  228, 251, 34,  242, 193, 238, 210, 144, 12,  191, 179, 162, 241,
    81,  51,  145, 235, 249, 14,  239, 107, 49,  192, 214, 31,  181, 199, 106, 157,
    184, 84,  204, 176, 115, 121, 50,  45,  127, 4,   150, 254, 138, 236, 205, 93,
    222, 114, 67,  29,  24,  72,  243, 141, 128, 195, 78,  66,  215, 61,  156, 180,
    151
};

#define NOISE_P(i) (ORBIT_NOISE_P[(i)])

/// FastLED's `avg7`, the C implementation from `src/platforms/shared/math8.h`. Shifting a negative
/// value right is implementation-defined in C and arithmetic on every compiler this will ever meet;
/// FastLED relies on that too, and the AVR variant it replaces is literally `asr`.
static int8_t orbit_avg7(int8_t i, int8_t j)
{
    return (int8_t)((i >> 1) + (j >> 1) + (i & 0x1));
}

/// FastLED's 2-D `grad8`. The low three bits of the hash pick one of eight gradient directions; the
/// higher bits are deliberately not masked off because the tests below are already bitwise.
static int8_t orbit_grad8_2d(uint8_t hash, int8_t x, int8_t y)
{
    int8_t u, v;
    if (hash & 4) {
        u = y;
        v = x;
    } else {
        u = x;
        v = y;
    }
    // Negating -128 wraps back to -128. That is what FastLED does on every compiler it supports, and
    // the case is reachable (`xx - N` produces -128 when the fractional part of the coordinate is 0),
    // so it is reproduced rather than guarded.
    if (hash & 1) u = (int8_t)(-(int)u);
    if (hash & 2) v = (int8_t)(-(int)v);

    return orbit_avg7(u, v);
}

/// FastLED's `lerp7by8`. Asymmetric in the same way `orbit_lerp8by8` is, and for the same reason.
static int8_t orbit_lerp7by8(int8_t a, int8_t b, uint8_t frac)
{
    if (b > a) {
        uint8_t delta = (uint8_t)(b - a);
        return (int8_t)(a + orbit_scale8(delta, frac));
    }
    uint8_t delta = (uint8_t)(a - b);
    return (int8_t)(a - orbit_scale8(delta, frac));
}

int8_t orbit_inoise8_raw(uint16_t x, uint16_t y)
{
    // The unit square containing the point.
    uint8_t X = (uint8_t)(x >> 8);
    uint8_t Y = (uint8_t)(y >> 8);

    // Hashed corner coordinates. `X + 1` and `A + 1` are computed in `int` and can reach 256, which
    // is exactly why the table has a 257th entry.
    uint8_t A = (uint8_t)(NOISE_P(X) + Y);
    uint8_t AA = NOISE_P(A);
    uint8_t AB = NOISE_P(A + 1);
    uint8_t B = (uint8_t)(NOISE_P(X + 1) + Y);
    uint8_t BA = NOISE_P(B);
    uint8_t BB = NOISE_P(B + 1);

    // Position within the square, and a signed copy of it for the gradient function.
    uint8_t u = (uint8_t)x;
    uint8_t v = (uint8_t)y;
    int8_t xx = (int8_t)(((uint8_t)x >> 1) & 0x7F);
    int8_t yy = (int8_t)(((uint8_t)y >> 1) & 0x7F);
    const int N = 0x80;

    u = orbit_ease8_in_out_quad(u);
    v = orbit_ease8_in_out_quad(v);

    int8_t x1 = orbit_lerp7by8(orbit_grad8_2d(NOISE_P(AA), xx, yy),
                               orbit_grad8_2d(NOISE_P(BA), (int8_t)(xx - N), yy), u);
    int8_t x2 = orbit_lerp7by8(orbit_grad8_2d(NOISE_P(AB), xx, (int8_t)(yy - N)),
                               orbit_grad8_2d(NOISE_P(BB), (int8_t)(xx - N), (int8_t)(yy - N)), u);

    return orbit_lerp7by8(x1, x2, v);
}

uint8_t orbit_inoise8(uint16_t x, uint16_t y)
{
    // FastLED does this arithmetic in an `int8_t`, where `+64` on a raw value of exactly +64 overflows
    // to -128 and is then read as the byte 128. Doing it in `int` and narrowing gives the identical
    // byte for every input without the signed overflow, which is why it is written this way.
    int n = (int)orbit_inoise8_raw(x, y) + 64;  // 0..128
    uint8_t un = (uint8_t)n;
    return orbit_qadd8(un, un);  // 0..255
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Palettes
// ──────────────────────────────────────────────────────────────────────────────────────────────────

orbit_palette16_t orbit_effects_palette(const orbit_node_state_t *state, uint32_t now_ms)
{
    // "Default" maps to the rainbow rather than to the primary colour, because a palette-driven effect
    // rendered in one colour looks broken rather than tasteful, and a user who wants one colour has
    // "Primary Color" one entry away.
    if (state == NULL) return ORBIT_PALETTE_RAINBOW;

    switch (state->pal) {
        case 1: {
            // Random Cycle: a slowly drifting single hue. Recomputed from the clock rather than
            // stored, so it needs no state and cannot get out of step after a reboot.
            uint8_t h = (uint8_t)((now_ms / 200) & 0xFF);
            return orbit_palette_from_hsv(orbit_hsv_make(h, 255, 255));
        }
        case 2: return orbit_palette_from_rgb(state->col);
        case 6: return ORBIT_PALETTE_PARTY;
        case 7: return ORBIT_PALETTE_CLOUD;
        case 8: return ORBIT_PALETTE_LAVA;
        case 9: return ORBIT_PALETTE_OCEAN;
        case 10: return ORBIT_PALETTE_FOREST;
        case 12: return ORBIT_PALETTE_RAINBOW_STRIPE;
        case 0:
        case 11:
        default: return ORBIT_PALETTE_RAINBOW;
    }
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Frame access
//
// The frame is `count * 3` bytes in RGB order. These are the only things that touch it, so "no effect
// writes past `count`" is a property of the dispatch bounds plus these five functions rather than of
// twenty-seven separate loops.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

typedef struct {
    uint8_t *f;
    uint16_t n;
    const orbit_node_state_t *st;
    orbit_effects_ctx_t *ctx;
    uint32_t now;
    /// Resolved once per frame rather than per effect call. The original called `currentPalette()`
    /// inside `fxTwinkle` and `fxFireworks` on every spark, which built sixteen entries to read one.
    orbit_palette16_t pal;
} fx_t;

static orbit_rgb_t px_get(const uint8_t *f, uint16_t i)
{
    return orbit_rgb_make(f[i * 3 + 0], f[i * 3 + 1], f[i * 3 + 2]);
}

static void px_set(uint8_t *f, uint16_t i, orbit_rgb_t c)
{
    f[i * 3 + 0] = c.r;
    f[i * 3 + 1] = c.g;
    f[i * 3 + 2] = c.b;
}

static void px_add(uint8_t *f, uint16_t i, orbit_rgb_t c)
{
    px_set(f, i, orbit_rgb_add(px_get(f, i), c));
}

static void fx_fill(fx_t *x, orbit_rgb_t c)
{
    for (uint16_t i = 0; i < x->n; i++) px_set(x->f, i, c);
}

/// `fadeToBlackBy`, over the byte frame. The **non-video** scale, deliberately: repeated fades have to
/// actually reach black or every tail on the strip settles at 1/255 and never goes out.
static void fx_fade_to_black_by(fx_t *x, uint8_t fade_by)
{
    uint8_t scale = (uint8_t)(255 - fade_by);
    for (uint16_t i = 0; i < x->n; i++) px_set(x->f, i, orbit_rgb_nscale8(px_get(x->f, i), scale));
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Timing
//
// `sx` (speed) becomes a phase increment per millisecond rather than a frame counter, so an effect
// runs at the same visual speed whether the render loop is keeping up or being squeezed by an HTTP
// request. Tying animation to frames is how a strip visibly stutters when something else on the core
// gets busy — and on this core, something else always will.
//
// The truncation to 16 bits is deliberate and is the animation's wrap. `sx == 0` gives `rate == 1`
// rather than a stopped effect, which is what stops the speed slider at zero from looking like a
// crash.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

static uint16_t fx_phase(const fx_t *x, uint8_t speed_scale)
{
    uint32_t rate = 1 + (uint32_t)x->st->sx * speed_scale / 32;
    return (uint16_t)((x->now * rate) / 64);
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Effects
//
// Each writes the whole of the frame, except the five that deliberately fade what is already there.
// None of them touch brightness — see the note in the header.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

static void fx_solid(fx_t *x)
{
    fx_fill(x, x->st->col);
}

static void fx_blink(fx_t *x)
{
    bool lit = (fx_phase(x, 4) & 0x80) != 0;
    fx_fill(x, lit ? x->st->col : x->st->col2);
}

static void fx_strobe(fx_t *x)
{
    // Same idea as Blink but a short duty cycle, which is what makes it read as a strobe.
    bool lit = (fx_phase(x, 8) & 0xF0) == 0;
    fx_fill(x, lit ? x->st->col : orbit_rgb_make(0, 0, 0));
}

static void fx_breathe(fx_t *x)
{
    // cubicwave8 rather than sin8: the eye's response is closer to a cube law, so a sine breathe
    // visibly lingers at the bright end and snaps through the dark end.
    uint8_t v = orbit_cubicwave8((uint8_t)(fx_phase(x, 2) >> 1));
    fx_fill(x, orbit_rgb_nscale8_video(x->st->col, (uint8_t)(orbit_scale8(v, 245) + 10)));
}

static void fx_crossfade(fx_t *x)
{
    uint8_t v = orbit_triwave8((uint8_t)(fx_phase(x, 2) >> 1));
    fx_fill(x, orbit_rgb_blend(x->st->col2, x->st->col, v));
}

static void fx_wipe(fx_t *x, bool loading)
{
    uint16_t p = fx_phase(x, 3);
    uint16_t pos = (uint16_t)(((uint32_t)(p & 0x1FF) * x->n) / 0x200);
    bool second = (p & 0x200) != 0;
    for (uint16_t i = 0; i < x->n; i++) {
        bool front = i <= pos;
        // "Loading" only ever fills; "Wipe" alternates fill and unfill, which is what distinguishes
        // them in WLED.
        if (loading) {
            px_set(x->f, i, front ? x->st->col : x->st->col2);
        } else {
            px_set(x->f, i, (front != second) ? x->st->col : x->st->col2);
        }
    }
}

static void fx_rainbow(fx_t *x, bool spread)
{
    uint8_t start = (uint8_t)(fx_phase(x, 2) & 0xFF);
    // `spread == false` is WLED's "Colorloop": the whole strip is one colour, cycling. With spread it
    // is the rainbow laid along the strip. Same generator, and keeping them together makes the
    // difference obvious.
    if (!spread) {
        fx_fill(x, orbit_hsv2rgb_rainbow(orbit_hsv_make(start, 255, 255)));
        return;
    }
    uint8_t delta = (uint8_t)(255 / x->n);
    if (delta == 0) delta = 1;
    // `orbit_fill_rainbow` wants `orbit_rgb_t *`; the frame is bytes. Inlined rather than cast,
    // because a cast here would be the only aliasing question in the module. Saturation 240 is
    // FastLED's, not a typo — see `orbit_color.h`.
    orbit_hsv_t hsv = orbit_hsv_make(start, 240, 255);
    for (uint16_t i = 0; i < x->n; i++) {
        px_set(x->f, i, orbit_hsv2rgb_rainbow(hsv));
        hsv.h = (uint8_t)(hsv.h + delta);
    }
}

static void fx_colorful(fx_t *x)
{
    uint8_t start = (uint8_t)(fx_phase(x, 2) & 0xFF);
    for (uint16_t i = 0; i < x->n; i++) {
        // The palette index wraps on purpose: it is a position on a colour wheel, so wrapping is the
        // wheel closing rather than an overflow.
        uint8_t index = (uint8_t)(start + (uint8_t)(i * 6));
        px_set(x->f, i, orbit_color_from_palette(&x->pal, index, 255, ORBIT_LINEARBLEND));
    }
}

static void fx_scan(fx_t *x, bool dual)
{
    fx_fill(x, x->st->col2);

    // Width in 32-bit and then clamped, not narrowed. `ix * count / 1024` is at most a quarter of the
    // strip, so on 99 LEDs this can never exceed 255 and the original's `uint8_t` was safe — but it
    // was safe by arithmetic that depends on LED_COUNT, and this function no longer knows LED_COUNT.
    uint32_t width32 = 1u + ((uint32_t)x->st->ix * x->n) / 1024u;
    if (width32 > x->n) width32 = x->n;
    uint16_t width = (uint16_t)width32;

    uint16_t span = (uint16_t)(x->n - width);
    uint16_t pos = (uint16_t)(((uint32_t)orbit_triwave8((uint8_t)(fx_phase(x, 4) >> 1)) * span) / 255u);

    for (uint16_t w = 0; w < width; w++) px_set(x->f, (uint16_t)(pos + w), x->st->col);

    // "Android" in WLED is a two-headed scan; sharing the code keeps them consistent.
    if (dual) {
        uint16_t mirror = (uint16_t)(x->n - 1u - pos);
        for (uint16_t w = 0; w < width && mirror >= w; w++) {
            px_set(x->f, (uint16_t)(mirror - w), x->st->col);
        }
    }
}

static void fx_running(fx_t *x, uint8_t stride, bool fade_tail)
{
    if (stride == 0) stride = 1;  // never reachable from the dispatch; a divide by zero if it were
    uint16_t p = (uint16_t)(fx_phase(x, 4) >> 3);
    for (uint16_t i = 0; i < x->n; i++) {
        uint8_t m = (uint8_t)((i + p) % stride);
        if (m == 0) {
            px_set(x->f, i, x->st->col);
        } else if (fade_tail) {
            px_set(x->f, i,
                   orbit_rgb_blend(x->st->col, x->st->col2, (uint8_t)(255 - (255 / stride) * m)));
        } else {
            px_set(x->f, i, x->st->col2);
        }
    }
}

static void fx_saw(fx_t *x)
{
    uint8_t start = (uint8_t)(fx_phase(x, 4) & 0xFF);
    for (uint16_t i = 0; i < x->n; i++) {
        uint8_t v = (uint8_t)(start + ((uint32_t)i * 256u) / x->n);
        px_set(x->f, i, orbit_rgb_nscale8_video(x->st->col, v));
    }
}

static void fx_gradient(fx_t *x)
{
    // A one-pixel strip is not a gradient, and the original's `(count - 1)` divisor is a division by
    // zero there. Nothing on this hardware has a one-pixel strip; this module has tests that do.
    if (x->n < 2) {
        fx_fill(x, x->st->col);
        return;
    }
    for (uint16_t i = 0; i < x->n; i++) {
        uint8_t amount = (uint8_t)(((uint32_t)i * 255u) / (uint32_t)(x->n - 1u));
        px_set(x->f, i, orbit_rgb_blend(x->st->col, x->st->col2, amount));
    }
}

static void fx_police(fx_t *x)
{
    // Fixed red/blue rather than palette-driven: the point of this effect is that it is recognisable,
    // so honouring the palette would defeat it.
    const orbit_rgb_t red = { 255, 0, 0 };
    const orbit_rgb_t blue = { 0, 0, 255 };
    uint16_t p = (uint16_t)(fx_phase(x, 5) >> 4);
    uint16_t block = (uint16_t)(x->n / 4u + 1u);
    for (uint16_t i = 0; i < x->n; i++) {
        px_set(x->f, i, (((i + p) / block) & 1u) ? red : blue);
    }
}

static void fx_theater(fx_t *x)
{
    uint16_t p = (uint16_t)(fx_phase(x, 3) >> 5);
    for (uint16_t i = 0; i < x->n; i++) {
        px_set(x->f, i, ((i + p) % 3u == 0u) ? x->st->col : x->st->col2);
    }
}

static void fx_chase(fx_t *x)
{
    fx_fade_to_black_by(x, 40);
    uint16_t pos = (uint16_t)(((uint32_t)(fx_phase(x, 4) & 0xFF) * x->n) / 256u);
    px_add(x->f, pos, x->st->col);
}

static void fx_bpm(fx_t *x)
{
    // FastLED's beat helpers take a real BPM, so `sx` maps onto one directly. 20..140 spans "slow
    // pulse" to "faster than most music", which is the useful range behind a monitor.
    uint8_t bpm = (uint8_t)(20 + orbit_scale8(x->st->sx, 120));
    uint8_t beat = orbit_beatsin8(x->now, bpm, 64, 255, 0, 0);

    for (uint16_t i = 0; i < x->n; i++) {
        // ── BACKLOG #75a, fixed here and deliberately different from the Arduino original ──────────
        //
        // `effects.h:298` writes `qsub8(beat, i * 8)`. `i` is `uint16_t`, so `i * 8` is an `int`, and
        // the compiler narrows it to `qsub8`'s `uint8_t` parameter. At i == 32 that value is 256,
        // which narrows to **0** — so `qsub8(beat, 0)` is `beat`, pixel 32 comes back at full
        // brightness, and the fade tail restarts from there. Every 32nd pixel along the strip flares.
        //
        // That is precisely the failure the comment above that line says `qsub8` was chosen to
        // prevent: it correctly stopped the *subtraction* from wrapping and then let the *argument*
        // wrap instead. The intent is unchanged and is honoured here — the tail fades to black and
        // stays there — by clamping the falloff before it is narrowed, which is the only place the
        // width is still 16 bits and the clamp still means something.
        uint16_t falloff16 = (uint16_t)(i * 8u);
        uint8_t falloff = (falloff16 > 255u) ? 255u : (uint8_t)falloff16;

        uint8_t index = (uint8_t)((x->now / 32u) + (uint8_t)(i * 2u));
        px_set(x->f, i,
               orbit_color_from_palette(&x->pal, index, orbit_qsub8(beat, falloff),
                                        ORBIT_LINEARBLEND));
    }
}

static void fx_noise(fx_t *x)
{
    uint16_t t = fx_phase(x, 1);
    for (uint16_t i = 0; i < x->n; i++) {
        // `i * 30` in 32 bits and then truncated: the noise field is a torus in each axis, so wrapping
        // past pixel 2184 folds the pattern round rather than producing anything invalid. Written
        // explicitly so the wrap is a decision instead of an accident.
        uint16_t nx = (uint16_t)((uint32_t)i * 30u);
        px_set(x->f, i,
               orbit_color_from_palette(&x->pal, orbit_inoise8(nx, t), 255, ORBIT_LINEARBLEND));
    }
}

// Sparkle, Twinkle, Dissolve, Fireworks and Rain all share one shape: fade what is there, then add
// something. They are kept as separate small functions rather than one parameterised monster because
// the parameters would outnumber the code.

static void fx_sparkle(fx_t *x)
{
    fx_fill(x, x->st->col2);
    if (orbit_random8(&x->ctx->rand16seed) < orbit_scale8(x->st->sx, 200) / 2 + 20) {
        px_set(x->f, orbit_random16_below(&x->ctx->rand16seed, x->n), x->st->col);
    }
}

static void fx_twinkle(fx_t *x)
{
    fx_fade_to_black_by(x, 12);
    if (orbit_random8(&x->ctx->rand16seed) < orbit_scale8(x->st->ix, 160) + 8) {
        uint16_t at = orbit_random16_below(&x->ctx->rand16seed, x->n);
        uint8_t hue = orbit_random8(&x->ctx->rand16seed);
        px_set(x->f, at, orbit_color_from_palette(&x->pal, hue, 255, ORBIT_LINEARBLEND));
    }
}

static void fx_dissolve(fx_t *x)
{
    // Slower fade and a whole-strip target, so it reads as the strip changing its mind rather than as
    // pixels flickering.
    fx_fade_to_black_by(x, 6);
    for (uint8_t n = 0; n < 3; n++) {
        if (orbit_random8(&x->ctx->rand16seed) < orbit_scale8(x->st->ix, 200)) {
            px_set(x->f, orbit_random16_below(&x->ctx->rand16seed, x->n), x->st->col);
        }
    }
}

static void fx_fireworks(fx_t *x)
{
    fx_fade_to_black_by(x, 16);
    if (orbit_random8(&x->ctx->rand16seed) < orbit_scale8(x->st->ix, 60) + 4) {
        uint16_t c = orbit_random16_below(&x->ctx->rand16seed, x->n);
        uint8_t hue = orbit_random8(&x->ctx->rand16seed);
        orbit_rgb_t spark = orbit_color_from_palette(&x->pal, hue, 255, ORBIT_LINEARBLEND);
        px_set(x->f, c, spark);
        // FastLED's `nscale8_video` mutates in place and returns a reference, so scaling `spark` twice
        // in the original would have made the second neighbour a third as bright as the first — a
        // lopsided burst rather than a symmetrical one. `orbit_rgb_nscale8_video` returns a value and
        // cannot make that mistake, but the halo is still computed once and used twice, because that
        // is the behaviour being reproduced.
        orbit_rgb_t halo = orbit_rgb_nscale8_video(spark, 90);
        if (c > 0) px_add(x->f, (uint16_t)(c - 1), halo);
        if ((uint16_t)(c + 1) < x->n) px_add(x->f, (uint16_t)(c + 1), halo);
    }
}

static void fx_rain(fx_t *x)
{
    fx_fade_to_black_by(x, 24);
    // Drops enter at one end and are drawn as a short streak. On a strip that is physically a
    // four-sided loop this is not literally "falling", but the perceived motion is what the effect is
    // for.
    //
    // The head advances once per *call*, not per millisecond — the one place in this module where the
    // animation is tied to the frame rate rather than to the clock. Kept as the original had it: the
    // drop's speed is the frame rate, and decoupling it would change the effect rather than fix it.
    x->ctx->rain_head = (uint16_t)((x->ctx->rain_head + 1u) % x->n);
    uint16_t head = x->ctx->rain_head;
    if (orbit_random8(&x->ctx->rand16seed) < orbit_scale8(x->st->ix, 90) + 8) {
        px_set(x->f, head, x->st->col);
        if (head > 0) px_add(x->f, (uint16_t)(head - 1), orbit_rgb_nscale8_video(x->st->col, 80));
    }
}

static void fx_fire_flicker(fx_t *x)
{
    // HeatColors regardless of the selected palette: this effect is a fire, and rendering it in Ocean
    // would be a different effect wearing its name.
    uint16_t t = (uint16_t)(x->now * 3u);
    for (uint16_t i = 0; i < x->n; i++) {
        uint16_t nx = (uint16_t)((uint32_t)i * 40u);
        uint8_t heat = orbit_qsub8(orbit_inoise8(nx, t), orbit_random8_between(&x->ctx->rand16seed, 0, 40));
        // Fed 20..220, never past 240: `orbit_color.h` notes that HeatColors' last entries wrap from
        // white back to black, which would show as an occasional black pixel in the middle of a fire.
        px_set(x->f, i,
               orbit_color_from_palette(&ORBIT_PALETTE_HEAT, (uint8_t)(orbit_scale8(heat, 200) + 20),
                                        255, ORBIT_LINEARBLEND));
    }
}

static void fx_candle(fx_t *x)
{
    // One shared flicker across the strip, not per-pixel. A 99-LED loop behind a monitor is a single
    // light source from the wall's point of view, and per-pixel flicker on a wall-wash just looks like
    // noise.
    if (x->now >= x->ctx->candle_next_ms) {
        uint8_t target = orbit_random8_between(&x->ctx->rand16seed, 90, 255);
        x->ctx->candle_level = (uint8_t)(((uint16_t)x->ctx->candle_level * 3u + target) / 4u);
        x->ctx->candle_next_ms = x->now + orbit_random8_between(&x->ctx->rand16seed, 20, 90);
    }
    fx_fill(x, orbit_rgb_nscale8_video(x->st->col, x->ctx->candle_level));
}

// ── Orbit extensions ──────────────────────────────────────────────────────────────────────────────

/// Room mode, level only: the whole strip breathes with how loud the room is.
///
/// docs/ORBIT.md §6.4 calls this "Room mode — the node reads the mic, computes a modest FFT locally,
/// and drives the strip. Self-contained; works with the laptop off." This is deliberately the *cheap*
/// half: level needs no FFT at all, so it is the mode that still runs when everything else on the core
/// is busy. See `orbit_effects_set_audio` on where the level comes from now, which is nowhere.
static void fx_room_level(fx_t *x)
{
    uint8_t v = x->ctx->audio_level;
    orbit_rgb_t c = orbit_color_from_palette(&x->pal, (uint8_t)(40 + orbit_scale8(v, 180)), 255,
                                             ORBIT_LINEARBLEND);
    fx_fill(x, orbit_rgb_nscale8_video(c, orbit_qadd8(orbit_scale8(v, 235), 20)));
}

/// Room mode, three bands mapped to thirds of the strip.
///
/// Bass/mid/treble to red/green/blue is the same colour language the daemon's own ambient engine uses
/// ("colour is bass=red, mid=green, treble=blue" — daemon/src/ambient.rs), so switching between
/// laptop-driven and node-driven audio does not change what the colours mean.
static void fx_room_bands(fx_t *x)
{
    const orbit_rgb_t bass_c = { 255, 40, 0 };
    const orbit_rgb_t mid_c = { 30, 255, 40 };
    const orbit_rgb_t treble_c = { 30, 60, 255 };
    const uint16_t third = (uint16_t)(x->n / 3u);

    for (uint16_t i = 0; i < x->n; i++) {
        uint8_t v = (i < third) ? x->ctx->audio_bass
                                : (i < (uint16_t)(third * 2u)) ? x->ctx->audio_mid : x->ctx->audio_treble;
        orbit_rgb_t c = (i < third) ? bass_c : (i < (uint16_t)(third * 2u)) ? mid_c : treble_c;
        px_set(x->f, i, orbit_rgb_nscale8_video(c, orbit_qadd8(orbit_scale8(v, 245), 10)));
    }
}

/// Sunrise ramp. ORBIT.md §6.4 wants "a gradual ramp over ~15 minutes, synced to the phone alarm". The
/// sync is the daemon's job; this is the ramp, exposed as an effect so it can be started by anything
/// that can set an effect — including the button, with the laptop off.
static void fx_sunrise(fx_t *x)
{
    if (!x->ctx->sunrise_running) {
        x->ctx->sunrise_start_ms = x->now;
        x->ctx->sunrise_running = true;
    }
    // `sx` scales the duration so it is testable: at sx=128 it is ~15 minutes, at sx=255 roughly a
    // minute, because nobody debugs a fifteen-minute fade in real time.
    uint32_t duration_ms = 900000UL / (1u + x->st->sx / 16u);
    uint32_t elapsed = x->now - x->ctx->sunrise_start_ms;  // wraps correctly across the 49-day rollover
    uint8_t p = (elapsed >= duration_ms) ? 255 : (uint8_t)((elapsed * 255u) / duration_ms);

    // Deep red through amber to a warm white, which is the part that makes it feel like dawn rather
    // than a brightness ramp on one hue.
    const orbit_rgb_t night = { 40, 0, 0 };
    const orbit_rgb_t amber = { 255, 90, 0 };
    const orbit_rgb_t warm = { 255, 200, 120 };
    orbit_rgb_t c = (p < 128) ? orbit_rgb_blend(night, amber, (uint8_t)(p * 2))
                              : orbit_rgb_blend(amber, warm, (uint8_t)((p - 128) * 2));

    fx_fill(x, orbit_rgb_nscale8_video(c, orbit_qadd8(orbit_scale8(p, 245), 10)));
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Context and dispatch
// ──────────────────────────────────────────────────────────────────────────────────────────────────

void orbit_effects_ctx_init(orbit_effects_ctx_t *ctx)
{
    if (ctx == NULL) return;
    ctx->rand16seed = ORBIT_RAND16_SEED;
    ctx->rain_head = 0;
    // 128 is the original's starting level: a candle that starts at 0 reads as a bulb warming up, and
    // one that starts at 255 reads as a bulb being switched on.
    ctx->candle_level = 128;
    ctx->candle_next_ms = 0;
    ctx->sunrise_start_ms = 0;
    ctx->sunrise_running = false;
    ctx->last_fx = 0;
    ctx->have_last_fx = false;
    ctx->audio_level = 0;
    ctx->audio_bass = 0;
    ctx->audio_mid = 0;
    ctx->audio_treble = 0;
}

void orbit_effects_set_audio_ctx(orbit_effects_ctx_t *ctx, uint8_t level, uint8_t bass, uint8_t mid,
                                 uint8_t treble)
{
    if (ctx == NULL) return;
    ctx->audio_level = level;
    ctx->audio_bass = bass;
    ctx->audio_mid = mid;
    ctx->audio_treble = treble;
}

/// The default context, used by `orbit_effects_render`. Initialised lazily so no caller has to
/// remember a startup hook — `s_default_ready` is the only file-scope mutable state in the module and
/// it is a one-shot latch, not animation state.
static orbit_effects_ctx_t s_default;
static bool s_default_ready;

static orbit_effects_ctx_t *default_ctx(void)
{
    if (!s_default_ready) {
        orbit_effects_ctx_init(&s_default);
        s_default_ready = true;
    }
    return &s_default;
}

void orbit_effects_reset(void)
{
    orbit_effects_ctx_init(&s_default);
    s_default_ready = true;
}

void orbit_effects_set_audio(uint8_t level, uint8_t bass, uint8_t mid, uint8_t treble)
{
    orbit_effects_set_audio_ctx(default_ctx(), level, bass, mid, treble);
}

void orbit_effects_render(uint8_t *frame_rgb, uint16_t count, const orbit_node_state_t *state,
                          uint32_t now_ms)
{
    orbit_effects_render_ctx(default_ctx(), frame_rgb, count, state, now_ms);
}

void orbit_effects_render_ctx(orbit_effects_ctx_t *ctx, uint8_t *frame_rgb, uint16_t count,
                              const orbit_node_state_t *state, uint32_t now_ms)
{
    if (ctx == NULL || frame_rgb == NULL || state == NULL || count == 0) return;

    // The `effectSelected()` hook the Arduino build had, inverted into a check. Only Sunrise cares
    // today; anything else that needs a clean start on selection belongs here rather than in a new
    // notification the caller can forget.
    if (!ctx->have_last_fx || ctx->last_fx != state->fx) {
        ctx->sunrise_running = false;
        ctx->last_fx = state->fx;
        ctx->have_last_fx = true;
    }

    fx_t x = {
        .f = frame_rgb,
        .n = count,
        .st = state,
        .ctx = ctx,
        .now = now_ms,
        .pal = orbit_effects_palette(state, now_ms),
    };

    switch (state->fx) {
        case 0: fx_solid(&x); break;
        case 1: fx_blink(&x); break;
        case 2: fx_breathe(&x); break;
        case 3: fx_wipe(&x, false); break;
        case 8: fx_rainbow(&x, false); break;
        case 9: fx_rainbow(&x, true); break;
        case 10: fx_scan(&x, false); break;
        case 12: fx_crossfade(&x); break;
        case 13: fx_theater(&x); break;
        case 15: fx_running(&x, 4, true); break;
        case 16: fx_saw(&x); break;
        case 17: fx_twinkle(&x); break;
        case 18: fx_dissolve(&x); break;
        case 20: fx_sparkle(&x); break;
        case 23: fx_strobe(&x); break;
        case 25: fx_scan(&x, true); break;
        case 28: fx_chase(&x); break;
        case 30: fx_colorful(&x); break;
        case 42: fx_fireworks(&x); break;
        case 43: fx_rain(&x); break;
        case 45: fx_fire_flicker(&x); break;
        case 46: fx_gradient(&x); break;
        case 47: fx_wipe(&x, true); break;
        case 48: fx_police(&x); break;
        case 68: fx_bpm(&x); break;
        case 70: fx_noise(&x); break;
        case 88: fx_candle(&x); break;
        case ORBIT_FX_ROOM_LEVEL: fx_room_level(&x); break;
        case ORBIT_FX_ROOM_BANDS: fx_room_bands(&x); break;
        case ORBIT_FX_SUNRISE: fx_sunrise(&x); break;
        // An unknown id renders Solid rather than nothing. A dark strip after setting an effect is
        // indistinguishable from a crash; a lit strip in the wrong style is obviously a fallback.
        // `/json/eff` already tells callers which ids are real.
        default: fx_solid(&x); break;
    }
}
