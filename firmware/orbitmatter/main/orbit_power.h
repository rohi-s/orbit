// Keeping the strip inside the supply's budget. Pure C, no ESP headers, so it can be tested natively.
//
// ── Why this has to exist at all ──────────────────────────────────────────────────────────────────
//
// FastLED did this for us, in one line:
//
//     FastLED.setMaxPowerInVoltsAndMilliamps(LED_VOLTS, LED_MILLIAMPS_BUDGET);   // 5 V, 4500 mA
//
// `espressif/led_strip` has no equivalent, so dropping FastLED silently drops the limiter with it —
// and the original's comment explains exactly what that costs:
//
//     99 LEDs at full white would ask for 5445 mA. Exceeding the supply on this board does not merely
//     dim the strip — it browns out the C3 that is holding the Wi-Fi link and the OTA listener, so the
//     failure looks like a network fault rather than a power one.
//
// A firmware that browns out its own radio whenever somebody picks white at full brightness would be
// blamed on the router for a week. This is the one piece of the port where getting it wrong damages
// nothing but wastes the most time, so it is separated out and tested rather than inlined and trusted.
//
// ── The model ─────────────────────────────────────────────────────────────────────────────────────
//
// 55 mA per LED at full white, the figure WLED was configured with on this strip and the one the
// original comment quotes. Split evenly across the three channels, so a channel at 255 is 55/3 mA and
// a pixel's draw is proportional to `r + g + b`. FastLED itself uses slightly different per-channel
// coefficients (red, green and blue LEDs are not equally efficient); that refinement is deliberately
// not copied, because the budget it feeds is a safety margin rather than a measurement, and an even
// split is the conservative direction for white — which is the case that actually overruns.
//
// Idle draw is counted too: an addressable LED's controller sips current even when its LED is dark, so
// a long strip showing black is not free. `ORBIT_LED_IDLE_MA_X100` is that, in hundredths of a mA, to
// stay in integer arithmetic.

#pragma once

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// Milliamps one LED draws at full white. WLED's figure for this strip.
#define ORBIT_LED_MA_FULL_WHITE 55

/// Quiescent draw per LED, in hundredths of a milliamp (1.00 mA). Integer maths throughout: a float
/// here would be the only floating point in the render path, for a number that is an estimate anyway.
#define ORBIT_LED_IDLE_MA_X100 100

/// The brightness that keeps `frame` inside `budget_ma`, given the brightness that was wanted.
///
/// Returns `wanted` unchanged when the frame already fits — the common case, and it must not dim a
/// frame that was never going to overrun. Otherwise returns the largest brightness that does fit,
/// which may be 0 if even the strip's idle draw exceeds the budget (a misconfiguration, but it should
/// clamp rather than wrap).
///
/// `frame` is `count` pixels of r,g,b at full scale — the colours *before* brightness is applied,
/// which is the order FastLED uses and the only order that lets this answer the question at all.
uint8_t orbit_power_limit(const uint8_t *frame_rgb, uint16_t count, uint8_t wanted, uint32_t budget_ma);

/// What `frame` would draw at `brightness`, in milliamps. Exposed for the status API and for tests.
uint32_t orbit_power_estimate_ma(const uint8_t *frame_rgb, uint16_t count, uint8_t brightness);

#ifdef __cplusplus
}
#endif
