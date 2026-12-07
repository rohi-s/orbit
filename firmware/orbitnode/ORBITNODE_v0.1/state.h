// ─────────────────────────────────────────────────────────────────────────────
// state.h — the one copy of "what should the strip be showing", and the pixel buffer.
//
// There are two sources of truth on purpose, and the whole firmware is arranged around
// which one wins:
//
//   * `state`    — the local intent: on/off, brightness, effect, colour. Survives the
//                  laptop being off. This is what the strip shows when nothing is
//                  streaming, and it is what the button, the encoder and the JSON API move.
//   * `realtime` — a stream of pixels from the daemon, valid only while it keeps arriving.
//
// The rule is WLED's, kept deliberately: realtime data outranks the local intent for as long
// as it keeps coming, then the strip returns to the local intent by itself. That property is
// load-bearing for the daemon, which relies on it to release the strip without saving state —
// daemon/src/integration/wled.rs, `clear()`: "Deliberately does nothing but stop sending."
// A crashed daemon therefore cannot leave the strip stuck, and this firmware must not break
// that by, say, latching the last realtime frame.
// ─────────────────────────────────────────────────────────────────────────────
#pragma once

#include <FastLED.h>
#include <IPAddress.h>
#include "config.h"

// ── Local intent ────────────────────────────────────────────────────────────

struct NodeState {
  bool on = true;
  uint8_t bri = DEFAULT_BRIGHTNESS;

  // WLED segment fields, named as WLED names them because they go out over /json/state
  // verbatim and the Android app deserialises them by name (WledSeg in WledApi.kt).
  uint8_t fx = 0;    // effect id      — see effects.h
  uint8_t sx = 128;  // effect speed
  uint8_t ix = 128;  // effect intensity
  uint8_t pal = 0;   // palette id

  // Primary and secondary colour. The app's swatch list sends only the primary; effects
  // that want a background use the secondary.
  CRGB col = CRGB(255, 160, 0);  // "Warm", the app's first swatch and its fallback
  CRGB col2 = CRGB(0, 0, 0);

  // Live override, WLED semantics exactly:
  //   0 — realtime data wins (the default, and what the daemon assumes)
  //   1 — ignore realtime until the stream stops, then fall back to 0
  //   2 — ignore realtime until reboot
  //
  // This field is why the user's existing app works at all during ambient playback. The
  // comment in WledApi.kt: "While HyperHDR streams pixels, WLED ignores its own state, so
  // every control here would look broken. Mode 1 takes control back until the stream stops."
  // docs/archive/TASKS.md is blunter about the failure it produces — a direct write with lor = 0 is
  // "accepted, stored, and invisible — worse than failing, because it looks like it worked."
  uint8_t lor = 0;
};

// ── Realtime stream ─────────────────────────────────────────────────────────

struct RealtimeState {
  bool active = false;
  uint32_t lastPacketMs = 0;

  // Hold time requested by the packet, already converted to ms and grace-padded.
  // HOLD_INDEFINITE means the sender asked to keep the strip until told otherwise.
  static const uint32_t HOLD_INDEFINITE = 0xFFFFFFFFUL;
  uint32_t holdMs = 0;

  IPAddress sourceIp;
  const char* protoName = "";

  uint32_t frames = 0;
  uint32_t framesDropped = 0;

  // Set when a packet was understood but suppressed by `lor`. Reported through the API
  // because "the daemon is streaming and the strip is ignoring it" is otherwise invisible,
  // and it is the single most confusing state this firmware can be in.
  uint32_t framesOverridden = 0;
};

// ── Globals ─────────────────────────────────────────────────────────────────
//
// Plain globals rather than a class. This is a single-translation-unit Arduino sketch on a
// single core with no threads; an accessor layer would add indirection and no safety.

NodeState state;
RealtimeState realtime;

// The rendered frame. Effects write here, realtime packets write here, and exactly one
// FastLED.show() per render tick pushes it out.
CRGB leds[LED_COUNT];

// Boot count, reported through /api/status alongside the reset reason. The ESP8266 firmware
// exposes the same pair (daemon/src/integration/esp.rs lists its /api/status as reporting
// "clock, uptime, heap, rssi, stagger, boot count, reset reason") and together they were the
// fastest way to tell a crash-loop from a power cut on that board.
//
// Kept in NVS by persist.h, deliberately not in RTC memory. RTC_DATA_ATTR survives a reset but
// *not* a power cycle — so on a board that is never deep-slept it would read 1 for ever, which
// is worse than not reporting it: a permanently-plausible number that can never reveal the
// crash-loop it exists to reveal.
uint32_t bootCount = 0;

// ── Helpers ─────────────────────────────────────────────────────────────────

// The brightness FastLED is actually given.
//
// `on == false` collapses to zero rather than being handled separately, and it applies to
// realtime frames too. That is WLED's behaviour and it is kept, but it is worth naming the
// support question it causes: if ambient lighting appears to do nothing, the usual reason is
// that the strip is `on: false` and the frames are arriving and being scaled to black.
// /api/status reports both facts next to each other so that is one read, not a bisection.
// ── The sparkle transition ──────────────────────────────────────────────────
//
// Asked for by the user: *"when we press the button for the rotary encoder to turn it on or
// off. it should turn on or off in a pattern of sparckle, liek you know if turnign off random
// leds starts to turn off, make an efect is flickerrign of leds till everyone turns off. same
// for turing up. kind of sparkle."* And then: *"i want the sprakle fade to work when we press
// teh physical button or turn it on or off from software level."*
//
// ## Why it lives here rather than on the laptop
//
// Both halves of that request are satisfied by one piece of code *because* it is here. Every
// way the strip can be switched — the encoder button, `/json/state`, the legacy `/win&T=`
// query, the knob waking it, the daemon, the WLED phone app — ends at `setPower()`. Putting
// the animation on the laptop instead would have covered the software half only: the encoder
// button is read locally and the daemon is not in the loop at all, so a local press could
// never produce a laptop-rendered animation. One funnel, both halves.
//
// ## Three details that decide whether it reads as a sparkle
//
// **A shuffled order, computed once per transition.** Picking a random LED each frame makes the
// last few take unboundedly long — the coupon-collector problem — so the strip ends with two or
// three stragglers winking out well after the rest. Shuffling an index list up front makes the
// duration exact and the distribution even.
//
// **It is interruptible, and reverses rather than queueing.** Pressing the button again
// mid-dissolve should look like the strip changing its mind. `setPower()` therefore mirrors the
// elapsed time into the new direction instead of restarting, so a press at 30% through an
// off-dissolve continues from 70% of an on-dissolve.
//
// **Brightness is held up for the duration.** `effectiveBrightness()` returns 0 the moment
// `state.on` goes false, which would black the strip instantly and make the whole off-dissolve
// invisible. So a transition in progress overrides that — this is the one place allowed to.
//
// Duration of the whole dissolve. Started at 450 ms on the theory that this is an
// acknowledgement of a button press rather than something to watch; the user asked for longer
// after seeing it, which is the right way round to decide it. 900 ms is slow enough that the
// individual LEDs are visibly winking out one by one instead of the strip just fading.
//
// Tunable without a reflash is deliberately *not* how this works — it is a compile-time
// constant, and OTA to this board takes under a minute, so a knob in the JSON API would be
// more surface than the problem deserves.
static const uint16_t SPARKLE_MS = 900;
// How many LEDs at the leading edge of the dissolve flicker at any moment. This is the whole
// difference between a sparkle and a wipe. Widened along with the duration: the front now
// advances more slowly, so a wider shimmer band keeps the *rate* of visible flickering about
// the same rather than making it feel sparse.
static const uint8_t SPARKLE_FLICKER = 8;

struct SparkleState {
  bool active = false;
  /** The state being dissolved *towards*. */
  bool toOn = false;
  uint32_t startMs = 0;
  /** LED indices in the order they resolve. Shuffled once per transition. */
  uint8_t order[LED_COUNT];
};
SparkleState sparkle;

inline uint16_t sparkleElapsed(uint32_t nowMs) {
  return (uint16_t)(nowMs - sparkle.startMs);
}

inline void shuffleSparkleOrder() {
  for (uint16_t i = 0; i < LED_COUNT; i++) sparkle.order[i] = (uint8_t)i;
  // Fisher-Yates. LED_COUNT is 99, so a uint8_t index is safe and saves 99 bytes of a part
  // that has to care about such things.
  for (uint16_t i = LED_COUNT - 1; i > 0; i--) {
    uint16_t j = random16(i + 1);
    uint8_t t = sparkle.order[i];
    sparkle.order[i] = sparkle.order[j];
    sparkle.order[j] = t;
  }
}

/**
 * The single way the strip's power changes. Everything else calls this.
 *
 * A no-op when the value already matches, so a client that posts `{"on":true}` on every slider
 * move does not restart the animation on every message — which is exactly what the browser
 * extension and the WLED app both do.
 */
inline void setPower(bool on) {
  if (on == state.on) return;
  uint32_t now = millis();
  if (sparkle.active) {
    // Reverse from where we got to. See the note above on interruptibility.
    uint16_t done = sparkleElapsed(now);
    if (done > SPARKLE_MS) done = SPARKLE_MS;
    sparkle.startMs = now - (uint32_t)(SPARKLE_MS - done);
  } else {
    sparkle.startMs = now;
    shuffleSparkleOrder();
  }
  sparkle.active = true;
  sparkle.toOn = on;
  state.on = on;
}

/**
 * Mask the frame according to how far the dissolve has got.
 *
 * Called after the effect (or the realtime packet) has painted, so it composites over whatever
 * the strip was already showing rather than replacing it — which is what makes turning off
 * during ambient lighting dissolve the *ambient* image rather than a black frame.
 */
inline void applySparkle(uint32_t nowMs) {
  if (!sparkle.active) return;
  uint16_t done = sparkleElapsed(nowMs);
  if (done >= SPARKLE_MS) {
    sparkle.active = false;
    return;
  }
  const uint16_t settled = (uint32_t)LED_COUNT * done / SPARKLE_MS;
  for (uint16_t k = 0; k < LED_COUNT; k++) {
    // Already resolved LEDs hold the target state; the rest still hold the old one.
    bool lit = (k < settled) ? sparkle.toOn : !sparkle.toOn;
    if (k >= settled && k < settled + SPARKLE_FLICKER && random8() < 100) lit = !lit;
    if (!lit) leds[sparkle.order[k]] = CRGB::Black;
  }
}

inline uint8_t effectiveBrightness() {
  // A transition in progress outranks `on`, or the off-dissolve would never be seen.
  if (sparkle.active) return state.bri;
  return state.on ? state.bri : 0;
}

// Is a realtime source currently entitled to the strip?
//
// Two ways to be false: nothing has arrived recently, or `lor` says to ignore it. Kept in one
// place because the API, the renderer and the status report must never disagree about this.
inline bool realtimeHolds(uint32_t nowMs) {
  if (!realtime.active) return false;
  if (state.lor != 0) return false;
  if (realtime.holdMs == RealtimeState::HOLD_INDEFINITE) return true;
  return (nowMs - realtime.lastPacketMs) < realtime.holdMs;
}

// Called once per render tick to retire a stream that has stopped.
//
// `lor == 1` means "ignore realtime until the stream stops", so the moment it does stop the
// override has served its purpose and must clear itself — otherwise the app's own override
// button would silently disable ambient lighting for ever, and the user would have no way to
// tell that from a broken daemon.
inline void expireRealtime(uint32_t nowMs) {
  if (!realtime.active) return;
  if (realtime.holdMs == RealtimeState::HOLD_INDEFINITE) return;
  if ((nowMs - realtime.lastPacketMs) < realtime.holdMs) return;

  realtime.active = false;
  realtime.protoName = "";
  if (state.lor == 1) state.lor = 0;
}
