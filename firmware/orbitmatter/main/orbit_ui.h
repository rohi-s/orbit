// The knob and the button — the controls that still work with the laptop off.
//
// Ported from `orbitnode/ORBITNODE_v0.1/ui.h`, which records what the hardware already is:
//
//     The mic and rotary encoder already exist on the PCB (INMP441 on GPIO 4/5/6, encoder on
//     GPIO 0/1/7). WLED uses only the encoder's *button*; the rotation is wired and unused.
//
// ── The gestures, unchanged from the Arduino build ────────────────────────────────────────────────
//
//   * **Short press** — on/off. `docs/bias-lighting-setup-documentation.md` records what the user's
//     fingers already know: "Single press → on/off." It fires on release and must feel instant, which
//     is why there is no double-click gesture anywhere here — detecting one means waiting to see if a
//     second arrives, and that wait would land on the one gesture that cannot afford it.
//   * **Long press** — next colour. WLED cycled colour *and* brightness on a long press; brightness
//     has moved to the knob, where it belongs. It fires while still held rather than on release, so
//     the colour changes under the finger; waiting for release makes a long press feel like it did
//     not register.
//   * **Turn** — brightness.
//   * **Turn while holding** — effect. The one combination available without adding a control.
//
// ── Why GPIO interrupts and not PCNT ──────────────────────────────────────────────────────────────
//
// ESP-IDF's `pulse_cnt` driver was the first choice and it is not available: **the ESP32-C3 has no
// PCNT peripheral.** `components/soc/esp32c3/include/soc/soc_caps.h` has no `SOC_PCNT_SUPPORTED` at
// all (the ESP32 header defines it at line 77), and `esp_driver_pcnt` compiles to nothing without it.
// So the choice was made by the silicon, not by preference.
//
// That leaves the Arduino build's approach, which is the right one anyway and for a reason worth
// keeping: polling would have to happen at least twice per quadrature edge to avoid losing counts, and
// a deliberate flick of an EC11 easily produces edges closer together than the 16 ms render tick. The
// symptom of losing them is a knob that feels like it slips — worse than a knob that does nothing,
// because a dead knob reads as a broken part and a slipping one reads as bad software.
//
// The C3's per-pin glitch filter (`SOC_GPIO_SUPPORT_PIN_GLITCH_FILTER`) is deliberately not used: it
// suppresses pulses of about two IO-MUX clocks, tens of nanoseconds, and EC11 contact bounce is
// milliseconds. It would cost a peripheral and remove nothing that bounces.
//
// ── What is pure, and why that is the interesting part ────────────────────────────────────────────
//
// The quadrature decode, the detent accumulator, the button state machine and the three arithmetic
// steps (brightness clamp, effect wrap, swatch lookup) are pure functions with no GPIO and no
// FreeRTOS, tested in `test/test_orbit_protocol.c`. What is left underneath them — two interrupts and
// a 10 ms poll — is thin enough to read.
//
// This is not theoretical caution. `CLAUDE.md` records that `android/app/src/test/` exists "because a
// slider bug read fine and behaved terribly", and a debounce window is the same shape of bug: bounce
// and direction reversal are invisible in review and obvious on a bench.

#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "orbit_state.h"

#ifdef __cplusplus
extern "C" {
#endif

// ── The encoder ───────────────────────────────────────────────────────────────────────────────────

/// Accumulated quadrature state. One instance, owned by the ISR and drained by the poll task.
typedef struct {
    /// The last `(a << 1) | b` seen, in the *logical* orientation — pulled up and inverted if the
    /// contacts are active-low, so the transition table never has to know about the wiring.
    uint8_t prev;
    /// Quadrature steps seen but not yet handed out as whole detents. Signed: a reversal subtracts.
    int32_t raw;
} orbit_encoder_t;

/// Seed `prev` from the pins' resting state. Without this the first edge after boot is decoded against
/// a `prev` of 0 and can invent a count in either direction.
void orbit_encoder_init(orbit_encoder_t *enc, uint8_t a, uint8_t b);

/// Fold one edge in. Returns -1, 0 or +1 — the same value that was added to `enc->raw`.
///
/// `a` and `b` are logical levels (nonzero = the contact is closed), so the caller inverts for
/// active-low wiring before calling.
int8_t orbit_encoder_edge(orbit_encoder_t *enc, uint8_t a, uint8_t b);

/// Whole detents since the last call, leaving the remainder behind.
///
/// `ORBIT_ENCODER_STEPS_PER_DETENT` quadrature steps make one click of an EC11. The remainder is
/// deliberately *kept* rather than discarded, so a slow turn eventually counts instead of being
/// rounded away one edge at a time.
int32_t orbit_encoder_take_detents(orbit_encoder_t *enc);

// ── The button ────────────────────────────────────────────────────────────────────────────────────

typedef enum {
    ORBIT_BUTTON_NONE = 0,
    ORBIT_BUTTON_SHORT_PRESS, ///< released without having become a long press or a modifier
    ORBIT_BUTTON_LONG_PRESS,  ///< held past `ORBIT_BUTTON_LONG_PRESS_MS`, reported while still held
} orbit_button_event_t;

typedef struct {
    bool down;             ///< the debounced level
    uint32_t changed_ms;   ///< when `down` last changed; also the long-press timer's origin
    bool long_fired;       ///< a long press was already reported for this hold
    bool consumed;         ///< the knob was turned while held, so the release must do nothing
} orbit_button_t;

/// Start from "not pressed" at `now_ms`.
void orbit_button_init(orbit_button_t *btn, uint32_t now_ms);

/// One poll. `pressed` is the debounced-*input* level, already inverted for the active-low wiring.
///
/// At most one event per call, which is all that can happen: a release and a long press are mutually
/// exclusive by construction.
orbit_button_event_t orbit_button_poll(orbit_button_t *btn, bool pressed, uint32_t now_ms);

/// Mark the current hold as a modifier for the knob.
///
/// Without this, every effect change would be followed by the strip switching off, because releasing
/// the button after turning the knob would look exactly like a short press.
void orbit_button_consume(orbit_button_t *btn);

/// Whether the button is held, for deciding what a turn means.
bool orbit_button_down(const orbit_button_t *btn);

// ── What a turn or a press actually changes ───────────────────────────────────────────────────────

/// The twelve swatches the phone app offers, `WLED_SWATCHES` in `WledApi.kt`. Shared deliberately: if
/// the button walked a different list from the app, "the colour I get from the knob" and "the colour I
/// get from the phone" would be two vocabularies for one strip. The app's own comment — "WLED itself
/// has no presets saved on this device" — means this is the only preset list that has ever existed
/// here.
#define ORBIT_UI_SWATCH_COUNT 12
orbit_rgb_t orbit_ui_swatch(uint8_t index);

/// Effects the button+knob combination walks, in order. A short list on purpose: this is the "laptop
/// is off, I want the strip to do something else" control, not a browser for thirty effects.
///
/// Two entries from the Arduino list are **dropped**, not forgotten: `FX_ORBIT_ROOM_LEVEL` and
/// `FX_ORBIT_ROOM_BANDS` were the mic effects, and `orbit_state.h` records that "`audio.h` and the
/// `MIC_*` configuration are dropped too — voice is halted, and the RAM matters here in a way it did
/// not before". A knob position that selects an effect the firmware cannot render would look like a
/// dead spot in the list.
#define ORBIT_UI_EFFECT_COUNT 6
uint8_t orbit_ui_effect_id(uint8_t index);

/// Brightness after `detents` clicks.
///
/// Floors at 1 rather than 0. Zero is indistinguishable from off, and a knob that turns the strip off
/// at one end but cannot turn it back on is a trap — off is the button's job.
uint8_t orbit_ui_brightness_after(uint8_t bri, int32_t detents);

/// Effect *index* (not id) after `detents` clicks, wrapping in both directions.
uint8_t orbit_ui_effect_index_after(uint8_t index, int32_t detents, uint8_t count);

/// Swatch index after one long press.
uint8_t orbit_ui_swatch_index_after(uint8_t index);

// ── The plumbing ──────────────────────────────────────────────────────────────────────────────────

#ifdef ESP_PLATFORM

#include "esp_err.h"

/// Configure GPIO 0/1/7, hook the encoder interrupts and start the 10 ms poll task. Idempotent.
///
/// **Call after commissioning**, with `orbit_led_start` — the same heap argument. None of GPIO 0, 1
/// or 7 is a strapping pin on the C3 (those are 2, 8 and 9), so holding the button or the knob at a
/// detent during a reset cannot change the boot mode.
esp_err_t orbit_ui_start(void);

#endif  // ESP_PLATFORM

#ifdef __cplusplus
}
#endif
