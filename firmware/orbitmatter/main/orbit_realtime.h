// The ambient stream: WLED's realtime UDP protocols, ported off `orbitnode/ORBITNODE_v0.1/realtime.h`.
//
// ── The wire format is a measurement, not a design ────────────────────────────────────────────────
//
// It was confirmed from both ends before a line of this was written.
//
// The sender, `daemon/src/integration/wled.rs`, builds every ambient frame in four lines:
//
//     let mut buf = Vec::with_capacity(2 + px.len() * 3);
//     buf.push(PROTO_DRGB);        // 2
//     buf.push(HOLD_SECS);         // 2
//     for p in px { buf.extend_from_slice(p); }   // r,g,b per LED, strip order, from pixel 0
//
// and its own unit test pins the layout down to the byte — `assert_eq!(buf, vec![2, HOLD_SECS, 1, 2,
// 3, 4, 5, 6])`. Port 21324, fixed in WLED and not configurable per install. At 99 LEDs a full frame
// is 2 + 99*3 = 299 bytes: one datagram, no fragmentation.
//
// Stereo ambient needs nothing here. `set_halves` in wled.rs builds an ordinary DRGB frame with the
// first ceil(n/2) pixels one colour and the rest another, so the split is in the pixel data.
//
// ── The four protocols, and why three of them are here at all ─────────────────────────────────────
//
// WARLS (1), DRGB (2), DRGBW (3), DNRGB (4). Orbit only ever sends DRGB. The other three are carried
// over verbatim from the Arduino build, whose comment gives the reason: HyperHDR, the WLED phone app
// and `wled_realtime`-style scripts do send them, and this firmware is meant to be droppable into an
// installation that still has HyperHDR configured. Anything else in byte 0 is counted as a drop
// rather than ignored — an unrecognised first byte usually means a sender configured for DDP (port
// 4048) or E1.31 (5568) is pointed at this port, and from the sending end that looks exactly like a
// dead strip.
//
// ── What is different from the Arduino build, and why ─────────────────────────────────────────────
//
// **The decode is a pure function.** `orbit_realtime_decode` has no socket and no FreeRTOS in it, so
// `test/test_orbit_protocol.c` compiles it on the laptop. This is the split that matters: a protocol
// decoder is the classic module that reads correctly and drops frames on hardware, and the failures
// worth catching — a truncated datagram, a sender that thinks the strip is longer, a DNRGB start
// index past the end — are all reachable in a unit test and none of them are reachable by looking.
//
// **The starvation bound moved rather than vanished.** The Arduino version drained at most
// `REALTIME_MAX_PACKETS_PER_POLL` datagrams per `loop()` iteration, because the failure this listener
// exists to avoid is measured: with HyperHDR streaming, "0 of 15 HTTP requests succeeded and ping
// showed 83% packet loss"; with it stopped, "14 of 15 succeeded, 0% loss" — 50 realtime packets/sec
// starves the C3's web server. Here the listener is its own task, so cooperative fairness is no
// longer the mechanism; the scheduler is. The bound is kept anyway, as a yield after every burst, so
// a flood cannot spin this task against `esp_http_server`'s worker at the same priority.
//
// **Partial protocols need a persistent frame.** `orbit_led_submit_frame` takes a whole frame, but
// WARLS and DNRGB are *partial* updates — they name some pixels and leave the rest alone. So the
// listener keeps one frame buffer across packets, decodes into it, and submits all of it. That is
// also why every datagram is applied in arrival order rather than skipping to the newest: dropping a
// DRGB frame is invisible, dropping a WARLS frame loses those pixels for good.

#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "orbit_state.h"

#ifdef __cplusplus
extern "C" {
#endif

// ── The wire ──────────────────────────────────────────────────────────────────────────────────────

/// Protocol ids, byte 0. These are WLED's numbers, not ours.
#define ORBIT_RT_WARLS 1
#define ORBIT_RT_DRGB 2
#define ORBIT_RT_DRGBW 3
#define ORBIT_RT_DNRGB 4

/// One datagram, sized for the largest thing that can arrive in one over a 1500-byte MTU. DNRGB is
/// the only protocol here that can legitimately fill it: 1472 - 2 header - 2 start index = 1468
/// bytes, 489 pixels.
#define ORBIT_RT_BUFFER_SIZE 1472

/// Datagrams handled back-to-back before the listener yields. See the module note: the number is
/// carried over from the Arduino build, where it was the whole anti-starvation mechanism, and is kept
/// here as a belt-and-braces yield rather than as the mechanism.
#define ORBIT_RT_MAX_PACKETS_PER_BURST 8

// ── The pure decoder ──────────────────────────────────────────────────────────────────────────────

typedef enum {
    ORBIT_RT_DECODE_OK = 0,        ///< understood; `info` describes what was written
    ORBIT_RT_DECODE_TOO_SHORT,     ///< fewer than 2 bytes, or a DNRGB body with no start index
    ORBIT_RT_DECODE_UNKNOWN_PROTO, ///< byte 0 is not one of the four; `proto`/`hold_ms` still filled
} orbit_rt_decode_t;

/// What one packet did. Filled for every result except `TOO_SHORT`, where nothing is knowable.
typedef struct {
    uint8_t proto;         ///< byte 0, as received
    uint32_t hold_ms;      ///< byte 1 run through `orbit_realtime_hold_ms`
    uint16_t pixels;       ///< pixels actually written into `frame`
    uint16_t first;        ///< lowest index written; 0 when `pixels` is 0
    uint16_t last;         ///< highest index written; 0 when `pixels` is 0
    uint16_t out_of_range; ///< pixels the packet addressed past the end of `frame`, and we dropped
    bool from_zero;        ///< the packet rewrote `frame[0 .. pixels)` — true for DRGB/DRGBW only
} orbit_rt_frame_t;

/// Turn one datagram into pixels.
///
/// `frame` is the caller's persistent buffer of `frame_len` pixels, **not** an output-only scratch
/// area: WARLS and DNRGB write only the pixels they name and everything else must survive. `info` may
/// be NULL if the caller only wants the status.
///
/// No socket, no FreeRTOS, no logging, no globals — the point of the whole exercise. Malformed input
/// is a return value, never a crash and never a partial write past `frame_len`.
orbit_rt_decode_t orbit_realtime_decode(const uint8_t *pkt, size_t len,
                                        orbit_rgb_t *frame, uint16_t frame_len,
                                        orbit_rt_frame_t *info);

/// The hold deadline byte 1 asks for, in milliseconds.
///
/// 255 means "hold until told otherwise" in WLED and is kept because HyperHDR uses it. Everything
/// else gets `ORBIT_REALTIME_GRACE_MS` added: the daemon sends `HOLD_SECS = 2` and its own comment
/// explains that two seconds is about fifty lost frames at 25 fps, so expiring at exactly 2000 ms
/// would flicker the strip back to its effect on a single late datagram.
uint32_t orbit_realtime_hold_ms(uint8_t timeout_secs);

// ── The listener ──────────────────────────────────────────────────────────────────────────────────

#ifdef ESP_PLATFORM

#include "esp_err.h"

/// Bind UDP `ORBIT_REALTIME_PORT` and start the listener task. Idempotent.
///
/// **Call after commissioning**, alongside `orbit_led_start`, for the same reason: free heap is
/// ~36 KiB at bootup and only reaches ~102-112 KiB once BLE is released. This module wants about
/// 1.8 KiB of static buffers plus a 4 KiB stack.
esp_err_t orbit_realtime_start(void);

/// Whether the socket is currently bound.
///
/// `orbit_http.c` reports `realtime.listening` as `null` and says why — "whether the UDP socket is
/// bound is the listener's fact and there is no accessor for it". This is that accessor. It is left
/// unwired: `orbit_http.c` belongs to another change in flight and is not touched here.
bool orbit_realtime_listening(void);

/// Retire a stream that has stopped sending.
///
/// Called by the listener task whenever a receive times out. Exposed because it is also the only
/// thing that can complete `lor == 1`'s contract — see the note on it in `orbit_realtime.c`.
void orbit_realtime_expire(uint32_t now_ms);

#endif  // ESP_PLATFORM

#ifdef __cplusplus
}
#endif
