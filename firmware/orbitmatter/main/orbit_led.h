// The render path: one frame buffer, one push per tick, and the power limiter in between.
//
// ── What replaces FastLED, and what does not ──────────────────────────────────────────────────────
//
// `espressif/led_strip` (3.0.3, RMT backend) drives the wire. It is a strictly smaller thing than
// FastLED: it sets pixels and pushes them, and that is all. Three FastLED behaviours the old firmware
// relied on therefore had to be rebuilt or consciously dropped:
//
//   * **The power limiter** — rebuilt, in `orbit_power.c`, and tested. Dropping it silently would
//     brown out the C3's radio on a white frame; see that file for why the symptom is a network fault.
//   * **Colour order** — handed to the driver (`LED_STRIP_COLOR_COMPONENT_FMT_GRB`) rather than kept
//     in our buffer, so GRB never leaks into `/json/state`.
//   * **Temporal dithering** — deliberately *not* rebuilt. The Arduino build turned it off on purpose:
//     it trades flicker for low-brightness resolution and only works at a very steady frame rate,
//     which this core does not have. There is even less reason to want it here, with Matter's stack
//     also competing for the CPU.
//
// ── Ownership, which is new ───────────────────────────────────────────────────────────────────────
//
// On the ESP8266 build one loop owned the strip. Here several tasks want it — the HTTP worker, the
// realtime UDP listener, the encoder, Matter — so the frame buffer is owned by the render task alone
// and everyone else changes *intent* through `orbit_state.h`. Nothing outside this module writes
// pixels except through `orbit_led_submit_frame`, which exists for the ambient stream and takes a
// whole frame at once rather than pixel by pixel.

#pragma once

#include <stdbool.h>
#include <stdint.h>

#include "esp_err.h"
#include "orbit_state.h"

#ifdef __cplusplus
extern "C" {
#endif

/// Bring up the RMT channel and start the render task.
///
/// **Call after commissioning, not from `app_main`.** The frame buffer plus the driver's own RMT
/// buffers are a few kilobytes, and free heap at bootup is only ~36 KiB; it reaches ~102-112 KiB once
/// BLE is released. Idempotent.
esp_err_t orbit_led_start(void);

/// Hand the render task a complete frame, for the realtime ambient stream.
///
/// Copied, not borrowed — the caller's buffer is usually a UDP packet that is about to be recycled.
/// `count` above the strip length is truncated rather than refused: a sender that thinks the strip is
/// longer should light the part that exists rather than nothing at all.
///
/// Ignored when `lor` says the stream does not own the strip; the counter behind
/// `orbit_realtime_get().frames_overridden` moves instead, because "the daemon is streaming and the
/// strip is ignoring it" is otherwise invisible and is the most confusing state this firmware has.
void orbit_led_submit_frame(const orbit_rgb_t *pixels, uint16_t count);

/// The brightness actually being sent to the strip, after the power limiter.
///
/// Differs from `state.bri` whenever a frame has been dimmed to fit the supply. Exposed so the status
/// API can show the difference — a user who sets 255 and measures 210 should be able to find out why
/// without reading the firmware.
uint8_t orbit_led_actual_brightness(void);

/// Milliamps the last rendered frame was estimated to draw.
uint32_t orbit_led_last_draw_ma(void);

#ifdef __cplusplus
}
#endif
