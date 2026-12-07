#pragma once
// ── The face ────────────────────────────────────────────────────────────────────────────────────
//
// A 0.96" SSD1306 on I2C: animated eyes that stay on screen at all times, with Orbit's replies
// scrolling once across the bottom row while the eyes look down at them.
//
// WHY THE EYES ARE DRAWN HERE RATHER THAN BY A LIBRARY
//
// FluxGarage RoboEyes was the obvious choice and was measured first: it compiles, costs 30.7 KB, and
// its animation is good. It was dropped for one structural reason. Its `drawEyes()` both clears the
// buffer and calls `display->display()` itself (lines 642 and 713), so there is no seam between
// "eyes are drawn" and "buffer is sent" in which to composite anything else. Keeping the eyes *and*
// a text row means either blitting twice — 1024 bytes over I2C each time, ~25 ms, 50 ms a frame —
// or drawing the eyes here. On a node whose loop explicitly refuses to call delay() because it would
// "add latency to the pixel stream", 50 ms a frame is not available.
//
// Drawing them directly also removes RoboEyes' `#define N 1` / `E` / `S` / `W`, which collide with
// ArduinoJson's `template <typename T, size_t N>` and break api.h in a way whose error messages
// point at ArduinoJson rather than at the cause.
//
// WHY THIS NEEDS A PARTITION CHANGE
//
// Measured: the firmware without a face is 1,281,586 bytes and the stock `default` partition allows
// 1,310,720. Adafruit_GFX + Adafruit_SSD1306 alone overflow it. `min_spiffs` gives 1,966,080 and
// keeps OTA. It cannot be applied over the air, so this needs a USB session:
//
//   FQBN: esp32:esp32:esp32c3:PartitionScheme=min_spiffs
//
// WHY THE FACE YIELDS TO THE PIXELS
//
// One frame is 1024 bytes over I2C, ~25 ms of blocking transfer at 400 kHz. This node drives 99 LEDs
// from a realtime UDP stream. So the face runs at FACE_FPS_IDLE normally and drops to FACE_FPS_BUSY
// while pixels are streaming: choppy eyes during ambient playback are invisible, a stuttering strip
// is not.

#include <Wire.h>
#include <Adafruit_GFX.h>
#include <Adafruit_SSD1306.h>

static Adafruit_SSD1306 faceOled(FACE_W, FACE_H, &Wire, -1);

// Moods. Named here rather than included from anywhere, so nothing leaks into the global namespace.
enum : uint8_t { FACE_NEUTRAL = 0, FACE_TIRED, FACE_HAPPY, FACE_ANGRY };

static bool g_faceOk = false;          // false if the panel never answered; everything below no-ops
static uint32_t g_faceNextFrame = 0;

// ── Eye state ───────────────────────────────────────────────────────────────────────────────────
//
// Everything animated is a target plus a current value, eased toward it a fraction per frame. That
// is the whole reason it reads as alive rather than as a state machine: nothing snaps.
static int16_t g_eyeH = FACE_EYE_H, g_eyeHTarget = FACE_EYE_H;      // blink and squint
static int16_t g_eyeW = FACE_EYE_W, g_eyeWTarget = FACE_EYE_W;      // widening when alert
static int16_t g_gazeX = 0, g_gazeXTarget = 0;                      // -1..+1 scaled by FACE_GAZE_X
static int16_t g_gazeY = 0, g_gazeYTarget = 0;

static uint8_t g_faceMood = FACE_NEUTRAL;
static uint32_t g_faceMoodUntil = 0;

static uint32_t g_blinkAt = 0;         // next involuntary blink
static uint32_t g_blinkEnd = 0;        // when the current blink reopens
static uint32_t g_glanceAt = 0;        // next idle look-around

static bool g_listening = false;       // between the wake word and the end of the reply
static uint32_t g_faceLastEvent = 0;
static bool g_faceAsleep = false;

// ── The marquee ─────────────────────────────────────────────────────────────────────────────────
//
// The reply scrolls once, right to left, along the bottom row, and the eyes look down while it runs.
// Once, not looping: it is a record of what was just said, not a status ticker, and something that
// never stops moving in peripheral vision is an irritant.
static char g_marquee[FACE_TEXT_MAX + 1] = {0};
static int32_t g_marqueeX = 0;         // pixel offset; counts down past -textWidth then stops
static int32_t g_marqueeEnd = 0;
static bool g_marqueeRunning = false;


// ── Local time, for the sleepy hours ────────────────────────────────────────────────────────────
//
// Only the hour is wanted. Until NTP answers, `localtime` returns 1970 and the hour reads as 0 —
// the middle of the night — so the eyes would droop on boot for no reason. g_faceClockReady guards
// that: no clock, no opinion about the hour.
static bool g_faceClockReady = false;

static void faceClockTick() {
  if (g_faceClockReady || WiFi.status() != WL_CONNECTED) return;
  static bool requested = false;
  if (!requested) {
    configTzTime(FACE_TZ, "pool.ntp.org", "time.nist.gov");
    requested = true;
  }
  if (time(nullptr) > 1700000000) g_faceClockReady = true;   // any plausible post-2023 timestamp
}

static bool faceLateHour() {
  if (!g_faceClockReady) return false;
  time_t now = time(nullptr);
  struct tm tm;
  localtime_r(&now, &tm);
  // Wraps midnight, so this is an OR rather than a range.
  return (tm.tm_hour >= FACE_SLEEPY_FROM_HOUR) || (tm.tm_hour < FACE_SLEEPY_TO_HOUR);
}


// ── What the rest of the firmware tells the face ────────────────────────────────────────────────
//
// All of these only set flags. They are called from api.h, which runs in the same loop as the pixel
// stream, so none of them may touch the display.

static void faceNoteEvent() {
  g_faceLastEvent = millis();
  g_faceAsleep = false;
}

static void faceSetMood(uint8_t mood, uint32_t holdMs) {
  g_faceMood = mood;
  g_faceMoodUntil = holdMs ? millis() + holdMs : 0;
  faceNoteEvent();
}

// Listening started. Eyes widen and come forward — the point is that it should be obvious from
// across the room that it heard you, without anything having been spoken yet.
static void faceListenStart() {
  g_listening = true;
  g_eyeWTarget = FACE_EYE_W + FACE_ALERT_W;
  g_eyeHTarget = FACE_EYE_H + FACE_ALERT_H;
  g_gazeXTarget = 0;
  g_gazeYTarget = 0;
  g_blinkAt = millis() + 2500;     // do not blink immediately; it reads as a flinch
  faceNoteEvent();
}

// Listening stopped. A deliberate single blink on the way back to neutral, so the transition is
// visible rather than the eyes just quietly shrinking — that is the "and when it stops listening"
// half, and without the blink it is easy to miss.
static void faceListenStop() {
  g_listening = false;
  g_eyeWTarget = FACE_EYE_W;
  g_eyeHTarget = FACE_EYE_H;
  g_blinkEnd = millis() + FACE_BLINK_MS;
  g_eyeH = 2;
  faceNoteEvent();
}

static void faceSay(const char *text) {
  strncpy(g_marquee, text ? text : "", FACE_TEXT_MAX);
  g_marquee[FACE_TEXT_MAX] = 0;
  // Start just off the right edge and run until the last glyph has left on the left.
  g_marqueeX = FACE_W;
  g_marqueeEnd = -(int32_t)strlen(g_marquee) * FACE_GLYPH_W - 4;
  g_marqueeRunning = strlen(g_marquee) > 0;
  faceNoteEvent();
}


// ── Setup ───────────────────────────────────────────────────────────────────────────────────────

static void setupFace() {
#if !FACE_ENABLED
  return;
#else
  Wire.begin(FACE_SDA_PIN, FACE_SCL_PIN);
  Wire.setClock(400000);
  // Bounded, so a half-wired or stuck bus costs milliseconds rather than seconds. Without this a
  // single probe can block for a second, and anything that probes in a loop becomes unusable.
  Wire.setTimeOut(20);

  // Probe the bus BEFORE trusting the driver.
  //
  // Adafruit_SSD1306::begin() is not a presence check: it allocates its buffer, sends the init
  // sequence and reports success. With no panel attached the writes are simply NACKed and dropped,
  // and it still returns true — measured on this board, with nothing wired, reporting a working
  // display. The firmware then spends loop time rendering into the void and, worse, reports
  // "face":true to the hub, which is how a missing display comes to look like a working one.
  //
  // An address probe is the actual test: a bare transmission to the address, and endTransmission()
  // returns 0 only if a device ACKed.
  Wire.beginTransmission(FACE_I2C_ADDR);
  if (Wire.endTransmission() != 0) {
    g_faceOk = false;
    return;
  }

  // Only now is the driver worth initialising. A missing or misaddressed panel must not take the
  // node down with it: the strip and the mic are this device's job, the face is decoration, and it
  // fails silently and stays failed.
  if (!faceOled.begin(SSD1306_SWITCHCAPVCC, FACE_I2C_ADDR)) {
    g_faceOk = false;
    return;
  }
  g_faceOk = true;
  faceOled.clearDisplay();
  faceOled.display();
  faceOled.setTextWrap(false);
  faceOled.setTextColor(SSD1306_WHITE);

  uint32_t now = millis();
  g_faceLastEvent = now;
  g_blinkAt = now + FACE_BLINK_EVERY_MS;
  g_glanceAt = now + FACE_GLANCE_EVERY_MS;
#endif
}


// ── Drawing ─────────────────────────────────────────────────────────────────────────────────────

static inline int16_t ease(int16_t cur, int16_t target) {
  int16_t d = target - cur;
  if (d == 0) return cur;
  // Always move at least one pixel, or small differences never close and the eye jitters forever.
  int16_t step = d / FACE_EASE_DIV;
  if (step == 0) step = (d > 0) ? 1 : -1;
  return cur + step;
}

// One eye, as a rounded rectangle with the mood cut into it. Lids are drawn as filled black shapes
// over the top of the eye rather than by changing its geometry, because an angry eye is a straight
// edge across a round one — not a shorter round one.
static void faceDrawEye(int16_t cx, int16_t cy, int16_t w, int16_t h, uint8_t mood, bool mirror) {
  int16_t x = cx - w / 2, y = cy - h / 2;
  int16_t r = (h < FACE_EYE_R * 2) ? h / 2 : FACE_EYE_R;
  if (r < 1) r = 1;
  faceOled.fillRoundRect(x, y, w, h, r, SSD1306_WHITE);

  if (h <= 4) return;            // mid-blink: no room for a lid, and it would look like a glitch

  if (mood == FACE_TIRED) {
    // A flat lid across the top outer corner. Outer, not inner — inner reads as suspicious.
    for (int16_t i = 0; i < h / 2; i++) {
      int16_t len = (w * (h / 2 - i)) / (h / 2);
      faceOled.drawFastHLine(mirror ? x : x + w - len, y + i, len, SSD1306_BLACK);
    }
  } else if (mood == FACE_ANGRY) {
    // Same idea, inner corner, steeper.
    for (int16_t i = 0; i < h / 2; i++) {
      int16_t len = (w * (h / 2 - i)) / (h / 2);
      faceOled.drawFastHLine(mirror ? x + w - len : x, y + i, len, SSD1306_BLACK);
    }
  } else if (mood == FACE_HAPPY) {
    // A black crescent eaten out of the bottom, leaving the classic upward arc.
    faceOled.fillRoundRect(x - 2, y + h - h / 3, w + 4, h, r, SSD1306_BLACK);
  }
}

static void faceDrawMarquee(uint32_t now) {
  // A black band first: the eyes are drawn full-height, so the text needs its own space cleared or
  // the two overlap into mush.
  faceOled.fillRect(0, FACE_H - FACE_TEXT_BAND, FACE_W, FACE_TEXT_BAND, SSD1306_BLACK);
  faceOled.setTextSize(1);
  faceOled.setCursor(g_marqueeX, FACE_H - FACE_TEXT_BAND + 1);
  faceOled.print(g_marquee);
}

static void faceDrawAsleep(uint32_t now) {
  faceOled.clearDisplay();
  int16_t y = FACE_H / 2;
  faceOled.fillRoundRect(FACE_EYE_L_CX - FACE_EYE_W / 2, y - 2, FACE_EYE_W, 5, 2, SSD1306_WHITE);
  faceOled.fillRoundRect(FACE_EYE_R_CX - FACE_EYE_W / 2, y - 2, FACE_EYE_W, 5, 2, SSD1306_WHITE);
  // A slow drifting "z", so it reads as asleep rather than as a crashed display showing two bars.
  uint8_t phase = (now / 700) % 4;
  if (phase) {
    faceOled.setTextSize(1);
    faceOled.setCursor(FACE_W - 18, 10 + (3 - phase) * 4);
    faceOled.print('z');
  }
  faceOled.display();
}


// ── The poll ────────────────────────────────────────────────────────────────────────────────────

static void pollFace(uint32_t now) {
#if !FACE_ENABLED
  (void)now;
  return;
#else
  if (!g_faceOk) return;
  faceClockTick();

  // Frame budget, dropped hard while the strip is driven from the network. See the header.
  uint16_t interval = 1000 / (realtime.active ? FACE_FPS_BUSY : FACE_FPS_IDLE);
  if ((int32_t)(now - g_faceNextFrame) < 0) return;
  g_faceNextFrame = now + interval;

  // Asleep: by the clock, or by nothing having happened for a long time. Listening overrides both,
  // which is what makes it feel alive — asleep until spoken to.
  bool idleLong = (now - g_faceLastEvent) > FACE_SLEEP_AFTER_MS;
  g_faceAsleep = !g_listening && !g_marqueeRunning && (idleLong || faceLateHour());
  if (g_faceAsleep) {
    faceDrawAsleep(now);
    return;
  }

  if (g_faceMoodUntil && now >= g_faceMoodUntil) {
    g_faceMood = FACE_NEUTRAL;
    g_faceMoodUntil = 0;
  }

  // Involuntary blink. Suppressed while listening — staring is the point — and the interval is
  // jittered so it never falls into a rhythm, which is what makes a blink look mechanical.
  if (!g_listening && now >= g_blinkAt && !g_blinkEnd) {
    g_blinkEnd = now + FACE_BLINK_MS;
    g_blinkAt = now + FACE_BLINK_EVERY_MS + (esp_random() % FACE_BLINK_JITTER_MS);
  }
  if (g_blinkEnd) {
    g_eyeH = 2;
    if (now >= g_blinkEnd) g_blinkEnd = 0;
  } else {
    g_eyeH = ease(g_eyeH, g_eyeHTarget);
  }
  g_eyeW = ease(g_eyeW, g_eyeWTarget);

  // Gaze. While the marquee runs the eyes look down at it — that is the whole gesture the design
  // asks for, and it is also what keeps the eyes out of the text band. Otherwise they wander.
  if (g_marqueeRunning) {
    g_gazeYTarget = FACE_GAZE_Y;
    g_gazeXTarget = 0;
  } else if (!g_listening && now >= g_glanceAt) {
    g_glanceAt = now + FACE_GLANCE_EVERY_MS + (esp_random() % FACE_GLANCE_JITTER_MS);
    g_gazeXTarget = (int16_t)(esp_random() % (FACE_GAZE_X * 2 + 1)) - FACE_GAZE_X;
    g_gazeYTarget = (int16_t)(esp_random() % (FACE_GAZE_Y + 1)) - FACE_GAZE_Y / 2;
  }
  g_gazeX = ease(g_gazeX, g_gazeXTarget);
  g_gazeY = ease(g_gazeY, g_gazeYTarget);

  // Advance the marquee. One pass only: when the tail clears the left edge it stops and the eyes
  // come back up.
  if (g_marqueeRunning) {
    g_marqueeX -= FACE_SCROLL_PX;
    if (g_marqueeX < g_marqueeEnd) {
      g_marqueeRunning = false;
      g_gazeYTarget = 0;
    }
  }

  // Compose: eyes first, then the text band over the bottom. One clear, one blit.
  faceOled.clearDisplay();
  int16_t cy = FACE_EYE_CY + g_gazeY;
  faceDrawEye(FACE_EYE_L_CX + g_gazeX, cy, g_eyeW, g_eyeH, g_faceMood, false);
  faceDrawEye(FACE_EYE_R_CX + g_gazeX, cy, g_eyeW, g_eyeH, g_faceMood, true);
  if (g_marqueeRunning) faceDrawMarquee(now);
  faceOled.display();
#endif
}
