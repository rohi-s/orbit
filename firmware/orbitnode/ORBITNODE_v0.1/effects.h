// ─────────────────────────────────────────────────────────────────────────────
// effects.h — the standalone effects engine. This is the part that has to be good enough
// that the strip is not useless when the laptop is off.
//
// ## Why the effect ids are WLED's and not sequential
//
// docs/PROJECT_PLAN.md §9a.1 lists the cost of this firmware honestly: "Replacing WLED loses
// its mature effects engine, web UI, and OTA update path. That is real work to re-earn, not a
// free swap." This file is the smallest honest down-payment on the effects half.
//
// The ids matter more than the count. Two existing callers already speak in WLED effect
// numbers and neither is being changed:
//
//   * daemon/src/integration/light.rs holds a name→id table (WLED_EFFECTS) and sets effects
//     with `GET /win&FX={id}`. Its comment explains why the table is hardcoded: this device
//     would not serve `/json/eff` reliably, so the daemon stopped asking.
//   * legacy/roomcontrol-android/.../WledApi.kt posts `{"seg":[{"id":0,"fx":N}]}` and
//     populates its dropdown from `/json/eff`, "so a firmware update never desyncs the lists".
//
// So the ids here are chosen to match WLED's, and every id the daemon's table names is
// implemented. Slots that are not implemented are reported as "RSVD" — which is WLED's own
// spelling for a reserved effect slot, so the app's dropdown renders something truthful
// rather than a lie or a gap.
//
// Ids >= 100 are Orbit extensions. That block is empty in WLED, so nothing is being
// shadowed, and it keeps "ours" visibly separate from "compatibility".
//
// ## Why no big palette/effect framework
//
// One 160 MHz RISC-V core is also holding Wi-Fi, an HTTP server, a UDP listener, mDNS and an
// I2S capture (docs/PROJECT_PLAN.md §9a.1: "the tightest budget in the project"). Every
// effect here is O(LED_COUNT) with no allocation and no floating point in the inner loop.
// ─────────────────────────────────────────────────────────────────────────────
#pragma once

#include <FastLED.h>
#include "config.h"
#include "state.h"
#include "audio.h"

// Orbit-specific effect ids. See the note above on why they start at 100.
#define FX_ORBIT_ROOM_LEVEL 100
#define FX_ORBIT_ROOM_BANDS 101
#define FX_ORBIT_SUNRISE 102
#define FX_MAX_ID 102

// ── Palettes ────────────────────────────────────────────────────────────────
//
// A deliberately short list. Ids follow WLED's so the app's palette dropdown keeps meaning
// what it meant, and the same RSVD convention fills the gaps.
static const char* const PALETTE_NAMES[] = {
  "Default",       // 0
  "Random Cycle",  // 1
  "Primary Color", // 2
  "RSVD",          // 3
  "RSVD",          // 4
  "RSVD",          // 5
  "Party",         // 6
  "Cloud",         // 7
  "Lava",          // 8
  "Ocean",         // 9
  "Forest",        // 10
  "Rainbow",       // 11
  "Rainbow Bands", // 12
};
static const uint8_t PALETTE_COUNT = sizeof(PALETTE_NAMES) / sizeof(PALETTE_NAMES[0]);

// Resolve `state.pal` to something ColorFromPalette can use.
//
// "Default" maps to the rainbow rather than to the primary colour, because a palette-driven
// effect rendered in one colour looks broken rather than tasteful, and a user who wants one
// colour has "Primary Color" one entry away.
CRGBPalette16 currentPalette() {
  switch (state.pal) {
    case 2: return CRGBPalette16(state.col);
    case 6: return PartyColors_p;
    case 7: return CloudColors_p;
    case 8: return LavaColors_p;
    case 9: return OceanColors_p;
    case 10: return ForestColors_p;
    case 12: return RainbowStripeColors_p;
    case 1: {
      // Random Cycle: a slowly drifting single hue. Recomputed per call rather than stored,
      // so it needs no state and cannot get out of step after a reboot.
      uint8_t h = (millis() / 200) & 0xFF;
      return CRGBPalette16(CHSV(h, 255, 255));
    }
    case 0:
    case 11:
    default: return RainbowColors_p;
  }
}

// ── Effect table ────────────────────────────────────────────────────────────

struct EffectEntry {
  uint8_t id;
  const char* name;
};

// Every entry the daemon's WLED_EFFECTS table can ask for is present. Checked against
// daemon/src/integration/light.rs by hand; if that table grows, this one must too, or
// `orbitctl light effect <name>` starts returning a 400 from /win.
static const EffectEntry EFFECTS[] = {
  { 0,  "Solid" },
  { 1,  "Blink" },
  { 2,  "Breathe" },
  { 3,  "Wipe" },
  { 8,  "Colorloop" },
  { 9,  "Rainbow" },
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
  { FX_ORBIT_ROOM_LEVEL, "Orbit Room Level" },
  { FX_ORBIT_ROOM_BANDS, "Orbit Room Bands" },
  { FX_ORBIT_SUNRISE, "Orbit Sunrise" },
};
static const uint8_t EFFECT_COUNT = sizeof(EFFECTS) / sizeof(EFFECTS[0]);

bool effectExists(uint8_t id) {
  for (uint8_t i = 0; i < EFFECT_COUNT; i++) {
    if (EFFECTS[i].id == id) return true;
  }
  return false;
}

const char* effectName(uint8_t id) {
  for (uint8_t i = 0; i < EFFECT_COUNT; i++) {
    if (EFFECTS[i].id == id) return EFFECTS[i].name;
  }
  return "RSVD";
}

// ── Timing ──────────────────────────────────────────────────────────────────
//
// `sx` (speed) becomes a phase increment per millisecond rather than a frame counter, so an
// effect runs at the same visual speed whether the render loop is keeping up or being
// squeezed by an HTTP request. Tying animation to frames is how a strip visibly stutters
// when something else on the core gets busy — and on this core, something else always will.
inline uint16_t phase(uint32_t nowMs, uint8_t speedScale) {
  uint32_t rate = 1 + (uint32_t)state.sx * speedScale / 32;
  return (uint16_t)((nowMs * rate) / 64);
}

// ── Effects ─────────────────────────────────────────────────────────────────
//
// Each writes the whole of `leds`. None of them touch brightness — that is applied once, by
// FastLED, from effectiveBrightness(), so the encoder and the app's slider work uniformly
// across every effect instead of each effect having to remember to honour them.

static void fxSolid() {
  fill_solid(leds, LED_COUNT, state.col);
}

static void fxBlink(uint32_t now) {
  bool lit = (phase(now, 4) & 0x80) != 0;
  fill_solid(leds, LED_COUNT, lit ? state.col : state.col2);
}

static void fxStrobe(uint32_t now) {
  // Same idea as Blink but a short duty cycle, which is what makes it read as a strobe.
  bool lit = (phase(now, 8) & 0xF0) == 0;
  fill_solid(leds, LED_COUNT, lit ? state.col : CRGB::Black);
}

static void fxBreathe(uint32_t now) {
  // cubicwave8 rather than sin8: the eye's response is closer to a cube law, so a sine
  // breathe visibly lingers at the bright end and snaps through the dark end.
  uint8_t v = cubicwave8(phase(now, 2) >> 1);
  CRGB c = state.col;
  c.nscale8_video(scale8(v, 245) + 10);
  fill_solid(leds, LED_COUNT, c);
}

static void fxFade(uint32_t now) {
  uint8_t v = triwave8(phase(now, 2) >> 1);
  fill_solid(leds, LED_COUNT, blend(state.col2, state.col, v));
}

static void fxWipe(uint32_t now, bool loading) {
  uint16_t p = phase(now, 3);
  uint16_t pos = ((uint32_t)(p & 0x1FF) * LED_COUNT) / 0x200;
  bool second = (p & 0x200) != 0;
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    bool front = i <= pos;
    // "Loading" only ever fills; "Wipe" alternates fill and unfill, which is what
    // distinguishes them in WLED.
    if (loading) leds[i] = front ? state.col : state.col2;
    else leds[i] = (front != second) ? state.col : state.col2;
  }
}

static void fxRainbow(uint32_t now, bool spread) {
  uint8_t start = phase(now, 2) & 0xFF;
  // `spread == false` is WLED's "Colorloop": the whole strip is one colour, cycling. With
  // spread it is the rainbow laid along the strip. Same generator, and keeping them together
  // makes the difference obvious.
  if (spread) fill_rainbow(leds, LED_COUNT, start, max(1, 255 / LED_COUNT));
  else fill_solid(leds, LED_COUNT, CHSV(start, 255, 255));
}

static void fxColorful(uint32_t now) {
  CRGBPalette16 pal = currentPalette();
  uint8_t start = phase(now, 2) & 0xFF;
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    leds[i] = ColorFromPalette(pal, start + i * 6, 255, LINEARBLEND);
  }
}

static void fxScan(uint32_t now, bool dual) {
  fill_solid(leds, LED_COUNT, state.col2);
  uint8_t width = 1 + (uint16_t)state.ix * LED_COUNT / 1024;
  uint16_t pos = ((uint32_t)triwave8(phase(now, 4) >> 1) * (LED_COUNT - width)) / 255;
  for (uint8_t w = 0; w < width; w++) leds[pos + w] = state.col;
  // "Android" in WLED is a two-headed scan; sharing the code keeps them consistent.
  if (dual) {
    uint16_t mirror = LED_COUNT - 1 - pos;
    for (uint8_t w = 0; w < width && mirror >= w; w++) leds[mirror - w] = state.col;
  }
}

static void fxRunning(uint32_t now, uint8_t stride, bool fadeTail) {
  uint16_t p = phase(now, 4) >> 3;
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    uint8_t m = (i + p) % stride;
    if (m == 0) leds[i] = state.col;
    else if (fadeTail) leds[i] = blend(state.col, state.col2, 255 - (255 / stride) * m);
    else leds[i] = state.col2;
  }
}

static void fxSaw(uint32_t now) {
  uint8_t start = phase(now, 4) & 0xFF;
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    uint8_t v = (uint8_t)(start + (i * 256) / LED_COUNT);
    CRGB c = state.col;
    c.nscale8_video(v);
    leds[i] = c;
  }
}

static void fxGradient() {
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    leds[i] = blend(state.col, state.col2, (i * 255) / (LED_COUNT - 1));
  }
}

static void fxPolice(uint32_t now) {
  // Fixed red/blue rather than palette-driven: the point of this effect is that it is
  // recognisable, so honouring the palette would defeat it.
  uint16_t p = phase(now, 5) >> 4;
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    leds[i] = (((i + p) / (LED_COUNT / 4 + 1)) & 1) ? CRGB::Red : CRGB::Blue;
  }
}

static void fxTheater(uint32_t now) {
  uint16_t p = phase(now, 3) >> 5;
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    leds[i] = ((i + p) % 3 == 0) ? state.col : state.col2;
  }
}

static void fxChase(uint32_t now) {
  fadeToBlackBy(leds, LED_COUNT, 40);
  uint16_t pos = ((uint32_t)(phase(now, 4) & 0xFF) * LED_COUNT) / 256;
  leds[pos] += state.col;
}

static void fxBpm(uint32_t now) {
  // FastLED's beat helpers take a real BPM, so `sx` maps onto one directly. 20..140 spans
  // "slow pulse" to "faster than most music", which is the useful range behind a monitor.
  uint8_t bpm = 20 + scale8(state.sx, 120);
  uint8_t beat = beatsin8(bpm, 64, 255);
  CRGBPalette16 pal = currentPalette();
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    // qsub8 rather than `beat - i * 8`: that subtraction promotes to int, goes negative past
    // pixel 32 on a 99-LED strip, and then wraps when it is narrowed back to the uint8_t
    // brightness argument — so the far end of the strip would flare bright instead of fading.
    //
    // **The clamp is the other half, and it was missing.** `i` is uint16_t and `qsub8` takes
    // uint8_t, so `i * 8` narrows on the way in: at i == 32 it is 256, which truncates to **0**,
    // and that pixel gets `qsub8(beat, 0)` — full brightness. The exact flare the comment above
    // promises to prevent, one wrap further along, visible as a bright band about a third of the
    // way down the strip. Found by porting this code rather than by looking at it (BACKLOG #75a),
    // and confirmed by `-Werror=overflow`.
    //
    // Clamping before the narrowing keeps everything past pixel 31 fully faded, which is what
    // qsub8 was chosen to do in the first place.
    leds[i] = ColorFromPalette(pal, (now / 32) + i * 2,
                               qsub8(beat, i > 31 ? 255 : (uint8_t)(i * 8)), LINEARBLEND);
  }
}

static void fxNoise(uint32_t now) {
  CRGBPalette16 pal = currentPalette();
  uint16_t t = phase(now, 1);
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    leds[i] = ColorFromPalette(pal, inoise8(i * 30, t), 255, LINEARBLEND);
  }
}

// Sparkle, Twinkle, Dissolve, Fireworks and Rain all share one shape: fade what is there,
// then add something. They are kept as separate small functions rather than one
// parameterised monster because the parameters would outnumber the code.

static void fxSparkle(uint32_t now) {
  fill_solid(leds, LED_COUNT, state.col2);
  if (random8() < scale8(state.sx, 200) / 2 + 20) leds[random16(LED_COUNT)] = state.col;
}

static void fxTwinkle() {
  fadeToBlackBy(leds, LED_COUNT, 12);
  if (random8() < scale8(state.ix, 160) + 8) {
    leds[random16(LED_COUNT)] = ColorFromPalette(currentPalette(), random8(), 255, LINEARBLEND);
  }
}

static void fxDissolve() {
  // Slower fade and a whole-strip target, so it reads as the strip changing its mind rather
  // than as pixels flickering.
  fadeToBlackBy(leds, LED_COUNT, 6);
  for (uint8_t n = 0; n < 3; n++) {
    if (random8() < scale8(state.ix, 200)) leds[random16(LED_COUNT)] = state.col;
  }
}

static void fxFireworks() {
  fadeToBlackBy(leds, LED_COUNT, 16);
  if (random8() < scale8(state.ix, 60) + 4) {
    uint16_t c = random16(LED_COUNT);
    CRGB spark = ColorFromPalette(currentPalette(), random8(), 255, LINEARBLEND);
    leds[c] = spark;
    // nscale8_video mutates in place and returns a reference, so scaling `spark` twice would
    // make the second neighbour a third as bright as the first — a lopsided burst rather than
    // a symmetrical one. Dim once, use twice.
    CRGB halo = CRGB(spark).nscale8_video(90);
    if (c > 0) leds[c - 1] += halo;
    if (c + 1 < LED_COUNT) leds[c + 1] += halo;
  }
}

static void fxRain() {
  fadeToBlackBy(leds, LED_COUNT, 24);
  // Drops enter at one end and are drawn as a short streak. On a strip that is physically a
  // four-sided loop this is not literally "falling", but the perceived motion is what the
  // effect is for.
  static uint16_t head = 0;
  head = (head + 1) % LED_COUNT;
  if (random8() < scale8(state.ix, 90) + 8) {
    leds[head] = state.col;
    if (head > 0) leds[head - 1] += CRGB(state.col).nscale8_video(80);
  }
}

static void fxFireFlicker() {
  // HeatColors regardless of the selected palette: this effect is a fire, and rendering it in
  // Ocean would be a different effect wearing its name.
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    uint8_t heat = qsub8(inoise8(i * 40, millis() * 3), random8(0, 40));
    leds[i] = ColorFromPalette(HeatColors_p, scale8(heat, 200) + 20, 255, LINEARBLEND);
  }
}

static void fxCandle(uint32_t now) {
  // One shared flicker across the strip, not per-pixel. A 99-LED loop behind a monitor is a
  // single light source from the wall's point of view, and per-pixel flicker on a wall-wash
  // just looks like noise.
  static uint8_t level = 128;
  static uint32_t nextStep = 0;
  if (now >= nextStep) {
    uint8_t target = random8(90, 255);
    level = (uint8_t)(((uint16_t)level * 3 + target) / 4);
    nextStep = now + random8(20, 90);
  }
  CRGB c = state.col;
  c.nscale8_video(level);
  fill_solid(leds, LED_COUNT, c);
}

// ── Orbit extensions ────────────────────────────────────────────────────────

// Room mode, level only: the whole strip breathes with how loud the room is.
//
// This is the mode docs/ORBIT.md §6.4 calls "Room mode — the node reads the mic, computes a
// modest FFT locally, and drives the strip. Self-contained; works with the laptop off." It is
// deliberately the *cheap* half of that: level needs no FFT at all, so it is the mode that
// still runs when everything else on this core is busy.
static void fxRoomLevel() {
  uint8_t v = audioLevel();
  CRGB c = ColorFromPalette(currentPalette(), 40 + scale8(v, 180), 255, LINEARBLEND);
  c.nscale8_video(qadd8(scale8(v, 235), 20));
  fill_solid(leds, LED_COUNT, c);
}

// Room mode, three bands mapped to thirds of the strip.
//
// Bass/mid/treble to red/green/blue is the same colour language the daemon's own ambient
// engine uses ("colour is bass=red, mid=green, treble=blue" — daemon/src/ambient.rs status
// note), so switching between laptop-driven and node-driven audio does not change what the
// colours mean.
static void fxRoomBands() {
  uint8_t bass, mid, treble;
  audioBands(&bass, &mid, &treble);
  const uint16_t third = LED_COUNT / 3;
  for (uint16_t i = 0; i < LED_COUNT; i++) {
    uint8_t v = (i < third) ? bass : (i < third * 2) ? mid : treble;
    CRGB c = (i < third) ? CRGB(255, 40, 0) : (i < third * 2) ? CRGB(30, 255, 40) : CRGB(30, 60, 255);
    c.nscale8_video(qadd8(scale8(v, 245), 10));
    leds[i] = c;
  }
}

// Sunrise ramp. ORBIT.md §6.4 wants "a gradual ramp over ~15 minutes, synced to the phone
// alarm". The sync is the daemon's job; this is the ramp, exposed as an effect so it can be
// started by anything that can set an effect — including the button, with the laptop off.
static uint32_t sunriseStartMs = 0;
static void fxSunrise(uint32_t now) {
  if (sunriseStartMs == 0) sunriseStartMs = now;
  // `sx` scales the duration so it is testable: at **sx=0** it is the full ~15 minutes, at
  // sx=255 roughly a minute, because nobody debugs a fifteen-minute fade in real time.
  //
  // This comment used to claim "at sx=128 it is ~15 minutes", which the arithmetic below
  // contradicts: at 128 the divisor is 9 and the whole dawn is over in 100 seconds. Found
  // 2026-09-09 while wiring the sunrise alarm — a schedule leaving `sx` at its default of 128
  // would have produced a 100-second flash, and it would have looked like the effect was broken
  // rather than the comment. `STRIP_SUNRISE_QUERY` in the relay node's firmware therefore sends
  // SX=0 explicitly.
  uint32_t durationMs = 900000UL / (1 + state.sx / 16);
  uint32_t elapsed = now - sunriseStartMs;
  uint8_t p = (elapsed >= durationMs) ? 255 : (uint8_t)((elapsed * 255) / durationMs);
  // Deep red through amber to a warm white, which is the part that makes it feel like dawn
  // rather than a brightness ramp on one hue.
  CRGB c = (p < 128) ? blend(CRGB(40, 0, 0), CRGB(255, 90, 0), p * 2)
                     : blend(CRGB(255, 90, 0), CRGB(255, 200, 120), (p - 128) * 2);
  c.nscale8_video(qadd8(scale8(p, 245), 10));
  fill_solid(leds, LED_COUNT, c);
}

// Reset the ramp whenever the effect is (re)selected, so choosing Sunrise always starts at
// night rather than wherever a previous run had got to.
void effectSelected(uint8_t id) {
  if (id == FX_ORBIT_SUNRISE) sunriseStartMs = 0;
}

// ── Dispatch ────────────────────────────────────────────────────────────────

void renderEffect(uint32_t now) {
  switch (state.fx) {
    case 0:  fxSolid(); break;
    case 1:  fxBlink(now); break;
    case 2:  fxBreathe(now); break;
    case 3:  fxWipe(now, false); break;
    case 8:  fxRainbow(now, false); break;
    case 9:  fxRainbow(now, true); break;
    case 10: fxScan(now, false); break;
    case 12: fxFade(now); break;
    case 13: fxTheater(now); break;
    case 15: fxRunning(now, 4, true); break;
    case 16: fxSaw(now); break;
    case 17: fxTwinkle(); break;
    case 18: fxDissolve(); break;
    case 20: fxSparkle(now); break;
    case 23: fxStrobe(now); break;
    case 25: fxScan(now, true); break;
    case 28: fxChase(now); break;
    case 30: fxColorful(now); break;
    case 42: fxFireworks(); break;
    case 43: fxRain(); break;
    case 45: fxFireFlicker(); break;
    case 46: fxGradient(); break;
    case 47: fxWipe(now, true); break;
    case 48: fxPolice(now); break;
    case 68: fxBpm(now); break;
    case 70: fxNoise(now); break;
    case 88: fxCandle(now); break;
    case FX_ORBIT_ROOM_LEVEL: fxRoomLevel(); break;
    case FX_ORBIT_ROOM_BANDS: fxRoomBands(); break;
    case FX_ORBIT_SUNRISE: fxSunrise(now); break;
    // An unknown id renders Solid rather than nothing. A dark strip after setting an effect
    // is indistinguishable from a crash; a lit strip in the wrong style is obviously a
    // fallback. /json/eff already tells callers which ids are real.
    default: fxSolid(); break;
  }
}
