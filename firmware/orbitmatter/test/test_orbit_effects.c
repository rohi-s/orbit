// Native tests for `orbit_effects`. Build and run:
//
//     cc -Wall -Wextra -Werror -I../main -o /tmp/te test_orbit_effects.c ../main/orbit_effects.c ../main/orbit_color.c && /tmp/te
//
// Worth also running once under a sanitizer, which turns the out-of-bounds tests below from "the guard
// bytes are intact" into "the address was never touched":
//
//     cc -g -fsanitize=address,undefined -I../main -o /tmp/te test_orbit_effects.c ../main/orbit_effects.c ../main/orbit_color.c && /tmp/te
//
// ── What is worth testing here, and what is not ───────────────────────────────────────────────────
//
// Almost nothing in this module has a "right answer" a test could assert. Whether Breathe looks like
// breathing is a matter for the wall, and a test that pinned Breathe's exact bytes would only lock in
// whatever this implementation happens to do and then fail every time someone improved it.
//
// So the assertions here are about **behaviour that is invisible in review and obvious on a strip**:
//
//   * nothing writes outside the frame, for any effect id, any strip length, any slider position;
//   * an effect that should hold still holds still, and one that should move actually moves;
//   * brightness ramps go the direction they claim to, monotonically;
//   * the comet tail in BPM fades to black and stays there — BACKLOG #75a, see below;
//   * the degenerate inputs (count 1, speed 0, intensity 255) do not divide by zero or wrap.
//
// The two places there *is* a right answer are the two ported from FastLED — `inoise8` and the
// `rand16seed` LCG — and those are checked against real FastLED's own output, not against this
// implementation. Provenance is on each test.

#include <stdio.h>
#include <string.h>

#include "orbit_effects.h"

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

// ── The arena ─────────────────────────────────────────────────────────────────────────────────────
//
// The frame sits in the middle of a larger buffer with guard bytes on both sides and poison beyond
// `count`. Every render is bracketed by `arena_prepare` / `arena_intact`, so "no effect writes past
// count" is checked on every single render this file performs rather than in one dedicated test.

#define MAX_LEDS 128
#define GUARD 32

static uint8_t arena[GUARD + MAX_LEDS * 3 + GUARD];
static uint8_t *const frame = arena + GUARD;

static void arena_prepare(uint16_t count)
{
    memset(arena, 0xA5, sizeof(arena));
    memset(frame, 0x00, (size_t)count * 3);
    // Poison from the end of the strip to the end of the frame area, distinct from the guard value so
    // a failure says which side it fell off.
    memset(frame + (size_t)count * 3, 0x5A, (size_t)(MAX_LEDS - count) * 3);
}

static int arena_intact(uint16_t count)
{
    for (int i = 0; i < GUARD; i++) {
        if (arena[i] != 0xA5) return 0;
        if (arena[GUARD + MAX_LEDS * 3 + i] != 0xA5) return 0;
    }
    for (size_t i = (size_t)count * 3; i < (size_t)MAX_LEDS * 3; i++) {
        if (frame[i] != 0x5A) return 0;
    }
    return 1;
}

// ── Fixtures ──────────────────────────────────────────────────────────────────────────────────────

static orbit_node_state_t base_state(void)
{
    orbit_node_state_t s;
    memset(&s, 0, sizeof(s));
    s.on = true;
    s.bri = 128;
    s.fx = 0;
    s.sx = 128;
    s.ix = 128;
    s.pal = 0;
    s.col = orbit_rgb_make(255, 160, 0);  // "Warm", the app's default swatch
    s.col2 = orbit_rgb_make(0, 0, 0);
    return s;
}

/// Render into the arena with a fresh context, checking the guards. Returns 1 if the guards held.
static int render(orbit_effects_ctx_t *ctx, uint16_t count, const orbit_node_state_t *st,
                  uint32_t now)
{
    arena_prepare(count);
    orbit_effects_render_ctx(ctx, frame, count, st, now);
    return arena_intact(count);
}

static int frames_differ(const uint8_t *a, const uint8_t *b, uint16_t count)
{
    return memcmp(a, b, (size_t)count * 3) != 0;
}

static uint8_t px_max(const uint8_t *f, uint16_t i)
{
    uint8_t m = f[i * 3 + 0];
    if (f[i * 3 + 1] > m) m = f[i * 3 + 1];
    if (f[i * 3 + 2] > m) m = f[i * 3 + 2];
    return m;
}

static int px_is_black(const uint8_t *f, uint16_t i)
{
    return f[i * 3 + 0] == 0 && f[i * 3 + 1] == 0 && f[i * 3 + 2] == 0;
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// The name tables
// ──────────────────────────────────────────────────────────────────────────────────────────────────

/// The ids are a compatibility contract with `daemon/src/integration/light.rs` and with the phone
/// app's dropdown, which is built by list index. If this drifts, `orbitctl light effect <name>` starts
/// returning a 400 and the app silently sets the wrong effect — neither of which points at this file.
static void the_effect_table_is_a_contract(void)
{
    CHECK(ORBIT_FX_COUNT == 30, "30 real effects were ported, table says %u", ORBIT_FX_COUNT);
    CHECK(ORBIT_PALETTE_COUNT == 13, "13 palette slots, table says %u", ORBIT_PALETTE_COUNT);

    for (uint8_t i = 1; i < ORBIT_FX_COUNT; i++) {
        CHECK(ORBIT_FX[i].id > ORBIT_FX[i - 1].id, "ids must ascend: %u after %u", ORBIT_FX[i].id,
              ORBIT_FX[i - 1].id);
    }
    CHECK(ORBIT_FX[ORBIT_FX_COUNT - 1].id == ORBIT_FX_MAX_ID,
          "the last entry must be ORBIT_FX_MAX_ID, is %u", ORBIT_FX[ORBIT_FX_COUNT - 1].id);

    // Every id the daemon's table names, spot-checked at both ends and at the Orbit extensions.
    CHECK(strcmp(orbit_fx_name(0), "Solid") == 0, "id 0 is Solid");
    CHECK(strcmp(orbit_fx_name(68), "BPM") == 0, "id 68 is BPM");
    CHECK(strcmp(orbit_fx_name(88), "Candle") == 0, "id 88 is Candle");
    CHECK(strcmp(orbit_fx_name(ORBIT_FX_SUNRISE), "Orbit Sunrise") == 0, "id 102 is Orbit Sunrise");

    // Gaps read "RSVD", which is what makes an index-built dropdown truthful rather than blank.
    CHECK(strcmp(orbit_fx_name(4), "RSVD") == 0, "id 4 is a gap");
    CHECK(strcmp(orbit_fx_name(99), "RSVD") == 0, "id 99 is a gap");
    CHECK(strcmp(orbit_fx_name(255), "RSVD") == 0, "id 255 is a gap");
    CHECK(strcmp(ORBIT_PALETTES[3], "RSVD") == 0, "palette 3 is a gap");

    // `orbit_fx_exists` and `orbit_fx_name` must never disagree — a name of "RSVD" and an exists() of
    // true would put a working effect behind a label that says it does nothing.
    for (int id = 0; id <= 255; id++) {
        bool named = strcmp(orbit_fx_name((uint8_t)id), "RSVD") != 0;
        CHECK(named == orbit_fx_exists((uint8_t)id), "name and exists disagree for id %d", id);
    }

    for (uint8_t i = 0; i < ORBIT_FX_COUNT; i++) {
        CHECK(ORBIT_FX[i].name != NULL && ORBIT_FX[i].name[0] != '\0', "id %u has no name",
              ORBIT_FX[i].id);
    }
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// The two pieces taken from FastLED
//
// Every number below came out of real FastLED, not out of this implementation: a throwaway C++ harness
// against ~/orbit-references/fastled at d5e9f0d8 (`#define FASTLED_STUB_IMPL`, including
// noise.cpp.hpp, lib8tion.cpp.hpp, crgb.cpp.hpp and hsv2rgb.cpp.hpp directly) printed them. The full
// comparison was wider than what is pinned here — every `inoise8(x*257, y*257)` over a 256x256 grid,
// 65,536 points, agreed exactly, as did its sum, minimum and maximum. The subset below is the part
// worth keeping: enough to catch a mistyped permutation entry or a changed easing function.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

static void inoise8_matches_fastled(void)
{
    // `fxNoise`'s own access pattern: inoise8(i * 30, t) for the first sixteen pixels.
    static const uint8_t expect_row[16] = { 142, 152, 152, 142, 124, 102, 90,  86,
                                            92,  106, 126, 142, 154, 160, 150, 134 };
    for (int i = 0; i < 16; i++) {
        uint8_t got = orbit_inoise8((uint16_t)(i * 30), 1234);
        CHECK(got == expect_row[i], "inoise8(%d, 1234) should be %u, got %u", i * 30, expect_row[i],
              got);
    }

    // A coarser walk, which crosses several lattice cells rather than staying inside two.
    static const uint8_t expect_coarse[8] = { 128, 112, 114, 64, 112, 150, 132, 96 };
    for (int i = 0; i < 8; i++) {
        uint8_t got = orbit_inoise8((uint16_t)(i * 300), 0);
        CHECK(got == expect_coarse[i], "inoise8(%d, 0) should be %u, got %u", i * 300,
              expect_coarse[i], got);
    }

    // The corners, including the wrap that makes the 257th permutation entry load-bearing.
    CHECK(orbit_inoise8(0, 0) == 128, "inoise8(0,0) is 128");
    CHECK(orbit_inoise8(65535, 65535) == 126, "inoise8(65535,65535) is 126");
    CHECK(orbit_inoise8(32768, 128) == 128, "inoise8(32768,128) is 128");
    CHECK(orbit_inoise8(1000, 2000) == 170, "inoise8(1000,2000) is 170");

    // The sweep, reduced to three numbers. FastLED: sum 8388632, min 0, max 254 over the 65,536
    // points. Catching a table typo needs the breadth; keeping the file readable needs the reduction.
    unsigned long sum = 0;
    unsigned lo = 255, hi = 0;
    for (unsigned y = 0; y < 256; y++) {
        for (unsigned x = 0; x < 256; x++) {
            unsigned v = orbit_inoise8((uint16_t)(x * 257), (uint16_t)(y * 257));
            sum += v;
            if (v < lo) lo = v;
            if (v > hi) hi = v;
        }
    }
    CHECK(sum == 8388632UL, "sweep sum should be 8388632, got %lu", sum);
    CHECK(lo == 0, "sweep min should be 0, got %u", lo);
    CHECK(hi == 254, "sweep max should be 254, got %u", hi);
}

static void the_lcg_matches_fastled(void)
{
    // X(n+1) = 2053 * X(n) + 13849, in 16 bits, from FastLED's own RAND16_SEED of 1337.
    static const uint16_t expect16[6] = { 6198, 24359, 18908, 34661, 786, 54643 };
    static const uint8_t expect8[6] = { 78, 134, 37, 236, 21, 72 };

    uint16_t seed = 1337;
    for (int i = 0; i < 6; i++) {
        uint16_t got = orbit_random16(&seed);
        CHECK(got == expect16[i], "random16 #%d should be %u, got %u", i, expect16[i], got);
    }

    seed = 1337;
    for (int i = 0; i < 6; i++) {
        uint8_t got = orbit_random8(&seed);
        CHECK(got == expect8[i], "random8 #%d should be %u, got %u", i, expect8[i], got);
    }

    // The bounded forms the sparkle family actually calls, with the limits it actually passes.
    static const uint8_t expect_0_40[6] = { 12, 20, 5, 36, 3, 11 };      // fxFireFlicker
    static const uint8_t expect_90_255[6] = { 140, 176, 113, 242, 103, 136 };  // fxCandle
    static const uint16_t expect_99[6] = { 9, 36, 28, 52, 1, 82 };       // random16(LED_COUNT)

    seed = 1337;
    for (int i = 0; i < 6; i++) {
        uint8_t got = orbit_random8_between(&seed, 0, 40);
        CHECK(got == expect_0_40[i], "random8(0,40) #%d should be %u, got %u", i, expect_0_40[i], got);
    }
    seed = 1337;
    for (int i = 0; i < 6; i++) {
        uint8_t got = orbit_random8_between(&seed, 90, 255);
        CHECK(got == expect_90_255[i], "random8(90,255) #%d should be %u, got %u", i,
              expect_90_255[i], got);
    }
    seed = 1337;
    for (int i = 0; i < 6; i++) {
        uint16_t got = orbit_random16_below(&seed, 99);
        CHECK(got == expect_99[i], "random16(99) #%d should be %u, got %u", i, expect_99[i], got);
    }
}

/// The bound is the part the strip depends on: `random16(count)` is a pixel index, so a value equal to
/// `count` is a write one past the end.
static void bounded_random_stays_in_bounds(void)
{
    uint16_t seed = 1;
    for (int i = 0; i < 20000; i++) {
        uint16_t lim = (uint16_t)(1 + (i % 200));
        CHECK(orbit_random16_below(&seed, lim) < lim, "random16(%u) went out of range", lim);
    }
    for (int i = 0; i < 20000; i++) {
        uint8_t lim = (uint8_t)(1 + (i % 200));
        CHECK(orbit_random8_below(&seed, lim) < lim, "random8(%u) went out of range", lim);
    }
    // A one-pixel strip asks for random16(1), which must be 0 and not 1.
    for (int i = 0; i < 1000; i++) CHECK(orbit_random16_below(&seed, 1) == 0, "random16(1) is 0");
    // A zero limit is not reachable from the effects (count == 0 is rejected earlier) but must not
    // return something a caller would then index with.
    CHECK(orbit_random16_below(&seed, 0) == 0, "random16(0) is 0");
    CHECK(orbit_random8_below(&seed, 0) == 0, "random8(0) is 0");
    CHECK(orbit_random16(NULL) == 0, "a null seed must not crash");
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Bounds
// ──────────────────────────────────────────────────────────────────────────────────────────────────

/// **The test this file exists for.** Every id in the whole byte range, every awkward strip length,
/// both ends of both sliders, several points in time — and the guard bytes have to survive all of it.
///
/// The lengths are chosen rather than round: 1 and 2 break anything that divides by `count - 1`, 3 and
/// 4 sit at the boundaries of Theater's `% 3` and Running's `% 4`, 32 and 33 straddle the pixel where
/// BPM's falloff saturates, and 99 is the real strip.
static void every_effect_renders_inside_the_frame(void)
{
    static const uint16_t counts[] = { 1, 2, 3, 4, 32, 33, 99, MAX_LEDS };
    static const uint8_t sliders[] = { 0, 1, 128, 254, 255 };
    static const uint32_t times[] = { 0, 1, 17, 1000, 60000, 900000, 4294967295u };

    int bad = 0;
    for (int id = 0; id <= 255; id++) {
        for (size_t c = 0; c < sizeof(counts) / sizeof(counts[0]); c++) {
            for (size_t s = 0; s < sizeof(sliders) / sizeof(sliders[0]); s++) {
                orbit_effects_ctx_t ctx;
                orbit_effects_ctx_init(&ctx);
                orbit_node_state_t st = base_state();
                st.fx = (uint8_t)id;
                st.sx = sliders[s];
                st.ix = sliders[sizeof(sliders) / sizeof(sliders[0]) - 1 - s];
                for (size_t t = 0; t < sizeof(times) / sizeof(times[0]); t++) {
                    if (!render(&ctx, counts[c], &st, times[t])) {
                        if (bad < 8) {
                            printf("  FAIL %s — fx %d, count %u, sx %u, ix %u, now %u wrote out of "
                                   "bounds\n",
                                   __func__, id, counts[c], st.sx, st.ix, times[t]);
                        }
                        bad++;
                    }
                }
            }
        }
    }
    checks++;
    if (bad) {
        failures++;
        printf("  FAIL %s — %d out-of-bounds renders\n", __func__, bad);
    }

    // Every palette id too, including the RSVD slots and one that does not exist at all.
    bad = 0;
    for (int pal = 0; pal <= 255; pal++) {
        orbit_effects_ctx_t ctx;
        orbit_effects_ctx_init(&ctx);
        orbit_node_state_t st = base_state();
        st.pal = (uint8_t)pal;
        for (uint8_t i = 0; i < ORBIT_FX_COUNT; i++) {
            st.fx = ORBIT_FX[i].id;
            if (!render(&ctx, 99, &st, 12345)) bad++;
        }
    }
    checks++;
    if (bad) {
        failures++;
        printf("  FAIL %s — %d out-of-bounds renders across palette ids\n", __func__, bad);
    }
}

/// A short strip must leave the rest of a longer buffer alone. This is the case `orbit_led.c` will
/// never produce and a preview renderer would.
static void a_short_strip_does_not_touch_the_rest(void)
{
    for (uint8_t i = 0; i < ORBIT_FX_COUNT; i++) {
        orbit_effects_ctx_t ctx;
        orbit_effects_ctx_init(&ctx);
        orbit_node_state_t st = base_state();
        st.fx = ORBIT_FX[i].id;
        arena_prepare(7);
        orbit_effects_render_ctx(&ctx, frame, 7, &st, 999);
        CHECK(arena_intact(7), "fx %u wrote outside a 7-pixel strip", st.fx);
    }
}

static void degenerate_arguments_are_no_ops(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();

    arena_prepare(0);  // the whole frame area is poison, so any write at all is visible
    orbit_effects_render_ctx(&ctx, frame, 0, &st, 0);
    CHECK(arena_intact(0), "a zero-length strip must write nothing at all");

    orbit_effects_render_ctx(&ctx, NULL, 99, &st, 0);
    orbit_effects_render_ctx(&ctx, frame, 99, NULL, 0);
    orbit_effects_render_ctx(NULL, frame, 99, &st, 0);
    orbit_effects_render(NULL, 99, &st, 0);
    checks++;  // reaching here without a segfault is the assertion

    // The default-context entry point must work with no explicit initialisation, because
    // `orbit_led.c` calls it straight out of the render task with no startup hook.
    orbit_effects_reset();
    arena_prepare(99);
    orbit_effects_render(frame, 99, &st, 500);
    CHECK(arena_intact(99), "the default context must render inside the frame");
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Still and moving
// ──────────────────────────────────────────────────────────────────────────────────────────────────

/// Effects that are pure functions of (state, now) must render identically when asked twice. A
/// hidden `static` creeping into one of them shows up here and nowhere else until the strip develops
/// a slow drift that nobody can reproduce.
static void the_pure_effects_are_pure(void)
{
    static const uint8_t pure[] = { 0, 1, 2, 3, 8, 9, 10, 12, 13, 15, 16, 23,
                                    25, 28, 30, 46, 47, 48, 68, 70, 100, 101 };
    static uint8_t first[MAX_LEDS * 3];

    for (size_t i = 0; i < sizeof(pure) / sizeof(pure[0]); i++) {
        orbit_node_state_t st = base_state();
        st.fx = pure[i];
        st.col2 = orbit_rgb_make(0, 0, 40);

        for (uint32_t now = 0; now < 4000; now += 331) {
            orbit_effects_ctx_t a, b;
            orbit_effects_ctx_init(&a);
            orbit_effects_ctx_init(&b);

            render(&a, 99, &st, now);
            memcpy(first, frame, sizeof(first));
            render(&b, 99, &st, now);

            CHECK(!frames_differ(first, frame, 99), "fx %u is not a pure function of (state, now=%u)",
                  st.fx, now);
        }
    }
}

/// Solid and Gradient must not move at all, whatever the clock does. Both have a speed slider in the
/// UI that does nothing for them, and "the slider does nothing" is only correct if it really does
/// nothing rather than almost nothing.
static void the_static_effects_hold_still(void)
{
    static const uint8_t still[] = { 0, 46 };
    static uint8_t first[MAX_LEDS * 3];

    for (size_t i = 0; i < sizeof(still) / sizeof(still[0]); i++) {
        orbit_effects_ctx_t ctx;
        orbit_effects_ctx_init(&ctx);
        orbit_node_state_t st = base_state();
        st.fx = still[i];
        st.col2 = orbit_rgb_make(0, 0, 255);

        render(&ctx, 99, &st, 0);
        memcpy(first, frame, sizeof(first));

        for (uint32_t now = 1; now < 5000000; now = now * 7 + 13) {
            render(&ctx, 99, &st, now);
            CHECK(!frames_differ(first, frame, 99), "fx %u moved between t=0 and t=%u", st.fx, now);
        }
    }
}

/// Everything else must actually animate. An effect that is silently static is the failure mode that
/// looks exactly like "the daemon stopped sending", and it is the reason `state.sx` became a phase
/// increment per millisecond instead of a per-frame counter in the first place.
static void the_moving_effects_move(void)
{
    static uint8_t first[MAX_LEDS * 3];

    for (uint8_t i = 0; i < ORBIT_FX_COUNT; i++) {
        uint8_t id = ORBIT_FX[i].id;
        // Solid and Gradient are covered above; the two Room effects cannot move without a
        // microphone and get their own test.
        if (id == 0 || id == 46 || id == ORBIT_FX_ROOM_LEVEL || id == ORBIT_FX_ROOM_BANDS) continue;

        orbit_effects_ctx_t ctx;
        orbit_effects_ctx_init(&ctx);
        orbit_node_state_t st = base_state();
        st.fx = id;
        st.sx = 255;  // Sunrise at sx=255 is a ~56 s ramp; anything slower is untestable in a sweep
        st.ix = 200;
        st.col2 = orbit_rgb_make(0, 0, 30);

        render(&ctx, 99, &st, 0);
        memcpy(first, frame, sizeof(first));

        int moved = 0;
        for (uint32_t now = 3; now <= 12000 && !moved; now += 7) {
            render(&ctx, 99, &st, now);
            if (frames_differ(first, frame, 99)) moved = 1;
        }
        CHECK(moved, "fx %u (%s) never changed over 12 seconds", id, ORBIT_FX[i].name);
    }
}

/// The speed slider has to mean something. At sx=0 an effect still animates — that is deliberate, the
/// phase rate floors at 1 so a zeroed slider is slow rather than frozen, and a strip that stopped dead
/// at one end of a slider reads as a crash — but it must animate *much* more slowly than at sx=255, or
/// the slider is decoration. Counting frame changes over a fixed window measures exactly that, and
/// does not care what the effect looks like.
static void speed_zero_is_slow_and_not_frozen(void)
{
    static uint8_t prev[MAX_LEDS * 3];
    orbit_node_state_t st = base_state();
    st.fx = 9;  // Rainbow: a clean phase sweep with no randomness

    int changes[2];
    static const uint8_t sx[2] = { 0, 255 };
    for (int k = 0; k < 2; k++) {
        orbit_effects_ctx_t ctx;
        orbit_effects_ctx_init(&ctx);
        st.sx = sx[k];
        changes[k] = 0;
        render(&ctx, 99, &st, 0);
        memcpy(prev, frame, sizeof(prev));
        for (uint32_t now = 1; now <= 1000; now++) {
            render(&ctx, 99, &st, now);
            if (frames_differ(prev, frame, 99)) {
                changes[k]++;
                memcpy(prev, frame, sizeof(prev));
            }
        }
    }
    CHECK(changes[0] > 0, "sx=0 must be slow, not stopped — a frozen strip reads as a crash");
    CHECK(changes[1] > changes[0] * 4, "sx=255 must be far faster than sx=0 (%d vs %d changes/s)",
          changes[1], changes[0]);
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// BACKLOG #75a — the comet tail
// ──────────────────────────────────────────────────────────────────────────────────────────────────

/// `effects.h:298` reads:
///
///     leds[i] = ColorFromPalette(pal, (now / 32) + i * 2, qsub8(beat, i * 8), LINEARBLEND);
///
/// `i` is `uint16_t`, so `i * 8` is an `int`, and the compiler narrows it to `qsub8`'s `uint8_t`
/// parameter. At i == 32 that value is 256, which narrows to **0**: pixel 32 gets `qsub8(beat, 0)`,
/// which is the full beat brightness, and the tail restarts from there. Every 32nd pixel flares —
/// exactly the failure the comment above that line says `qsub8` was chosen to prevent.
///
/// The port clamps the falloff before narrowing. These two assertions pin the fix from both sides:
/// the ramp never rises going along the strip, and once the falloff saturates at 255 the tail is
/// black — for every beat value, since the beat can never exceed 255.
///
/// The palette is set to "Primary Color" so every palette entry is the same colour and the pixel
/// value is a direct read-out of the brightness argument. Against the rainbow the hue changes along
/// the strip too and a brightness assertion would be measuring the wrong thing.
static void the_comet_tail_never_flares(void)
{
    orbit_node_state_t st = base_state();
    st.fx = 68;  // BPM
    st.pal = 2;  // Primary Color — a uniform palette
    st.col = orbit_rgb_make(255, 255, 255);

    for (uint8_t sx = 0;; sx = (uint8_t)(sx + 51)) {
        for (uint32_t now = 0; now < 4000; now += 37) {
            st.sx = sx;
            orbit_effects_ctx_t ctx;
            orbit_effects_ctx_init(&ctx);
            CHECK(render(&ctx, 99, &st, now), "BPM wrote out of bounds at sx=%u now=%u", sx, now);

            uint8_t prev = 255;
            for (uint16_t i = 0; i < 99; i++) {
                uint8_t v = px_max(frame, i);
                if (v > prev) {
                    CHECK(0,
                          "BPM brightness rose at pixel %u (%u after %u) — sx=%u now=%u. This is "
                          "BACKLOG #75a: the falloff narrowed to 0 and the tail restarted.",
                          i, v, prev, sx, now);
                    break;
                }
                prev = v;
            }

            // The falloff is i*8, so it saturates at pixel 32 and the beat is at most 255. Every
            // pixel from there on is therefore exactly black, whatever the beat is doing. With the
            // Arduino narrowing, pixel 32 is the brightest pixel on the strip.
            for (uint16_t i = 32; i < 99; i++) {
                if (!px_is_black(frame, i)) {
                    CHECK(0, "BPM pixel %u should be black past the tail, sx=%u now=%u", i, sx, now);
                    break;
                }
            }
        }
        if (sx > 204) break;
    }

    // And the head must be lit, or "monotonically non-increasing" would pass on a black strip.
    st.sx = 128;
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    render(&ctx, 99, &st, 1000);
    CHECK(!px_is_black(frame, 0), "the head of the comet must be lit");
    CHECK(px_max(frame, 0) >= 60, "beatsin8(bpm, 64, 255) floors at 64, so the head is never dim");
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Ramps and shapes
// ──────────────────────────────────────────────────────────────────────────────────────────────────

/// Gradient runs from `col` at one end to `col2` at the other, with no reversal in between. Both
/// endpoints exact, because a gradient that is off by one at the ends is the sort of thing that only
/// shows up as "the strip never quite goes blue".
static void gradient_spans_both_colours(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();
    st.fx = 46;
    st.col = orbit_rgb_make(255, 0, 0);
    st.col2 = orbit_rgb_make(0, 0, 255);

    render(&ctx, 99, &st, 0);
    CHECK(frame[0] == 255 && frame[2] == 0, "gradient starts at col exactly");
    CHECK(frame[98 * 3 + 0] == 0 && frame[98 * 3 + 2] == 255, "gradient ends at col2 exactly");

    for (uint16_t i = 1; i < 99; i++) {
        CHECK(frame[i * 3 + 0] <= frame[(i - 1) * 3 + 0], "red must fall along the gradient (px %u)",
              i);
        CHECK(frame[i * 3 + 2] >= frame[(i - 1) * 3 + 2], "blue must rise along the gradient (px %u)",
              i);
    }

    // The divide-by-zero the original has at `count - 1`.
    CHECK(render(&ctx, 1, &st, 0), "a one-pixel gradient must not divide by zero");
    CHECK(frame[0] == 255, "a one-pixel gradient is the primary colour");
}

/// Saw is a sawtooth: brightness rises along the strip and drops exactly once, where it wraps. Two
/// drops would mean the index arithmetic wrapped somewhere it should not have.
static void saw_is_a_single_ramp(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();
    st.fx = 16;
    st.col = orbit_rgb_make(255, 255, 255);

    for (uint32_t now = 0; now < 2000; now += 53) {
        render(&ctx, 99, &st, now);
        int drops = 0;
        uint8_t lo = 255, hi = 0;
        for (uint16_t i = 1; i < 99; i++) {
            uint8_t a = px_max(frame, (uint16_t)(i - 1));
            uint8_t b = px_max(frame, i);
            if (b < a) drops++;
            if (b < lo) lo = b;
            if (b > hi) hi = b;
        }
        CHECK(drops <= 1, "saw should fall once per strip, fell %d times at t=%u", drops, now);
        CHECK(hi - lo > 150, "saw should span most of the range, spans %u at t=%u", hi - lo, now);
    }
}

/// Loading fills from one end and never unfills; Wipe alternates. That difference is the whole reason
/// WLED has both ids, and the two share an implementation here, so it is worth pinning.
static void loading_only_ever_fills(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();
    st.col = orbit_rgb_make(255, 255, 255);
    st.col2 = orbit_rgb_make(0, 0, 0);

    int saw_inverted = 0;
    for (uint32_t now = 0; now < 8000; now += 11) {
        st.fx = 47;  // Loading
        render(&ctx, 99, &st, now);
        // A prefix of lit pixels followed by unlit ones: once it goes dark it must stay dark.
        int gone_dark = 0;
        for (uint16_t i = 0; i < 99; i++) {
            if (px_is_black(frame, i)) {
                gone_dark = 1;
            } else if (gone_dark) {
                CHECK(0, "Loading lit pixel %u after going dark, t=%u", i, now);
                break;
            }
        }

        st.fx = 3;  // Wipe
        render(&ctx, 99, &st, now);
        if (px_is_black(frame, 0) && !px_is_black(frame, 98)) saw_inverted = 1;
    }
    CHECK(saw_inverted, "Wipe must unfill as well as fill, which is what makes it not Loading");
}

/// Strobe is Blink with a short duty cycle. If the duty cycle were half, it would be Blink, and both
/// ids would render the same effect under two names.
static void strobe_is_mostly_dark(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();
    st.sx = 128;
    st.col = orbit_rgb_make(255, 255, 255);
    st.col2 = orbit_rgb_make(0, 0, 0);

    int strobe_lit = 0, blink_lit = 0, samples = 0;
    for (uint32_t now = 0; now < 20000; now += 3) {
        st.fx = 23;
        render(&ctx, 99, &st, now);
        if (!px_is_black(frame, 0)) strobe_lit++;
        st.fx = 1;
        render(&ctx, 99, &st, now);
        if (!px_is_black(frame, 0)) blink_lit++;
        samples++;
    }
    CHECK(strobe_lit > 0 && strobe_lit < samples / 4, "strobe should be lit rarely, was %d/%d",
          strobe_lit, samples);
    CHECK(blink_lit > samples / 3 && blink_lit < (samples * 2) / 3,
          "blink should be lit about half the time, was %d/%d", blink_lit, samples);
}

/// Police is red and blue and nothing else — the whole point of the effect is that it is recognisable,
/// so a palette leaking into it would be a bug even though it would look fine.
static void police_is_only_red_and_blue(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();
    st.fx = 48;
    st.pal = 8;  // Lava, which must be ignored

    int reds = 0, blues = 0;
    for (uint32_t now = 0; now < 6000; now += 137) {
        render(&ctx, 99, &st, now);
        for (uint16_t i = 0; i < 99; i++) {
            int is_red = frame[i * 3 + 0] == 255 && frame[i * 3 + 1] == 0 && frame[i * 3 + 2] == 0;
            int is_blue = frame[i * 3 + 0] == 0 && frame[i * 3 + 1] == 0 && frame[i * 3 + 2] == 255;
            if (is_red) reds++;
            if (is_blue) blues++;
            if (!is_red && !is_blue) {
                CHECK(0, "Police pixel %u is neither red nor blue at t=%u", i, now);
                break;
            }
        }
    }
    CHECK(reds > 0 && blues > 0, "Police must show both colours");
}

/// Theater lights every third pixel and no others.
static void theater_lights_every_third_pixel(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();
    st.fx = 13;
    st.col = orbit_rgb_make(255, 255, 255);
    st.col2 = orbit_rgb_make(0, 0, 0);

    for (uint32_t now = 0; now < 3000; now += 71) {
        render(&ctx, 99, &st, now);
        int lit = 0;
        for (uint16_t i = 0; i < 99; i++) {
            if (!px_is_black(frame, i)) lit++;
        }
        CHECK(lit == 33, "Theater should light 33 of 99 pixels, lit %d at t=%u", lit, now);
    }
}

/// Scan draws a moving block whose width follows the intensity slider, on a background of `col2`.
static void scan_width_follows_intensity(void)
{
    orbit_node_state_t st = base_state();
    st.fx = 10;
    st.col = orbit_rgb_make(255, 255, 255);
    st.col2 = orbit_rgb_make(0, 0, 0);

    int widths[3];
    static const uint8_t ix[3] = { 0, 128, 255 };
    for (int k = 0; k < 3; k++) {
        orbit_effects_ctx_t ctx;
        orbit_effects_ctx_init(&ctx);
        st.ix = ix[k];
        render(&ctx, 99, &st, 700);
        widths[k] = 0;
        for (uint16_t i = 0; i < 99; i++) {
            if (!px_is_black(frame, i)) widths[k]++;
        }
    }
    CHECK(widths[0] == 1, "at ix=0 the scanner is one pixel wide, was %d", widths[0]);
    CHECK(widths[1] > widths[0], "a higher intensity must widen the scanner (%d then %d)", widths[0],
          widths[1]);
    CHECK(widths[2] > widths[1], "and wider again at ix=255 (%d then %d)", widths[1], widths[2]);
    CHECK(widths[2] < 99, "but never the whole strip, was %d", widths[2]);

    // Android is the two-headed variant; it must light more pixels than the single-headed Scan at the
    // same moment, except where the two heads meet.
    orbit_effects_ctx_t a, b;
    orbit_effects_ctx_init(&a);
    orbit_effects_ctx_init(&b);
    st.ix = 128;
    st.fx = 10;
    render(&a, 99, &st, 700);
    int single = 0;
    for (uint16_t i = 0; i < 99; i++) {
        if (!px_is_black(frame, i)) single++;
    }
    st.fx = 25;
    render(&b, 99, &st, 700);
    int dual = 0;
    for (uint16_t i = 0; i < 99; i++) {
        if (!px_is_black(frame, i)) dual++;
    }
    CHECK(dual > single, "Android is two-headed, so it lights more than Scan (%d vs %d)", dual,
          single);
}

/// The five fading effects must actually reach black. `fadeToBlackBy` uses the non-video scale for
/// exactly this reason: with the video variant every tail settles at 1/255 and the strip never goes
/// out, which reads as a faint permanent glow that no brightness setting removes.
static void fades_reach_black(void)
{
    static const uint8_t fading[] = { 17, 18, 28, 42, 43 };
    for (size_t k = 0; k < sizeof(fading) / sizeof(fading[0]); k++) {
        orbit_effects_ctx_t ctx;
        orbit_effects_ctx_init(&ctx);
        orbit_node_state_t st = base_state();
        st.fx = fading[k];
        st.ix = 0;  // as few new sparks as the effect allows
        st.sx = 0;
        // Twinkle and Fireworks draw their sparks from the palette rather than from `col`, and both
        // still fire occasionally at ix=0. "Primary Color" with a black primary is what makes every
        // one of the five add nothing, so this measures the fade and not the spark rate.
        st.pal = 2;
        st.col = orbit_rgb_make(0, 0, 0);
        st.col2 = orbit_rgb_make(0, 0, 0);

        arena_prepare(99);
        memset(frame, 0xFF, 99 * 3);  // start from full white
        for (int tick = 0; tick < 400; tick++) {
            orbit_effects_render_ctx(&ctx, frame, 99, &st, (uint32_t)(tick * 16));
        }
        int lit = 0;
        for (uint16_t i = 0; i < 99; i++) {
            if (!px_is_black(frame, i)) lit++;
        }
        CHECK(lit == 0, "fx %u should have faded to black, %d pixels still lit", st.fx, lit);
        CHECK(arena_intact(99), "fx %u wrote out of bounds while fading", st.fx);
    }
}

/// Chase adds a head to a fading background rather than clearing the frame, which is what gives it a
/// tail at all. If it filled instead of faded, the previous frame's content would vanish in one tick.
static void chase_fades_rather_than_clears(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();
    st.fx = 28;

    arena_prepare(99);
    memset(frame, 0xFF, 99 * 3);
    orbit_effects_render_ctx(&ctx, frame, 99, &st, 0);

    int dimmed = 0, cleared = 0;
    for (uint16_t i = 0; i < 99; i++) {
        uint8_t v = px_max(frame, i);
        if (v > 0 && v < 255) dimmed++;
        if (v == 0) cleared++;
    }
    CHECK(dimmed > 90, "Chase must dim the previous frame, not replace it (%d dimmed)", dimmed);
    CHECK(cleared == 0, "one 40/255 fade should not black anything out (%d cleared)", cleared);
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Stateful effects
// ──────────────────────────────────────────────────────────────────────────────────────────────────

/// Sunrise must start at night every time it is selected. The Arduino build had an `effectSelected()`
/// hook for this; the port detects the change instead, and this is the test that says the detection
/// works — because the failure is a fifteen-minute ramp resuming halfway, which nobody notices until
/// the alarm goes off into broad daylight.
static void sunrise_restarts_when_it_is_reselected(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();
    st.fx = ORBIT_FX_SUNRISE;
    st.sx = 255;  // ~56 s, so the whole ramp fits in a test

    render(&ctx, 99, &st, 1000);
    uint8_t night_r = frame[0], night_g = frame[1];
    CHECK(night_g < 20, "sunrise starts deep red, green was %u", night_g);
    CHECK(night_r > 0, "and is not black");

    render(&ctx, 99, &st, 1000 + 60000);
    uint8_t dawn_r = frame[0], dawn_g = frame[1], dawn_b = frame[2];
    CHECK(dawn_g > night_g + 100, "after the full ramp it must be much warmer (%u then %u)", night_g,
          dawn_g);
    CHECK(dawn_b > 60, "and reach a warm white rather than staying amber, blue was %u", dawn_b);
    CHECK(dawn_r > 200, "with red still high, was %u", dawn_r);

    // Switch away and back: the ramp must be at night again, not still at dawn.
    st.fx = 0;
    render(&ctx, 99, &st, 1000 + 60001);
    st.fx = ORBIT_FX_SUNRISE;
    render(&ctx, 99, &st, 1000 + 60002);
    CHECK(frame[1] < 20, "reselecting Sunrise must start at night again, green was %u", frame[1]);

    // Halfway is between the two, not at either end.
    orbit_effects_ctx_init(&ctx);
    render(&ctx, 99, &st, 0);
    render(&ctx, 99, &st, 28000);
    CHECK(frame[1] > night_g && frame[1] < dawn_g, "halfway through the ramp is halfway, green %u",
          frame[1]);
}

/// Candle is one shared flicker across the whole strip, not per-pixel noise. A 99-LED loop behind a
/// monitor is a single light source from the wall's point of view.
static void candle_flickers_as_one_light(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();
    st.fx = 88;
    st.col = orbit_rgb_make(255, 160, 0);

    uint8_t lo = 255, hi = 0;
    for (uint32_t now = 0; now < 20000; now += 16) {
        render(&ctx, 99, &st, now);
        uint8_t v = px_max(frame, 0);
        for (uint16_t i = 1; i < 99; i++) {
            if (px_max(frame, i) != v) {
                CHECK(0, "Candle pixel %u differs from pixel 0 at t=%u", i, now);
                break;
            }
        }
        if (v < lo) lo = v;
        if (v > hi) hi = v;
    }
    CHECK(hi > lo, "Candle must actually flicker (%u..%u)", lo, hi);
    CHECK(lo > 0, "and never go out — it is a candle, not a strobe");
}

/// The sparkle family draws from the context's own RNG, so two contexts stay in step with each other
/// and neither depends on what ran before it. This is what makes every other test in this file
/// repeatable.
static void the_random_effects_are_reproducible_per_context(void)
{
    static const uint8_t random_fx[] = { 17, 18, 20, 42, 43, 45 };
    static uint8_t first[MAX_LEDS * 3];

    for (size_t k = 0; k < sizeof(random_fx) / sizeof(random_fx[0]); k++) {
        orbit_node_state_t st = base_state();
        st.fx = random_fx[k];
        st.ix = 220;

        orbit_effects_ctx_t a;
        orbit_effects_ctx_init(&a);
        arena_prepare(99);
        for (int t = 0; t < 30; t++) orbit_effects_render_ctx(&a, frame, 99, &st, (uint32_t)(t * 16));
        memcpy(first, frame, sizeof(first));

        orbit_effects_ctx_t b;
        orbit_effects_ctx_init(&b);
        arena_prepare(99);
        for (int t = 0; t < 30; t++) orbit_effects_render_ctx(&b, frame, 99, &st, (uint32_t)(t * 16));

        CHECK(!frames_differ(first, frame, 99), "fx %u differs between two fresh contexts", st.fx);
    }

    // And a shared context does not: the strip and a hypothetical preview would fight over the
    // sequence if the seed were file-scope, which is the reason it is not.
    orbit_effects_ctx_t shared;
    orbit_effects_ctx_init(&shared);
    orbit_node_state_t st = base_state();
    st.fx = 20;
    st.sx = 255;
    arena_prepare(99);
    for (int t = 0; t < 30; t++) orbit_effects_render_ctx(&shared, frame, 99, &st, (uint32_t)(t * 16));
    memcpy(first, frame, sizeof(first));
    arena_prepare(99);
    for (int t = 0; t < 30; t++) orbit_effects_render_ctx(&shared, frame, 99, &st, (uint32_t)(t * 16));
    CHECK(frames_differ(first, frame, 99), "a shared context must advance its own sequence");
}

/// Room mode has no microphone in this firmware (`orbit_state.h` drops `audio.h`; voice was halted on
/// 2026-08-31). The effects are still listed, so they must render something sane with no input and
/// must respond the moment an input appears.
static void room_mode_is_quiet_until_it_is_fed(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();

    st.fx = ORBIT_FX_ROOM_LEVEL;
    render(&ctx, 99, &st, 1000);
    uint8_t quiet = px_max(frame, 0);
    CHECK(quiet < 40, "a silent room should be dim, was %u", quiet);

    orbit_effects_set_audio_ctx(&ctx, 255, 255, 255, 255);
    render(&ctx, 99, &st, 1000);
    CHECK(px_max(frame, 0) > quiet + 100, "a loud room must be much brighter than a quiet one");

    // Bands: bass to the first third in red, mid to the second in green, treble to the last in blue,
    // matching daemon/src/ambient.rs so the colours mean the same thing on both paths.
    st.fx = ORBIT_FX_ROOM_BANDS;
    orbit_effects_set_audio_ctx(&ctx, 0, 255, 0, 0);
    render(&ctx, 99, &st, 1000);
    CHECK(frame[0 * 3 + 0] > 200, "bass drives the first third red");
    CHECK(px_max(frame, 50) < 40, "with no mid, the second third is dark");
    CHECK(px_max(frame, 90) < 40, "with no treble, the last third is dark");

    orbit_effects_set_audio_ctx(&ctx, 0, 0, 255, 0);
    render(&ctx, 99, &st, 1000);
    CHECK(frame[50 * 3 + 1] > 200, "mid drives the second third green");

    orbit_effects_set_audio_ctx(&ctx, 0, 0, 0, 255);
    render(&ctx, 99, &st, 1000);
    CHECK(frame[90 * 3 + 2] > 200, "treble drives the last third blue");
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Palettes and fallbacks
// ──────────────────────────────────────────────────────────────────────────────────────────────────

static void the_palette_ids_resolve_the_way_the_dropdown_promises(void)
{
    orbit_node_state_t st = base_state();
    st.col = orbit_rgb_make(10, 20, 30);

    // "Primary Color" really is one colour, all sixteen entries.
    st.pal = 2;
    orbit_palette16_t p = orbit_effects_palette(&st, 0);
    for (int i = 0; i < 16; i++) {
        CHECK(p.entries[i].r == 10 && p.entries[i].g == 20 && p.entries[i].b == 30,
              "Primary Color entry %d is not the primary colour", i);
    }

    // "Default" is the rainbow, not the primary colour. A palette-driven effect rendered in one
    // colour looks broken rather than tasteful, and "Primary Color" is one entry away for anyone who
    // wants it.
    st.pal = 0;
    orbit_palette16_t d = orbit_effects_palette(&st, 0);
    int distinct = 0;
    for (int i = 1; i < 16; i++) {
        if (d.entries[i].r != d.entries[0].r || d.entries[i].g != d.entries[0].g ||
            d.entries[i].b != d.entries[0].b) {
            distinct++;
        }
    }
    CHECK(distinct > 10, "Default must be the rainbow, found %d entries differing from the first",
          distinct);

    // An unknown palette id falls back to the same rainbow rather than to black.
    st.pal = 200;
    orbit_palette16_t u = orbit_effects_palette(&st, 0);
    CHECK(memcmp(&u, &d, sizeof(u)) == 0, "an unknown palette id must fall back to Default");

    // "Random Cycle" drifts with the clock and is a single hue at any instant.
    st.pal = 1;
    orbit_palette16_t r0 = orbit_effects_palette(&st, 0);
    orbit_palette16_t r1 = orbit_effects_palette(&st, 20000);
    CHECK(memcmp(&r0, &r1, sizeof(r0)) != 0, "Random Cycle must drift");
    for (int i = 1; i < 16; i++) {
        CHECK(r0.entries[i].r == r0.entries[0].r && r0.entries[i].g == r0.entries[0].g,
              "Random Cycle is one hue at a time");
    }
    CHECK(orbit_effects_palette(NULL, 0).entries[0].r == d.entries[0].r,
          "a null state must not crash the palette lookup");
}

/// An unknown effect id renders Solid, not black. A dark strip after setting an effect is
/// indistinguishable from a crash; a lit strip in the wrong style is obviously a fallback.
static void unknown_effect_ids_fall_back_to_solid(void)
{
    orbit_effects_ctx_t solid_ctx, other_ctx;
    orbit_node_state_t st = base_state();
    st.col = orbit_rgb_make(200, 100, 50);

    static uint8_t solid[MAX_LEDS * 3];
    orbit_effects_ctx_init(&solid_ctx);
    st.fx = 0;
    render(&solid_ctx, 99, &st, 4321);
    memcpy(solid, frame, sizeof(solid));

    for (int id = 0; id <= 255; id++) {
        if (orbit_fx_exists((uint8_t)id)) continue;
        orbit_effects_ctx_init(&other_ctx);
        st.fx = (uint8_t)id;
        render(&other_ctx, 99, &st, 4321);
        if (frames_differ(solid, frame, 99)) {
            CHECK(0, "unknown id %d did not render Solid", id);
            break;
        }
    }
    checks++;
}

/// Solid is the one effect that must ignore everything except `col` — it is what `orbit_led.c`'s
/// placeholder renders today and what an unknown id falls back to, so a Solid that drifted with the
/// palette or the clock would make both of those subtly wrong.
static void solid_ignores_everything_but_the_colour(void)
{
    orbit_effects_ctx_t ctx;
    orbit_effects_ctx_init(&ctx);
    orbit_node_state_t st = base_state();
    st.fx = 0;
    st.col = orbit_rgb_make(1, 2, 3);

    for (int pal = 0; pal < 13; pal++) {
        st.pal = (uint8_t)pal;
        st.sx = (uint8_t)(pal * 19);
        st.ix = (uint8_t)(255 - pal * 19);
        render(&ctx, 99, &st, (uint32_t)(pal * 7919));
        for (uint16_t i = 0; i < 99; i++) {
            if (frame[i * 3 + 0] != 1 || frame[i * 3 + 1] != 2 || frame[i * 3 + 2] != 3) {
                CHECK(0, "Solid pixel %u is not col with pal=%d", i, pal);
                break;
            }
        }
    }
    checks++;
}

int main(void)
{
    the_effect_table_is_a_contract();
    inoise8_matches_fastled();
    the_lcg_matches_fastled();
    bounded_random_stays_in_bounds();

    every_effect_renders_inside_the_frame();
    a_short_strip_does_not_touch_the_rest();
    degenerate_arguments_are_no_ops();

    the_pure_effects_are_pure();
    the_static_effects_hold_still();
    the_moving_effects_move();
    speed_zero_is_slow_and_not_frozen();

    the_comet_tail_never_flares();

    gradient_spans_both_colours();
    saw_is_a_single_ramp();
    loading_only_ever_fills();
    strobe_is_mostly_dark();
    police_is_only_red_and_blue();
    theater_lights_every_third_pixel();
    scan_width_follows_intensity();
    fades_reach_black();
    chase_fades_rather_than_clears();

    sunrise_restarts_when_it_is_reselected();
    candle_flickers_as_one_light();
    the_random_effects_are_reproducible_per_context();
    room_mode_is_quiet_until_it_is_fed();

    the_palette_ids_resolve_the_way_the_dropdown_promises();
    unknown_effect_ids_fall_back_to_solid();
    solid_ignores_everything_but_the_colour();

    if (failures == 0) {
        printf("  all orbit_effects tests passed (%d checks)\n", checks);
        return 0;
    }
    printf("  %d of %d check(s) failed\n", failures, checks);
    return 1;
}
