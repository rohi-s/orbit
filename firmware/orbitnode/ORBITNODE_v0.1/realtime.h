// ─────────────────────────────────────────────────────────────────────────────
// realtime.h — the wire the daemon already speaks.
//
// ## This format is not a design decision. It is a measurement of existing code.
//
// daemon/src/integration/wled.rs is written, tested and running against the real strip. It
// sends, and this file must receive, exactly:
//
//     UDP to port 21324
//     byte 0 : 2            (DRGB)
//     byte 1 : 2            (hold seconds — HOLD_SECS in wled.rs)
//     bytes 2.. : r,g,b per LED, strip order, from pixel 0
//
// Its own unit test pins the layout down to the byte:
//
//     assert_eq!(buf, vec![2, HOLD_SECS, 1, 2, 3, 4, 5, 6]);
//     assert_eq!(2 + 99 * 3, 299);
//
// A 99-LED frame is 299 bytes, one datagram, no fragmentation. Stereo ambient arrives as an
// ordinary DRGB frame with the first ceil(n/2) pixels one colour and the rest another —
// `set_halves` in wled.rs builds it that way, and its comment explains the rounding: "An odd
// pixel count gives the extra pixel to the left half rather than dropping it... A dark pixel
// in the middle of a lit strip is far more visible than a one-pixel asymmetry." So there is
// nothing stereo-specific to implement here. The split is in the pixel data.
//
// WARLS, DRGBW and DNRGB are implemented too. Not because Orbit sends them — it does not —
// but because HyperHDR, the WLED phone app and `wled_realtime`-style scripts do, and this
// firmware is meant to be droppable into an installation that still has HyperHDR configured
// (docs/PROJECT_PLAN.md Phase 7 step 5: HyperHDR "stays" until the node surpasses it).
//
// ## Why this listener cannot starve the web server
//
// The failure this firmware exists to remove, from docs/archive/RECON.md §6.3, measured by A/B on the
// real device: with HyperHDR streaming, "0 of 15 HTTP requests succeeded and ping showed 83%
// packet loss"; with it stopped, "14 of 15 succeeded, 0% loss". The diagnosis: "50 realtime
// packets/sec starves the ESP32-C3's web server."
//
// That starvation is a scheduling problem, not a bandwidth one. WLED serves HTTP from an
// asynchronous server driven by the lwIP TCP/IP task, which competes with the UDP path at
// task priority. Here both live in `loop()`: pollRealtime() drains a bounded number of
// packets and returns, then the HTTP server gets its turn, every single iteration. Neither
// can lock the other out, because neither is in charge of when the other runs.
//
// The bound is the load-bearing part. Without REALTIME_MAX_PACKETS_PER_POLL, a fast sender
// would keep this function fed for ever and reinvent the same bug in a different file.
// ─────────────────────────────────────────────────────────────────────────────
#pragma once

#include <WiFiUdp.h>
#include "config.h"
#include "state.h"

// WLED realtime protocol ids, byte 0.
#define RT_WARLS 1
#define RT_DRGB 2
#define RT_DRGBW 3
#define RT_DNRGB 4

// One datagram, sized for the largest thing that can arrive in one. DNRGB is the only
// protocol here that can legitimately fill it.
#define RT_BUFFER_SIZE 1472

// See the module note. Drains a burst without ever becoming the whole loop.
#define REALTIME_MAX_PACKETS_PER_POLL 8

static WiFiUDP rtUdp;
static uint8_t rtBuf[RT_BUFFER_SIZE];
static bool rtListening = false;

void setupRealtime() {
  rtListening = rtUdp.begin(REALTIME_PORT);
}

bool realtimeListening() {
  return rtListening;
}

// Convert the packet's hold byte into the deadline this firmware will actually use.
//
// 255 means "hold until told otherwise" in WLED, and it is kept because HyperHDR uses it.
// Everything else gets REALTIME_GRACE_MS added — see config.h for the measured 2002 ms
// inter-frame gap that motivates it.
static inline uint32_t holdFromByte(uint8_t timeoutSecs) {
  if (timeoutSecs == 255) return RealtimeState::HOLD_INDEFINITE;
  return (uint32_t)timeoutSecs * 1000UL + REALTIME_GRACE_MS;
}

// Apply one packet. Returns false if it was malformed.
static bool applyRealtimePacket(const uint8_t* p, int len, IPAddress from, uint32_t now) {
  if (len < 2) return false;

  const uint8_t proto = p[0];
  const uint8_t* body = p + 2;
  int bodyLen = len - 2;

  // Book-keeping happens before the `lor` check on purpose. "Ignore realtime until the
  // stream stops" (lor == 1) can only expire if the firmware keeps noticing that the stream
  // has not stopped — see expireRealtime() in state.h.
  realtime.lastPacketMs = now;
  realtime.holdMs = holdFromByte(p[1]);
  realtime.sourceIp = from;
  realtime.active = true;
  // "UDP" exactly, not a prettier string. daemon/src/integration/light.rs records what it
  // observed from the real device — "WLED reports `live=true, lm=UDP, lip=<this laptop>`" —
  // and wled.rs prints this field back to the user in its self-test. Changing the spelling
  // would make a passing test read like a failing one.
  realtime.protoName = "UDP";

  if (state.lor != 0) {
    realtime.framesOverridden++;
    return true;  // understood, deliberately not painted
  }

  switch (proto) {
    case RT_DRGB: {
      uint16_t n = min((uint16_t)(bodyLen / 3), (uint16_t)LED_COUNT);
      for (uint16_t i = 0; i < n; i++) {
        leds[i] = CRGB(body[i * 3], body[i * 3 + 1], body[i * 3 + 2]);
      }
      // A short frame leaves the tail as it was rather than blacking it. wled.rs pads its own
      // frames to the strip length ("A short pixel list must not leave the tail of the strip
      // showing stale colour"), so a short frame from Orbit cannot happen; from anything else
      // it means the sender thinks the strip is shorter, and holding the tail is less
      // alarming than a hard dark edge.
      break;
    }
    case RT_DRGBW: {
      uint16_t n = min((uint16_t)(bodyLen / 4), (uint16_t)LED_COUNT);
      for (uint16_t i = 0; i < n; i++) {
        // The white channel is folded in additively. This strip is WS2812B — plain RGB, no
        // white LED (docs/bias-lighting-setup-documentation.md) — so discarding W would make
        // an RGBW sender's whites come out dim and tinted, and there is no fourth channel to
        // send it to.
        uint8_t w = body[i * 4 + 3];
        leds[i] = CRGB(qadd8(body[i * 4], w), qadd8(body[i * 4 + 1], w), qadd8(body[i * 4 + 2], w));
      }
      break;
    }
    case RT_WARLS: {
      // Sparse: index, r, g, b per pixel. Only the named pixels change, which is the whole
      // reason the protocol exists.
      int count = bodyLen / 4;
      for (int i = 0; i < count; i++) {
        uint8_t idx = body[i * 4];
        if (idx >= LED_COUNT) continue;  // a sender with a longer strip in mind
        leds[idx] = CRGB(body[i * 4 + 1], body[i * 4 + 2], body[i * 4 + 3]);
      }
      break;
    }
    case RT_DNRGB: {
      // Like DRGB but with a 16-bit big-endian start index, so a strip longer than one
      // datagram can be sent in pieces.
      if (bodyLen < 2) return false;
      uint16_t start = ((uint16_t)body[0] << 8) | body[1];
      const uint8_t* px = body + 2;
      int pxLen = bodyLen - 2;
      uint16_t n = pxLen / 3;
      for (uint16_t i = 0; i < n; i++) {
        uint16_t target = start + i;
        if (target >= LED_COUNT) break;
        leds[target] = CRGB(px[i * 3], px[i * 3 + 1], px[i * 3 + 2]);
      }
      break;
    }
    default:
      // Counted rather than silently dropped. An unrecognised first byte usually means a
      // sender configured for DDP (port 4048) or E1.31 (5568) is pointed at this port, and
      // that is invisible from the sending end — it looks exactly like a dead strip.
      realtime.framesDropped++;
      return false;
  }

  realtime.frames++;
  return true;
}

// Drain up to REALTIME_MAX_PACKETS_PER_POLL datagrams.
//
// All of them are applied, in arrival order, rather than skipping to the newest. DRGB frames
// do overwrite each other so skipping would be harmless, but WARLS and DNRGB are *partial*
// updates — dropping one loses those pixels for good.
void pollRealtime(uint32_t now) {
  if (!rtListening) return;
  for (uint8_t i = 0; i < REALTIME_MAX_PACKETS_PER_POLL; i++) {
    int len = rtUdp.parsePacket();
    if (len <= 0) return;
    if (len > RT_BUFFER_SIZE) {
      // Discard the datagram, otherwise the oversized one stays at the head of the queue and
      // every subsequent frame is stuck behind it.
      //
      // clear(), not flush(). On esp32 core 3.x NetworkUDP::flush() is deprecated precisely
      // because it was ambiguous — Print::flush() means "finish transmitting" while this call
      // site needs "drop what was received". They differ by exactly the bug this branch
      // exists to avoid.
      rtUdp.clear();
      realtime.framesDropped++;
      continue;
    }
    int got = rtUdp.read(rtBuf, len);
    if (got <= 0) return;
    applyRealtimePacket(rtBuf, got, rtUdp.remoteIP(), now);
  }
}
