// ─────────────────────────────────────────────────────────────────────────────
// ui.h — the button and the rotary encoder. The controls that work with the laptop off.
//
// ## The encoder is new capability, not new hardware
//
// docs/archive/TASKS.md, from the 18 Aug home testing session: "The mic and rotary encoder already
// exist on the PCB (INMP441 on GPIO 4/5/6, encoder on GPIO 0/1/7). WLED uses only the
// encoder's *button*; the rotation is wired and unused."
//
// So the knob has been physically turnable and functionally dead this whole time. Reading it
// costs two interrupts and no soldering, which is why it is in v0.1 rather than deferred to
// Phase 8 with the on-screen dial overlay it eventually wants.
//
// ## Why the button keeps WLED's behaviour
//
// docs/bias-lighting-setup-documentation.md records what the user's fingers already know:
// "Single press → on/off. Long press → cycles color / brightness." Short press stays exactly
// that. Long press becomes *colour only*, because brightness has moved to the knob, where it
// belongs — cycling brightness with a long press was a workaround for not reading the encoder.
//
// Holding the button while turning changes effect. It is the one combination available
// without adding a control, and it costs the single press no latency — which a double-click
// gesture would, since detecting one means waiting to see if a second arrives, and on/off is
// the gesture that must feel instant.
// ─────────────────────────────────────────────────────────────────────────────
#pragma once

#include <Arduino.h>
#include "config.h"
#include "state.h"
#include "effects.h"

// The same twelve swatches the phone app offers, copied from WLED_SWATCHES in
// legacy/roomcontrol-android/.../WledApi.kt. Shared deliberately: if the button walked a
// different list from the app, "the colour I get from the knob" and "the colour I get from
// the phone" would be two different vocabularies for one strip.
//
// The app's own comment on this list is worth keeping in mind — "WLED itself has no presets
// saved on this device" — so this is the only preset list that has ever existed here.
static const uint32_t BUTTON_SWATCHES[] = {
  0xFFA000,  // Warm
  0xFFFFFF,  // White
  0xFF0000,  // Red
  0xFF5000,  // Orange
  0xFFFF00,  // Yellow
  0xFFC828,  // Gold
  0xB4FF00,  // Lime
  0x00FF3C,  // Green
  0x00C8FF,  // Cyan
  0x003CFF,  // Blue
  0xAA00FF,  // Purple
  0xFF0082,  // Pink
};
static const uint8_t SWATCH_COUNT = sizeof(BUTTON_SWATCHES) / sizeof(BUTTON_SWATCHES[0]);
static uint8_t swatchIndex = 0;

// Effects the button+knob combination walks. A short list on purpose: this is the "laptop is
// off, I want the strip to do something else" control, not a browser for thirty effects.
static const uint8_t BUTTON_EFFECTS[] = {
  0,                      // Solid
  2,                      // Breathe
  9,                      // Rainbow
  88,                     // Candle
  45,                     // Fire Flicker
  70,                     // Noise
  FX_ORBIT_ROOM_LEVEL,    // room audio, the reason the mic is on the board
  FX_ORBIT_ROOM_BANDS,
};
static const uint8_t BUTTON_EFFECT_COUNT = sizeof(BUTTON_EFFECTS) / sizeof(BUTTON_EFFECTS[0]);
static uint8_t buttonEffectIndex = 0;

// ── Encoder ─────────────────────────────────────────────────────────────────
//
// Quadrature decoded in an ISR with a transition table rather than polled.
//
// Polling would have to happen at least twice per quadrature edge to avoid losing counts. The
// render loop runs at ~60 Hz (RENDER_INTERVAL_MS = 16), and a deliberate flick of an EC11 can
// easily produce edges faster than 8 ms apart — the symptom is a knob that feels like it
// slips, which is worse than a knob that does nothing because it reads as a broken part.
//
// The table is indexed by (previous state << 2) | current state and yields -1, 0 or +1. The
// zeros are the illegal transitions — both bits changing at once, which means an edge was
// missed — and returning 0 for them is what makes contact bounce cost a count rather than
// invent one in the wrong direction.
static const int8_t ENCODER_TABLE[16] = {
  0, -1, 1, 0,
  1, 0, 0, -1,
  -1, 0, 0, 1,
  0, 1, -1, 0
};

static volatile int32_t encoderRaw = 0;
static volatile uint8_t encoderPrev = 0;

static void IRAM_ATTR encoderIsr() {
  uint8_t a = digitalRead(ENCODER_A_PIN);
  uint8_t b = digitalRead(ENCODER_B_PIN);
#if ENCODER_ACTIVE_LOW
  // Pull-ups mean a closed contact reads LOW. Inverting here keeps the transition table in
  // the conventional orientation, so a wiring assumption does not become an unreadable table.
  a = !a;
  b = !b;
#endif
  uint8_t curr = (uint8_t)((a << 1) | b);
  encoderRaw += ENCODER_TABLE[(encoderPrev << 2) | curr];
  encoderPrev = curr;
}

// ── Button ──────────────────────────────────────────────────────────────────

static bool buttonDown = false;
static uint32_t buttonChangedMs = 0;
static bool longPressFired = false;
// Set when the button was used as a modifier for the knob, so releasing it does not also
// perform the press action. Without this, every effect change would be followed by the strip
// switching off.
static bool buttonConsumed = false;

void setupUi() {
  pinMode(ENCODER_A_PIN, INPUT_PULLUP);
  pinMode(ENCODER_B_PIN, INPUT_PULLUP);
  pinMode(BUTTON_PIN, INPUT_PULLUP);

  uint8_t a = digitalRead(ENCODER_A_PIN);
  uint8_t b = digitalRead(ENCODER_B_PIN);
#if ENCODER_ACTIVE_LOW
  a = !a;
  b = !b;
#endif
  encoderPrev = (uint8_t)((a << 1) | b);

  attachInterrupt(digitalPinToInterrupt(ENCODER_A_PIN), encoderIsr, CHANGE);
  attachInterrupt(digitalPinToInterrupt(ENCODER_B_PIN), encoderIsr, CHANGE);
}

static void applyBrightnessDelta(int32_t detents) {
  int32_t target = (int32_t)state.bri + detents * ENCODER_BRIGHTNESS_STEP;
  // Floor at 1 rather than 0. Zero is indistinguishable from off, and a knob that turns the
  // strip off at one end but cannot turn it back on is a trap — off is the button's job.
  if (target < 1) target = 1;
  if (target > 255) target = 255;
  state.bri = (uint8_t)target;

  // Turning the knob wakes the strip. Adjusting the brightness of something that is off is a
  // request to see the result.
  if (!state.on && detents > 0) setPower(true);
}

static void applyEffectDelta(int32_t detents) {
  int32_t idx = (int32_t)buttonEffectIndex + detents;
  while (idx < 0) idx += BUTTON_EFFECT_COUNT;
  buttonEffectIndex = (uint8_t)(idx % BUTTON_EFFECT_COUNT);
  state.fx = BUTTON_EFFECTS[buttonEffectIndex];
  effectSelected(state.fx);
}

static void nextSwatch() {
  swatchIndex = (uint8_t)((swatchIndex + 1) % SWATCH_COUNT);
  uint32_t c = BUTTON_SWATCHES[swatchIndex];
  state.col = CRGB((c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF);
  // Through the funnel, so a long press that wakes the strip sparkles like every other way of
  // switching it on. A no-op when it is already on, which is the common case here.
  setPower(true);
}

void pollUi(uint32_t now) {
  // ── Encoder ──
  // Read and clear atomically. `noInterrupts()` around two words is cheaper than a mutex and
  // this is the only reader.
  noInterrupts();
  int32_t raw = encoderRaw;
  encoderRaw = 0;
  interrupts();

  if (raw != 0) {
    // Whole detents only; the remainder is pushed back so a slow turn still eventually counts
    // rather than being rounded away one edge at a time.
    int32_t detents = raw / ENCODER_STEPS_PER_DETENT;
    int32_t remainder = raw % ENCODER_STEPS_PER_DETENT;
    if (remainder != 0) {
      noInterrupts();
      encoderRaw += remainder;
      interrupts();
    }
    if (detents != 0) {
      if (buttonDown) {
        applyEffectDelta(detents);
        buttonConsumed = true;
      } else {
        applyBrightnessDelta(detents);
      }
    }
  }

  // ── Button ──
  bool pressed = (digitalRead(BUTTON_PIN) == LOW);  // active low, see ENCODER_ACTIVE_LOW note
  if (pressed != buttonDown) {
    if ((now - buttonChangedMs) < BUTTON_DEBOUNCE_MS) return;
    buttonChangedMs = now;
    buttonDown = pressed;

    if (pressed) {
      longPressFired = false;
      buttonConsumed = false;
    } else if (!longPressFired && !buttonConsumed) {
      setPower(!state.on);
    }
    return;
  }

  // Long press fires while still held, not on release, so the colour changes under the
  // finger. Waiting for release makes a long press feel like it did not register.
  if (buttonDown && !longPressFired && !buttonConsumed
      && (now - buttonChangedMs) >= BUTTON_LONG_PRESS_MS) {
    longPressFired = true;
    nextSwatch();
  }
}
