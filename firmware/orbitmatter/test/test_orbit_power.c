// Native tests for the power limiter. Build and run:
//
//     cc -Wall -Wextra -Werror -I../main -o /tmp/tp test_orbit_power.c ../main/orbit_power.c && /tmp/tp
//
// This is the module whose failure mode is a brownout of the radio, reported by everyone involved as a
// Wi-Fi problem. The numbers below come from the original firmware's own comment — 99 LEDs, 55 mA each
// at full white, 5445 mA wanted against a 4500 mA budget — rather than from this implementation.

#include <stdio.h>
#include <string.h>

#include "orbit_power.h"

#define LEDS 99
#define BUDGET 4500

static int failures;
static uint8_t frame[LEDS * 3];

#define CHECK(cond, ...)                                     \
    do {                                                     \
        if (!(cond)) {                                       \
            printf("  FAIL %s:%d — ", __func__, __LINE__);   \
            printf(__VA_ARGS__);                             \
            printf("\n");                                    \
            failures++;                                      \
        }                                                    \
    } while (0)

static void fill(uint8_t r, uint8_t g, uint8_t b)
{
    for (int i = 0; i < LEDS; i++) {
        frame[i * 3 + 0] = r;
        frame[i * 3 + 1] = g;
        frame[i * 3 + 2] = b;
    }
}

/// The number the original comment states: 99 LEDs at full white ask for about 5445 mA. Allow the
/// idle-current term on top, but the lit figure must be the documented one.
static void full_white_asks_for_the_documented_current(void)
{
    fill(255, 255, 255);
    uint32_t ma = orbit_power_estimate_ma(frame, LEDS, 255);
    uint32_t lit = LEDS * ORBIT_LED_MA_FULL_WHITE;  // 5445
    CHECK(ma >= lit && ma <= lit + LEDS + 1, "full white should be ~%u mA (+idle), got %u", lit, ma);
}

/// **The case this module exists for.** Full white at full brightness must come back dimmed.
static void full_white_is_limited(void)
{
    fill(255, 255, 255);
    uint8_t safe = orbit_power_limit(frame, LEDS, 255, BUDGET);
    CHECK(safe < 255, "full white at 255 must be limited, got %u", safe);
    CHECK(orbit_power_estimate_ma(frame, LEDS, safe) <= BUDGET,
          "the limited brightness must actually fit the budget, draws %u mA",
          orbit_power_estimate_ma(frame, LEDS, safe));
    // And it must not over-correct into uselessness — the overrun is only ~20%.
    CHECK(safe > 180, "limiting should be gentle for a 21%% overrun, got %u", safe);
}

/// A frame that fits must pass through **untouched**. A limiter that dims everything slightly would be
/// invisible in review and would quietly darken the whole product.
static void a_frame_that_fits_is_not_dimmed(void)
{
    fill(255, 160, 0);  // "Warm", the app's default swatch
    uint8_t safe = orbit_power_limit(frame, LEDS, 255, BUDGET);
    uint32_t ma = orbit_power_estimate_ma(frame, LEDS, 255);
    CHECK(ma <= BUDGET, "warm at full should fit in the budget (%u mA)", ma);
    CHECK(safe == 255, "a frame that fits must not be dimmed, got %u", safe);

    fill(0, 0, 0);
    CHECK(orbit_power_limit(frame, LEDS, 255, BUDGET) == 255, "black must never be dimmed");

    fill(64, 64, 64);
    CHECK(orbit_power_limit(frame, LEDS, 255, BUDGET) == 255, "a quarter-white frame fits");
}

/// Dark frames cost the controllers' idle draw, not nothing.
static void black_still_costs_the_controllers(void)
{
    fill(0, 0, 0);
    uint32_t ma = orbit_power_estimate_ma(frame, LEDS, 255);
    CHECK(ma > 0, "a dark strip is not free");
    CHECK(ma < 200, "but it should be small, got %u mA", ma);
}

/// Lower requested brightness scales the draw, and the limiter is monotonic in it.
static void draw_scales_with_brightness(void)
{
    fill(255, 255, 255);
    uint32_t full = orbit_power_estimate_ma(frame, LEDS, 255);
    uint32_t half = orbit_power_estimate_ma(frame, LEDS, 128);
    CHECK(half < full, "half brightness must draw less");
    CHECK(half > full / 3, "and not absurdly less, got %u vs %u", half, full);

    uint8_t prev = 0;
    for (int b = 0; b <= 255; b += 5) {
        uint8_t safe = orbit_power_limit(frame, LEDS, (uint8_t)b, BUDGET);
        CHECK(safe >= prev, "limit must not decrease as wanted rises (%d -> %u after %u)", b, safe, prev);
        prev = safe;
    }
}

/// A brightness already low enough is returned unchanged even on a white frame.
static void a_dim_white_frame_passes_through(void)
{
    fill(255, 255, 255);
    CHECK(orbit_power_limit(frame, LEDS, 100, BUDGET) == 100,
          "dim white already fits and must not be touched");
}

/// Degenerate inputs must clamp rather than wrap. Underflow here would return a huge brightness on the
/// exact frame that was already over budget — the one direction that could damage something.
static void degenerate_input_clamps(void)
{
    fill(255, 255, 255);
    CHECK(orbit_power_limit(frame, LEDS, 255, 0) == 0, "a zero budget permits nothing");
    CHECK(orbit_power_limit(frame, LEDS, 255, 50) == 0,
          "a budget under the idle draw must clamp to 0, not wrap");
    CHECK(orbit_power_limit(NULL, LEDS, 200, BUDGET) == 200, "a null frame must not crash");
    CHECK(orbit_power_limit(frame, 0, 200, BUDGET) == 200, "an empty strip must not crash");
    CHECK(orbit_power_estimate_ma(NULL, LEDS, 255) == 0, "a null frame estimates 0");
    CHECK(orbit_power_limit(frame, LEDS, 0, BUDGET) == 0, "zero wanted stays zero");
}

/// A single lit pixel is nowhere near the budget — guards against summing the frame wrongly, which
/// would limit constantly and dim everything.
static void one_pixel_is_cheap(void)
{
    memset(frame, 0, sizeof(frame));
    frame[0] = frame[1] = frame[2] = 255;
    uint32_t ma = orbit_power_estimate_ma(frame, LEDS, 255);
    CHECK(ma < 200, "one white pixel plus idle should be small, got %u mA", ma);
    CHECK(orbit_power_limit(frame, LEDS, 255, BUDGET) == 255, "one pixel must not trigger limiting");
}

int main(void)
{
    full_white_asks_for_the_documented_current();
    full_white_is_limited();
    a_frame_that_fits_is_not_dimmed();
    black_still_costs_the_controllers();
    draw_scales_with_brightness();
    a_dim_white_frame_passes_through();
    degenerate_input_clamps();
    one_pixel_is_cheap();

    if (failures == 0) {
        printf("  all orbit_power tests passed\n");
        return 0;
    }
    printf("  %d check(s) failed\n", failures);
    return 1;
}
