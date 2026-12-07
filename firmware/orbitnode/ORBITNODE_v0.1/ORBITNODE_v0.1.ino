// ─────────────────────────────────────────────────────────────────────────────
// ORBIT NODE v0.1 — ESP32-C3 LED controller. Replaces WLED on the bias-lighting strip.
//
// Phase 7 step 1 of docs/PROJECT_PLAN.md: "Node protocol + LED output only. Get pixels moving
// under Orbit's own protocol before adding sensors. This is the step that retires the
// WLED/HyperHDR starvation problem."
//
// It turned out that "Orbit's own protocol" already exists and is already WLED's. The daemon
// stopped going through HyperHDR some time ago and now drives the strip directly over WLED
// realtime UDP — daemon/src/integration/wled.rs, which is written, tested and in use. So this
// firmware implements *that*, byte for byte, rather than a new protocol nothing speaks yet.
// See realtime.h for the exact framing and why it is not negotiable.
//
// ═══════════════════════════════════════════════════════════════════════════════
// WHAT THIS REPLACES, AND WHAT IT MUST THEREFORE DO
// ═══════════════════════════════════════════════════════════════════════════════
//
// The WLED install being replaced is documented precisely in
// docs/bias-lighting-setup-documentation.md, and its "Operating modes" section is the
// requirements list:
//
//   1. Bias lighting — pixels streamed in from the laptop            -> realtime.h
//   2. Standalone sound mode — INMP441 mic, no PC needed             -> audio.h + effects.h
//   3. Static / idle glow when nothing is streaming                  -> effects.h
//   4. Manual control — encoder button, web UI, phone app            -> ui.h, webpage.h, api.h
//
// plus, from the same document: the automatic brightness limiter at 4500 mA, GRB colour order,
// OTA with a password, and mDNS discovery. All present. The one thing not carried over is
// WLED's 180-odd effects and its full web UI — docs/PROJECT_PLAN.md §9a.1 already counted that
// as the price, and effects.h explains what was kept and why those ids.
//
// ═══════════════════════════════════════════════════════════════════════════════
// THE ARCHITECTURAL POINT: ONE COOPERATIVE LOOP
// ═══════════════════════════════════════════════════════════════════════════════
//
// The failure this whole firmware exists to remove was measured by controlled A/B on the real
// device (docs/archive/RECON.md §6.3): with the laptop streaming pixels, "0 of 15 HTTP requests
// succeeded and ping showed 83% packet loss"; with streaming stopped and nothing else changed,
// "14 of 15 succeeded, 0% loss". Diagnosis: "50 realtime packets/sec starves the ESP32-C3's
// web server."
//
// The important thing about that number is what it is *not*: 50 packets/sec of 300 bytes is
// 120 kbit/s, which is nothing. It was never a bandwidth problem. It is a scheduling problem —
// WLED's asynchronous web server and its realtime UDP path both run off the lwIP task and
// compete there, and under sustained UDP the HTTP side loses.
//
// So loop() below is deliberately dull. Four polls, in a fixed rotation, each bounded:
//
//     pollRealtime()  — drains at most 8 datagrams, then returns no matter what
//     pollApi()       — serves at most one HTTP request
//     pollUi()        — reads a knob and a button
//     render()        — one FastLED.show() when the frame interval is up
//
// Nothing here can starve anything else, because nothing here decides when the others run.
// That is the entire fix, and it is worth more than any single feature in the file list.
//
// The corollary is a rule for anything added later: no blocking call in loop(). Not a
// delay(), not an unbounded while, not a synchronous HTTP client. The ESP8266 firmware
// already learned this and wrote it down — RECON.md on that board: its action queue "runs
// from loop() so the stagger never blocks OTA or the web server the way delay() would."
//
// ═══════════════════════════════════════════════════════════════════════════════
// STANDALONE IS THE DEFAULT, NOT THE FALLBACK
// ═══════════════════════════════════════════════════════════════════════════════
//
// Wi-Fi is brought up asynchronously and nothing waits for it. The strip lights, the encoder
// works and the effects run before the radio has associated, and they keep working if it never
// does. State is restored from flash at boot (persist.h), so a power cut returns the strip to
// the colour the user chose rather than to a factory default.
//
// This is a requirement, not politeness: the strip is the room's light. A firmware that needs
// a laptop, a router or a daemon in order to glow is a worse device than the one it replaced.
//
// ═══════════════════════════════════════════════════════════════════════════════
// BUILD
// ═══════════════════════════════════════════════════════════════════════════════
//
//   ./build.sh              compile
//   ./build.sh --ota        compile and push over the air
//
// See README.md for the toolchain, the exact FQBN, and the list of assumptions that still need
// checking against the real board.
// ─────────────────────────────────────────────────────────────────────────────

#include <WiFi.h>
#include <WiFiUdp.h>
#include <ESPmDNS.h>
#include <ArduinoOTA.h>
#include <FastLED.h>

#include "config.h"
#include "state.h"
#include "audio.h"
#include "effects.h"
#include "realtime.h"
// Before ui.h and api.h: /api/face calls into it, and it reads `realtime.active` to
// decide its frame budget.
#include "face.h"
#include "persist.h"
#include "ui.h"
#include "api.h"

static uint32_t lastRenderMs = 0;
static uint32_t lastWifiAttemptMs = 0;

// Set while an OTA image is being received. Rendering is suspended, so the strip cannot be
// mid-update when the flash write happens — see setupOta() for why that matters here
// specifically.
static bool otaInProgress = false;

// ── LEDs ────────────────────────────────────────────────────────────────────

static void setupLeds() {
  // Template arguments, so the pin and colour order are compile-time: FastLED's RMT driver
  // needs the pin as a constant. GPIO 3 and GRB are both measured, not chosen —
  // docs/bias-lighting-setup-documentation.md records the data path as "C3 GPIO 3 → 74HCT125
  // → 330Ω → strip DIN" and the colour order as "GRB (verified — red displays as red)".
  FastLED.addLeds<WS2812B, LED_PIN, LED_COLOR_ORDER>(leds, LED_COUNT);

  // The same limiter WLED was configured with: 55 mA/LED and a 4500 mA ceiling on a 5 A supply.
  // 99 LEDs at full white would ask for 5445 mA. Exceeding the supply on this board does not
  // merely dim the strip — it browns out the C3 that is holding the Wi-Fi link and the OTA
  // listener, so the failure looks like a network fault rather than a power one.
  FastLED.setMaxPowerInVoltsAndMilliamps(LED_VOLTS, LED_MILLIAMPS_BUDGET);

  // Temporal dithering off.
  //
  // FastLED's dithering trades flicker for low-brightness resolution, and it only works if
  // show() is called at a very steady rate. On this core show() competes with HTTP, UDP, mDNS
  // and I2S, so the rate is *not* steady, and dithering would turn that jitter into visible
  // shimmer. This strip has a documented flicker history — an entire section of
  // docs/bias-lighting-setup-documentation.md called "Flicker resolution (what fixed it)",
  // solved with a 74HCT125 and 1000µF of bulk capacitance — so reintroducing a flicker source
  // in software would be a cruel thing to do to whoever debugs it next.
  FastLED.setDither(0);

  FastLED.clear(true);
}

static void render(uint32_t now) {
  if (otaInProgress) return;
  if ((now - lastRenderMs) < RENDER_INTERVAL_MS) return;
  lastRenderMs = now;

  // Retire a stream that has stopped, which is what hands the strip back to its own effect.
  expireRealtime(now);

  // When realtime holds, `leds` is left exactly as the last packet painted it and no effect
  // runs. Not even a copy: the realtime handler writes straight into the frame buffer. That
  // is what makes the ambient path cheap enough to run at 25 fps alongside everything else.
  if (!realtimeHolds(now)) {
    renderEffect(now);
  }

  // After painting, so the dissolve eats whatever was on the strip — including a realtime
  // frame. Turning off during ambient lighting therefore dissolves the ambient image rather
  // than cutting to a black frame and dissolving that.
  applySparkle(now);

  FastLED.setBrightness(effectiveBrightness());
  FastLED.show();
}

// ── Network ─────────────────────────────────────────────────────────────────

static void setupNetwork() {
  WiFi.mode(WIFI_STA);
  WiFi.setHostname(MDNS_HOSTNAME);

  // Sleep off. The default power-saving mode parks the radio between beacons, which adds tens
  // of milliseconds of latency to inbound packets — fatal for a 25 fps pixel stream, where it
  // shows up as the strip stuttering rather than as a network statistic. docs/TRANSPORTS.md
  // budgets ambient audio sync at "≤80 ms RTT, ≤20 ms jitter", and modem sleep alone can
  // exceed the jitter figure.
  WiFi.setSleep(false);

  // Auto-reconnect on, and *also* the manual retry in loop(). Belt and braces on purpose: the
  // ESP8266 firmware next door does its own WiFi.begin() retry (its line 614) despite the same
  // library feature existing, and that board has been up for months.
  WiFi.setAutoReconnect(true);

  // Non-blocking. Nothing below waits for association — see the header note on why standalone
  // operation is the default rather than the fallback.
  WiFi.begin(WIFI_SSID, WIFI_PASSWORD);
  lastWifiAttemptMs = millis();
}

static void announceServices() {
  // ArduinoOTA.begin() has already started mDNS with the OTA hostname, so this only adds
  // service records. Same sequencing as the ESP8266 firmware, whose comment reads:
  // "ArduinoOTA.begin() already started mDNS; advertise the web UI on it too."
  MDNS.addService("http", "tcp", 80);

  // `_wled._tcp` is what the WLED phone app browses for. Advertising it keeps
  // docs/bias-lighting-setup-documentation.md's "WLED mobile app (Android/iOS): full control,
  // auto-discovers the device" true after this firmware lands — the app talks to /json/state,
  // which api.h serves.
  MDNS.addService("wled", "tcp", 80);

  // And the honest one. The hostname has to stay `wled` so the daemon's default keeps working
  // (see MDNS_HOSTNAME in config.h), which means the hostname alone can no longer tell a
  // client what this device actually is. This record can.
  MDNS.addService("orbit-node", "tcp", 80);
  MDNS.addServiceTxt("orbit-node", "tcp", "version", ORBIT_NODE_VERSION);
  MDNS.addServiceTxt("orbit-node", "tcp", "leds", String(LED_COUNT).c_str());
  MDNS.addServiceTxt("orbit-node", "tcp", "realtime", String(REALTIME_PORT).c_str());
}

static void pollWifi(uint32_t now) {
  if (WiFi.status() == WL_CONNECTED) return;
  if ((now - lastWifiAttemptMs) < WIFI_RETRY_MS) return;
  lastWifiAttemptMs = now;
  // disconnect() before begin() because a half-associated station can sit in a state that
  // begin() alone will not shift — the symptom is a device that never reconnects after the
  // router reboots, which is precisely the event this needs to survive unattended.
  WiFi.disconnect();
  WiFi.begin(WIFI_SSID, WIFI_PASSWORD);
}

// ── OTA ─────────────────────────────────────────────────────────────────────

static void setupOta() {
  ArduinoOTA.setHostname(OTA_HOSTNAME);
  ArduinoOTA.setPassword(OTA_PASSWORD);

  ArduinoOTA.onStart([]() {
    otaInProgress = true;

    // Two reasons to darken the strip before flashing, and only the second is obvious.
    //
    // The obvious one: a progress bar is the only status this headless device can give, and an
    // OTA that appears to hang is otherwise indistinguishable from a bricked board.
    //
    // The one that actually matters: writing flash draws current, and so does the strip. A
    // full-white frame is already close to the supply's limit (see setupLeds). A brownout
    // during an erase/write cycle is the one failure mode here that genuinely bricks the
    // device rather than just annoying its owner — and the whole point of OTA on this board is
    // that a failed update means fetching a ladder and a USB cable. So the strip goes dark
    // first, and the progress bar is drawn at a brightness low enough to be free.
    FastLED.clear();
    FastLED.setBrightness(24);
    FastLED.show();
  });

  ArduinoOTA.onProgress([](unsigned int done, unsigned int total) {
    if (total == 0) return;
    uint16_t lit = (uint16_t)(((uint32_t)done * LED_COUNT) / total);
    fill_solid(leds, LED_COUNT, CRGB::Black);
    for (uint16_t i = 0; i < lit && i < LED_COUNT; i++) leds[i] = CRGB(0, 0, 40);
    FastLED.show();
  });

  ArduinoOTA.onEnd([]() {
    fill_solid(leds, LED_COUNT, CRGB(0, 40, 0));
    FastLED.show();
  });

  ArduinoOTA.onError([](ota_error_t) {
    // Red, and then rendering resumes. A failed OTA must not leave the room's light dead —
    // the image was rejected, the running firmware is intact, and the strip should go back to
    // doing its job rather than sulking.
    fill_solid(leds, LED_COUNT, CRGB(60, 0, 0));
    FastLED.show();
    otaInProgress = false;
  });

  ArduinoOTA.begin();
}

// ── Arduino entry points ────────────────────────────────────────────────────

void setup() {
  Serial.begin(115200);

  // LEDs first, before Wi-Fi, before the mic, before anything that can fail or take time. If
  // this firmware does nothing else it should still light the strip, and lighting it first
  // means a hang anywhere below is diagnosable by eye from across the room.
  setupLeds();

  // Restore the user's last choice before the first frame is drawn, so a power cut does not
  // flash the default colour on its way back to the right one. Also increments the boot
  // counter, which is why it is called even if nothing was ever saved.
  loadState();

  setupUi();
  setupAudio();

  setupNetwork();
  setupOta();
  announceServices();
  setupRealtime();
  setupApi();
  setupFace();
}

void loop() {
  uint32_t now = millis();

  // OTA first. If an update is arriving, it is the most important thing happening, and
  // everything below is either idle work or actively competing with it for the radio.
  ArduinoOTA.handle();

  pollRealtime(now);
  pollApi();
  pollUi(now);
  pollAudio(now);
  // Straight after pollAudio, so samples it just captured go out in the same pass rather than
  // waiting a whole loop. Bounded; see pollMicStream.
  pollMicStream(now);
  pollFace(now);
  pollWifi(now);
  pollPersist(now);
  render(now);

  // No delay(). See the header: every poll above is bounded, and the loop's rate is set by
  // the work in it. A delay here would add latency to the pixel stream for no benefit — there
  // is no power target on a device that is already driving 99 LEDs.
}
