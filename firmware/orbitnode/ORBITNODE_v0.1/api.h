// ─────────────────────────────────────────────────────────────────────────────
// api.h — the HTTP surface. Shaped by three existing clients, none of which are being changed.
//
// This file is a compatibility contract, not a design. What it must serve was read out of the
// callers rather than invented:
//
//   1. **daemon/src/integration/wled.rs**
//        GET /json/state  -> reads seg[0].stop (the pixel count), live, bri, on
//        GET /json/info   -> reads live, lm, lip for its self-test confirmation
//      Its comment is explicit about which endpoint it trusts: "the count is read from there
//      and never from /json/info — the endpoint that broke HyperHDR". Both work here, but
//      seg[0].stop must be present in /json/state or the daemon silently falls back to
//      DEFAULT_LEDS.
//
//   2. **daemon/src/integration/light.rs**
//        GET /win&FX={id}
//      Note the `&`, not `?`. That is what the daemon sends, and it is deliberate on its part:
//      "The legacy `/win` endpoint, not `/json/state`: it answers in milliseconds on this
//      device while the JSON endpoints stall, because the response is a few bytes." A stock
//      WebServer will not parse arguments out of that URI, so /win is handled in the
//      not-found hook where the raw URI is still visible. See handleWin().
//
//   3. **legacy/roomcontrol-android/.../WledApi.kt**
//        GET  /json/state, /json/info, /json/eff, /json/pal
//        POST /json/state with a partial object — "WLED applies a partial state object and
//        returns the merged result"
//      Its models name the fields it needs: WledSeg{fx,sx,ix,pal,col}, WledState{on,bri,lor,
//      seg}, WledInfo{name,ver,arch,leds.count,live,lm,lip}. Every one of those is emitted.
//      It also fetches the effect and palette *names* from the device, "so a firmware update
//      never desyncs the lists" — which is why /json/eff and /json/pal are real here and not
//      stubs.
//
// ## Synchronous server, on purpose
//
// WLED uses an asynchronous web server and docs/archive/RECON.md §6.3 measured what that costs under
// realtime load: 0 of 15 HTTP requests answered while pixels were streaming. This one is the
// stock synchronous WebServer, handled from loop() in the same rotation as pollRealtime().
// It is a worse server in isolation — it blocks while it answers — and a far better one here,
// because "blocks while it answers" is bounded by the size of these responses, whereas
// "competes with the UDP path for the TCP/IP task" is not bounded by anything.
// ─────────────────────────────────────────────────────────────────────────────
#pragma once

#include <WebServer.h>
#include <WiFi.h>
#include <ArduinoJson.h>
#include "config.h"
#include "state.h"
#include "realtime.h"
#include "effects.h"
#include "audio.h"
#include "webpage.h"

static WebServer server(80);

// One reused String rather than a fresh one per request. These responses are built several
// times a second by a polling phone app, and heap fragmentation on a device expected to run
// for months is a slow-motion crash rather than an error.
static String jsonOut;

// ── Builders ────────────────────────────────────────────────────────────────

static void appendColor(String& s, const CRGB& c) {
  s += '[';
  s += c.r;
  s += ',';
  s += c.g;
  s += ',';
  s += c.b;
  s += ']';
}

static void buildState(String& s) {
  bool live = realtimeHolds(millis());
  s = F("{\"on\":");
  s += state.on ? F("true") : F("false");
  s += F(",\"bri\":");
  s += state.bri;
  s += F(",\"transition\":7,\"ps\":-1,\"pl\":-1,\"lor\":");
  s += state.lor;
  s += F(",\"mainseg\":0");
  // `live` is in /json/state as well as /json/info, which stock WLED does not do.
  // daemon/src/integration/wled.rs reads `v["live"]` out of the *state* document
  // (see its `status()`), and on real WLED that read simply returns None. Emitting it here
  // costs five bytes and turns a permanently-absent field into a working one.
  s += F(",\"live\":");
  s += live ? F("true") : F("false");
  s += F(",\"seg\":[{\"id\":0,\"start\":0,\"stop\":");
  // The pixel count the daemon actually reads. WLED's `stop` is exclusive, so for a 99-LED
  // strip this is 99 — which is what wled.rs expects: it filters `stop` to 1..=4096 and uses
  // it directly as the count.
  s += LED_COUNT;
  s += F(",\"len\":");
  s += LED_COUNT;
  s += F(",\"grp\":1,\"spc\":0,\"of\":0,\"on\":true,\"frz\":false,\"bri\":255,\"cct\":127,\"col\":[");
  appendColor(s, state.col);
  s += ',';
  appendColor(s, state.col2);
  s += F(",[0,0,0]],\"fx\":");
  s += state.fx;
  s += F(",\"sx\":");
  s += state.sx;
  s += F(",\"ix\":");
  s += state.ix;
  s += F(",\"pal\":");
  s += state.pal;
  s += F(",\"sel\":true,\"rev\":false,\"mi\":false}]}");
}

static void buildInfo(String& s) {
  uint32_t now = millis();
  bool live = realtimeHolds(now);

  s = F("{\"ver\":\"");
  s += F(WLED_COMPAT_VERSION);
  s += F("\",\"vid\":2508200,\"leds\":{\"count\":");
  s += LED_COUNT;
  s += F(",\"rgbw\":false,\"wv\":0,\"maxpwr\":");
  s += LED_MILLIAMPS_BUDGET;
  s += F(",\"maxseg\":1},\"name\":\"");
  s += F(ORBIT_NODE_NAME);
  s += F("\",\"udpport\":");
  s += REALTIME_PORT;
  s += F(",\"live\":");
  s += live ? F("true") : F("false");
  // `lm` and `lip` are what wled.rs prints back to the user on a successful self-test:
  // "The strip confirms it: live=true via {lm}, source {lip}." Empty strings while nothing is
  // streaming, matching WLED.
  s += F(",\"lm\":\"");
  s += live ? realtime.protoName : "";
  s += F("\",\"lip\":\"");
  if (live) s += realtime.sourceIp.toString();
  s += F("\",\"ws\":-1,\"fxcount\":");
  s += EFFECT_COUNT;
  s += F(",\"palcount\":");
  s += PALETTE_COUNT;
  s += F(",\"arch\":\"esp32c3\",\"core\":\"");
  s += ESP.getSdkVersion();
  s += F("\",\"freeheap\":");
  s += ESP.getFreeHeap();
  s += F(",\"uptime\":");
  s += now / 1000;
  s += F(",\"ip\":\"");
  s += WiFi.localIP().toString();
  s += F("\",\"mac\":\"");
  s += WiFi.macAddress();
  // `brand` and `product` are where the truth lives. `ver` above claims a WLED version so
  // that clients parsing it keep working; anything that wants to know what it is really
  // talking to reads these, and `orbit`.
  s += F("\",\"brand\":\"Orbit\",\"product\":\"");
  s += F(ORBIT_NODE_NAME);
  s += F("\",\"orbit\":\"");
  s += F(ORBIT_NODE_VERSION);
  s += F("\"}");
}

// Effect and palette name lists, indexed by id.
//
// "RSVD" fills the gaps. That is WLED's own spelling for a reserved slot, so the phone app's
// dropdown shows something a WLED user already recognises as "not a real effect", rather than
// a blank or a plausible-looking name that does nothing.
static void buildEffectList(String& s) {
  s = F("[");
  for (uint16_t id = 0; id <= FX_MAX_ID; id++) {
    if (id) s += ',';
    s += '"';
    s += effectName(id);
    s += '"';
  }
  s += ']';
}

static void buildPaletteList(String& s) {
  s = F("[");
  for (uint8_t id = 0; id < PALETTE_COUNT; id++) {
    if (id) s += ',';
    s += '"';
    s += PALETTE_NAMES[id];
    s += '"';
  }
  s += ']';
}

// ── State mutation ──────────────────────────────────────────────────────────

// Apply a partial WLED state object. WLED merges rather than replaces, and the phone app
// depends on that: `setEffect` posts only {"seg":[{"id":0,"fx":N}]} and expects colour,
// brightness and power to survive.
static void applyStateJson(JsonDocument& doc) {
  JsonObject root = doc.as<JsonObject>();
  if (root.isNull()) return;

  if (!root["on"].isNull()) {
    // WLED accepts "t" as toggle. The extension's on/off switch sends a bool, but `/win&T=2`
    // and some clients send the string, so both are handled.
    JsonVariant v = root["on"];
    if (v.is<bool>()) setPower(v.as<bool>());
    else if (v.is<const char*>() && strcmp(v.as<const char*>(), "t") == 0) setPower(!state.on);
  }
  if (!root["bri"].isNull()) {
    state.bri = (uint8_t)constrain(root["bri"].as<int>(), 0, 255);
    // A non-zero brightness with no explicit `on` is a request to see the result. WLED behaves
    // the same way, and without it the app's brightness slider looks dead whenever the strip
    // happens to be off — it posts {"on":true,"bri":N}, but the extension's slider does not.
    // An explicit `on` in the same object always wins, hence the isNull() guard.
    if (state.bri > 0 && root["on"].isNull()) setPower(true);
  }
  if (!root["lor"].isNull()) {
    state.lor = (uint8_t)constrain(root["lor"].as<int>(), 0, 2);
  }

  JsonArray segs = root["seg"].as<JsonArray>();
  if (!segs.isNull()) {
    for (JsonObject seg : segs) {
      // Single segment only. This strip is one continuous four-sided loop
      // (docs/bias-lighting-setup-documentation.md), so multi-segment support would be
      // untestable here — and a feature nobody can test is a feature that is broken and does
      // not know it. `id` is read and anything other than 0 is ignored rather than silently
      // applied to segment 0, which would be the confusing failure.
      int id = seg["id"].isNull() ? 0 : seg["id"].as<int>();
      if (id != 0) continue;

      if (!seg["fx"].isNull()) {
        uint8_t fx = (uint8_t)constrain(seg["fx"].as<int>(), 0, 255);
        if (fx != state.fx) effectSelected(fx);
        state.fx = fx;
      }
      if (!seg["sx"].isNull()) state.sx = (uint8_t)constrain(seg["sx"].as<int>(), 0, 255);
      if (!seg["ix"].isNull()) state.ix = (uint8_t)constrain(seg["ix"].as<int>(), 0, 255);
      if (!seg["pal"].isNull()) state.pal = (uint8_t)constrain(seg["pal"].as<int>(), 0, 255);

      JsonArray cols = seg["col"].as<JsonArray>();
      if (!cols.isNull()) {
        uint8_t slot = 0;
        for (JsonArray c : cols) {
          if (slot > 1) break;
          // Tolerating a 4-element RGBW entry mirrors what the phone app already does on the
          // way in ("Primary colour as an 0xRRGGBB triple, tolerating RGBW entries") — the
          // fourth value is simply dropped, because this strip has no white channel.
          CRGB parsed = CRGB(c[0] | 0, c[1] | 0, c[2] | 0);
          if (slot == 0) state.col = parsed;
          else state.col2 = parsed;
          slot++;
        }
      }
    }
  }
}

// Reset reason as a word rather than a number.
//
// The ESP8266 firmware reports this and it earned its place there: a brownout and a watchdog
// reset look identical from the outside, and on this board a brownout is a *likely* fault —
// 99 LEDs at 55 mA can ask for more than the supply gives (see LED_MILLIAMPS_BUDGET). Reading
// "BROWNOUT" here instead of "3" is the difference between suspecting the power supply and
// suspecting the firmware.
static const char* resetReasonName() {
  switch (esp_reset_reason()) {
    case ESP_RST_POWERON: return "POWERON";
    case ESP_RST_EXT: return "EXTERNAL";
    case ESP_RST_SW: return "SOFTWARE";
    case ESP_RST_PANIC: return "PANIC";
    case ESP_RST_INT_WDT: return "INT_WDT";
    case ESP_RST_TASK_WDT: return "TASK_WDT";
    case ESP_RST_WDT: return "WDT";
    case ESP_RST_DEEPSLEEP: return "DEEPSLEEP";
    case ESP_RST_BROWNOUT: return "BROWNOUT";
    case ESP_RST_SDIO: return "SDIO";
    default: return "UNKNOWN";
  }
}

// ── Handlers ────────────────────────────────────────────────────────────────

static void sendJson(const String& body) {
  // No caching, explicitly. The phone app polls this and a cached state object is
  // indistinguishable from a strip that has stopped responding to commands.
  server.sendHeader(F("Cache-Control"), F("no-store"));
  // CORS open, matching the ESP8266's posture. The GNOME extension fetches this from a
  // JavaScript context, and daemon/src/integration/esp.rs already records the security model
  // for this network: "The device has no authentication whatsoever... The daemon is therefore
  // the auth boundary." Adding a token here and nowhere else would be theatre.
  server.sendHeader(F("Access-Control-Allow-Origin"), F("*"));
  server.send(200, F("application/json"), body);
}

static void handleGetState() {
  buildState(jsonOut);
  sendJson(jsonOut);
}

static void handlePostState() {
  JsonDocument doc;
  DeserializationError err = deserializeJson(doc, server.arg(F("plain")));
  if (err) {
    server.send(400, F("application/json"), F("{\"error\":\"malformed JSON\"}"));
    return;
  }
  applyStateJson(doc);
  // Return the merged result, which is what WLED does and what the app's comment expects.
  buildState(jsonOut);
  sendJson(jsonOut);
}

static void handleGetInfo() {
  buildInfo(jsonOut);
  sendJson(jsonOut);
}

static void handleGetEffects() {
  buildEffectList(jsonOut);
  sendJson(jsonOut);
}

static void handleGetPalettes() {
  buildPaletteList(jsonOut);
  sendJson(jsonOut);
}

// The combined document: state, info, effect names and palette names in one round trip. The
// built-in web page uses it so a page load is one request instead of four.
//
// Assembled into a single String and sent with a Content-Length, NOT streamed with
// setContentLength(CONTENT_LENGTH_UNKNOWN). Streaming would emit chunked transfer-encoding,
// and daemon/src/integration/http.rs — the hand-rolled client every Orbit-side call goes
// through — says plainly what it does not implement: "No chunked request bodies, no
// keep-alive, no HTTP/2", and its body reader only understands Content-Length or read-to-EOF.
// A chunked reply would come back to it with hex chunk-size lines interleaved into the JSON
// and fail to parse for a reason invisible from either end.
//
// The daemon does not currently fetch /json — it uses /json/state and /json/info, both of
// which set a Content-Length via send(). So this is a trap being removed before anything
// steps in it, not a bug being fixed. ~1.6 KB assembled, against 278 KB free.
static void handleGetAll() {
  String all;
  all.reserve(2048);
  all = F("{\"state\":");
  buildState(jsonOut);
  all += jsonOut;
  all += F(",\"info\":");
  buildInfo(jsonOut);
  all += jsonOut;
  all += F(",\"effects\":");
  buildEffectList(jsonOut);
  all += jsonOut;
  all += F(",\"palettes\":");
  buildPaletteList(jsonOut);
  all += jsonOut;
  all += F("}");
  sendJson(all);
}

// Orbit-native status. Not a WLED endpoint — it is the shape the ESP8266 already exposes at
// /api/status, which daemon/src/integration/esp.rs describes as reporting "clock, uptime,
// heap, rssi, stagger, boot count, reset reason, queue depth and a log ring". Two boards on
// one bench answering the same question in the same shape is worth the duplication.
//
// The fields chosen are the ones that answer the questions this firmware can actually be
// confusing about: is anything streaming, is it being ignored, did the microphone come up,
// and is the strip merely switched off.
// Start or stop streaming the microphone to a laptop.
//
//   POST /api/mic?on=1&port=1799        stream to whoever asked, on that port
//   POST /api/mic?on=1&host=a.b.c.d&port=N
//   POST /api/mic?on=0
//
// The destination defaults to **the client's own address**, which is the useful default and also the
// safer one: it means the node streams back to whoever asked rather than to an arbitrary address a
// passer-by named. An explicit host is still accepted, because the daemon may be behind a different
// interface from the one the request arrived on — this laptop is wired while the node is on Wi-Fi.
//
// There is no authentication here, and that is not new: this firmware has none anywhere, which is why
// docs/GOTCHAS.md and daemon/src/automation/mod.rs both record that **the daemon is the auth
// boundary** and the automation API binds loopback only. What this route adds to the existing risk is
// real and worth naming: on this LAN, anyone who can reach the node can ask it to send them the room's
// audio. The mitigation is the same one the rest of the system relies on — a trusted LAN — plus the
// fact that streaming is off unless asked and is reported in /api/status.
static void handleOrbitMic() {
  // Gain first, and independent of `on`, so it can be adjusted while a stream is already running —
  // which is the only practical way to tune it: change it, listen, change it again. Requiring a
  // stop/start would mean re-establishing the capture between every attempt.
#if MIC_ENABLED
  if (server.hasArg("gain")) {
    long g = server.arg("gain").toInt();
    // Accepted as a multiplier when it is small, or as raw Q8 when it is large. "gain=8" is what
    // somebody types; "gain=2048" is what the firmware stores. Anything under 64 cannot be a
    // sensible Q8 value (it would be a *reduction* below unity/4), so the two never collide.
    micSetStreamGain((uint16_t)(g < 64 ? g * 256 : g));
  }
#endif

  bool on = true;
  if (server.hasArg("on")) {
    String v = server.arg("on");
    on = !(v == "0" || v == "false" || v == "off");
  }

  if (!on) {
    micStreamStop();
    server.send(200, "application/json", "{\"ok\":true,\"streaming\":false}");
    return;
  }

#if !MIC_ENABLED
  server.send(503, "application/json",
              "{\"ok\":false,\"error\":\"this build has MIC_ENABLED 0\"}");
  return;
#else
  if (!audioAvailable()) {
    // Said rather than silently accepted: I2S failing to start is the one failure that would
    // otherwise look exactly like a silent room from the laptop end.
    server.send(503, "application/json",
                "{\"ok\":false,\"error\":\"the I2S microphone did not initialise\"}");
    return;
  }

  uint16_t port = 0;
  if (server.hasArg("port")) port = (uint16_t)server.arg("port").toInt();
  if (port == 0) {
    server.send(400, "application/json",
                "{\"ok\":false,\"error\":\"need ?port= to stream to\"}");
    return;
  }

  IPAddress dest = server.client().remoteIP();
  if (server.hasArg("host")) {
    IPAddress given;
    if (!given.fromString(server.arg("host"))) {
      server.send(400, "application/json",
                  "{\"ok\":false,\"error\":\"host is not an IP address\"}");
      return;
    }
    dest = given;
  }

  micStreamStart(dest, port);
  jsonOut = F("{\"ok\":true,\"streaming\":true,\"to\":\"");
  jsonOut += dest.toString();
  jsonOut += F(":");
  jsonOut += port;
  jsonOut += F("\",\"rate\":");
  jsonOut += MIC_SAMPLE_RATE;
  jsonOut += F(",\"format\":\"s16le-mono\"}");
  server.send(200, "application/json", jsonOut);
#endif
}

// ── /api/face — what the hub tells the display ──────────────────────────────
//
// GET /api/face?say=<text>          show a reply, then return to the eyes
//          &mood=happy|tired|angry|default
//          &listen=1|0              wake word landed / exchange over: eyes react either way
//          &hold=<ms>               override the auto-computed duration
//
// A GET with query parameters rather than a JSON POST, to match /api/mic and /api/status, and
// because the caller is a shell one-liner on the hub as often as it is code.
static void handleOrbitFace() {
#if FACE_ENABLED
  // listen=1 on the wake word, listen=0 when the exchange ends. Two calls rather than a timeout,
  // because the hub knows when it has stopped talking and the node can only guess.
  if (server.hasArg("listen")) {
    if (server.arg("listen") == "0") faceListenStop(); else faceListenStart();
  }
  if (server.hasArg("mood")) {
    String m = server.arg("mood");
    uint8_t v = FACE_NEUTRAL;
    if (m == "happy") v = FACE_HAPPY;
    else if (m == "tired") v = FACE_TIRED;
    else if (m == "angry") v = FACE_ANGRY;
    faceSetMood(v, (uint32_t)(server.hasArg("hold") ? server.arg("hold").toInt() : 6000));
  }
  if (server.hasArg("say")) {
    faceSay(server.arg("say").c_str());
  }
  server.send(200, F("application/json"),
              String(F("{\"ok\":true,\"face\":")) + (g_faceOk ? F("true") : F("false")) + F("}"));
#else
  server.send(200, F("application/json"), F("{\"ok\":false,\"face\":false}"));
#endif
}

static void handleOrbitStatus() {
  uint32_t now = millis();
  bool live = realtimeHolds(now);

  jsonOut = F("{\"product\":\"");
  jsonOut += F(ORBIT_NODE_NAME);
  jsonOut += F("\",\"version\":\"");
  jsonOut += F(ORBIT_NODE_VERSION);
  jsonOut += F("\",\"uptime_s\":");
  jsonOut += now / 1000;
  jsonOut += F(",\"boots\":");
  jsonOut += bootCount;
  jsonOut += F(",\"reset_reason\":\"");
  jsonOut += resetReasonName();
  jsonOut += F("\",\"heap_free\":");
  jsonOut += ESP.getFreeHeap();
  jsonOut += F(",\"heap_min\":");
  jsonOut += ESP.getMinFreeHeap();
  jsonOut += F(",\"wifi\":{\"connected\":");
  jsonOut += (WiFi.status() == WL_CONNECTED) ? F("true") : F("false");
  jsonOut += F(",\"rssi\":");
  // Cast is required, not cosmetic: WiFi.RSSI() returns int8_t, and Arduino's String would
  // resolve that to concat(char) and append the *character* with that code point. An RSSI of
  // -76 would emit a stray byte into the JSON instead of "-76", producing a document that
  // fails to parse for reasons invisible in the source.
  jsonOut += (int)WiFi.RSSI();
  jsonOut += F(",\"ip\":\"");
  jsonOut += WiFi.localIP().toString();
  jsonOut += F("\"},\"leds\":{\"count\":");
  jsonOut += LED_COUNT;
  jsonOut += F(",\"fps\":");
  jsonOut += FastLED.getFPS();
  jsonOut += F(",\"brightness\":");
  jsonOut += state.bri;
  jsonOut += F(",\"on\":");
  jsonOut += state.on ? F("true") : F("false");
  jsonOut += F(",\"effective_brightness\":");
  jsonOut += effectiveBrightness();
  jsonOut += F("},\"realtime\":{\"listening\":");
  jsonOut += realtimeListening() ? F("true") : F("false");
  jsonOut += F(",\"port\":");
  jsonOut += REALTIME_PORT;
  jsonOut += F(",\"holding\":");
  jsonOut += live ? F("true") : F("false");
  jsonOut += F(",\"source\":\"");
  if (realtime.active) jsonOut += realtime.sourceIp.toString();
  jsonOut += F("\",\"frames\":");
  jsonOut += realtime.frames;
  jsonOut += F(",\"dropped\":");
  jsonOut += realtime.framesDropped;
  // The field that explains the worst state this firmware can be in: frames arriving,
  // understood, and deliberately ignored because `lor` is non-zero. docs/archive/TASKS.md on the
  // equivalent WLED behaviour: "accepted, stored, and invisible — worse than failing,
  // because it looks like it worked."
  jsonOut += F(",\"overridden\":");
  jsonOut += realtime.framesOverridden;
  jsonOut += F(",\"lor\":");
  jsonOut += state.lor;
  jsonOut += F("},\"audio\":{\"mic\":");
  jsonOut += audioAvailable() ? F("true") : F("false");
  jsonOut += F(",\"level\":");
  jsonOut += audioLevel();
  // Streaming counters. A hole in the audio is invisible from the laptop end — it just looks like
  // the wake word was not said — so `dropped` has to be reported or a bad link is unfalsifiable.
  jsonOut += F(",\"streaming\":");
  jsonOut += micStreamActive() ? F("true") : F("false");
  jsonOut += F(",\"sent_bytes\":");
  jsonOut += micStreamSent();
  jsonOut += F(",\"dropped_samples\":");
  jsonOut += micStreamDropped();
  jsonOut += F(",\"tcp_connected\":");
  jsonOut += micStreamConnected() ? F("true") : F("false");
  // Reported so the gain in force is checkable rather than assumed. It is settable at runtime, so
  // "what is it set to now" is a real question with no other way to answer it.
  jsonOut += F(",\"stream_gain_q8\":");
  jsonOut += micStreamGainNow();
  jsonOut += F("},\"effect\":{\"id\":");
  jsonOut += state.fx;
  jsonOut += F(",\"name\":\"");
  jsonOut += effectName(state.fx);
  jsonOut += F("\"}}");
  sendJson(jsonOut);
}

// ── /win ────────────────────────────────────────────────────────────────────

// Legacy query endpoint, reached through onNotFound because the daemon sends `/win&FX=5`
// rather than `/win?FX=5`. With no '?' the WebServer treats the whole thing as the path and
// parses no arguments, so the raw URI is parsed here by hand.
//
// This is not a quirk worth working around at the daemon end: light.rs chose /win for a
// measured reason ("it answers in milliseconds on this device while the JSON endpoints
// stall"), and the `&` form is what WLED itself documents.
static bool handleWin(const String& uri) {
  if (!uri.startsWith(F("/win"))) return false;

  auto param = [&](const char* key, long& out) -> bool {
    String needle = String(key) + "=";
    int at = -1;
    // Match only after a separator, so FX= does not also match a hypothetical SFX=.
    for (int i = 0; i < (int)uri.length(); i++) {
      if (uri[i] != '&' && uri[i] != '?') continue;
      if (uri.startsWith(needle, i + 1)) { at = i + 1 + needle.length(); break; }
    }
    if (at < 0) return false;
    out = uri.substring(at).toInt();
    return true;
  };

  long v;
  if (param("FX", v)) {
    uint8_t fx = (uint8_t)constrain(v, 0, 255);
    if (fx != state.fx) effectSelected(fx);
    state.fx = fx;
  }
  if (param("FP", v)) state.pal = (uint8_t)constrain(v, 0, 255);
  if (param("SX", v)) state.sx = (uint8_t)constrain(v, 0, 255);
  if (param("IX", v)) state.ix = (uint8_t)constrain(v, 0, 255);
  if (param("A", v)) state.bri = (uint8_t)constrain(v, 0, 255);
  if (param("T", v)) setPower((v == 2) ? !state.on : (v != 0));
  long r, g, b;
  bool haveR = param("R", r), haveG = param("G", g), haveB = param("B", b);
  if (haveR || haveG || haveB) {
    state.col = CRGB(haveR ? constrain(r, 0, 255) : state.col.r,
                     haveG ? constrain(g, 0, 255) : state.col.g,
                     haveB ? constrain(b, 0, 255) : state.col.b);
  }
  if (param("LO", v)) state.lor = (uint8_t)constrain(v, 0, 2);

  // WLED answers /win with a small XML document. Kept minimal and kept XML: the daemon only
  // checks the status code, but anything else in the world that speaks /win expects to be
  // able to parse the reply, and a few dozen bytes is the entire reason light.rs prefers this
  // endpoint.
  String xml = F("<?xml version=\"1.0\" ?><vs><ac>");
  xml += effectiveBrightness();
  xml += F("</ac><cl>");
  xml += state.col.r;
  xml += F("</cl><cl>");
  xml += state.col.g;
  xml += F("</cl><cl>");
  xml += state.col.b;
  xml += F("</cl><fx>");
  xml += state.fx;
  xml += F("</fx><sx>");
  xml += state.sx;
  xml += F("</sx><ix>");
  xml += state.ix;
  xml += F("</ix><fp>");
  xml += state.pal;
  xml += F("</fp></vs>");
  server.send(200, F("text/xml"), xml);
  return true;
}

static void handleNotFound() {
  if (handleWin(server.uri())) return;
  // OPTIONS preflight, for the extension's fetch() calls.
  if (server.method() == HTTP_OPTIONS) {
    server.sendHeader(F("Access-Control-Allow-Origin"), F("*"));
    server.sendHeader(F("Access-Control-Allow-Methods"), F("GET,POST,OPTIONS"));
    server.sendHeader(F("Access-Control-Allow-Headers"), F("Content-Type"));
    server.send(204);
    return;
  }
  server.send(404, F("text/plain"), F("not found"));
}

// ── Setup ───────────────────────────────────────────────────────────────────

void setupApi() {
  jsonOut.reserve(1200);

  server.on("/", HTTP_GET, []() {
    server.sendHeader(F("Cache-Control"), F("no-store"));
    server.send_P(200, "text/html", ORBIT_NODE_PAGE);
  });

  server.on("/json/state", HTTP_GET, handleGetState);
  server.on("/json/state", HTTP_POST, handlePostState);
  server.on("/json/info", HTTP_GET, handleGetInfo);
  server.on("/json/eff", HTTP_GET, handleGetEffects);
  server.on("/json/pal", HTTP_GET, handleGetPalettes);
  server.on("/json", HTTP_GET, handleGetAll);
  // WLED accepts a POST to /json as an alias for /json/state; the WLED phone app uses it.
  server.on("/json", HTTP_POST, handlePostState);
  server.on("/api/mic", HTTP_ANY, handleOrbitMic);
  server.on("/api/status", HTTP_GET, handleOrbitStatus);
  server.on("/api/face", HTTP_ANY, handleOrbitFace);

  server.onNotFound(handleNotFound);
  server.begin();
}

void pollApi() {
  server.handleClient();
}
