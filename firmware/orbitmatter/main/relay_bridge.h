// Bridging Matter's on/off attributes to the relay controller's HTTP API.
//
// The relays live on a separate ESP8266 (`firmware/nodemcu/NODEMCU_v1.6`), not on this chip. So a
// Matter client saying "turn on the main light" becomes an HTTP request to that board, and the honest
// question this file answers is: what does Matter get told, and when?
//
// ── An earlier draft of this file was wrong, and the correction is most of its content ─────────────
//
// It stated that "the ESP8266 exposes `GET /toggleRelay?relay=1..3`, which flips the relay. There is
// no absolute endpoint", and built the hard half of the design on that: read `/api/status` first,
// toggle only if the state differs, serialise requests per relay, hold a pending intent until a read
// confirms it, and refuse outright when the state is unknown. All of that was **unnecessary**, and it
// was written from memory of the API rather than from the firmware.
//
// `NODEMCU_v1.6.ino:815` has, and documents:
//
//     GET /api/setRelay?relay=1-3&on=0|1 — set a light ABSOLUTELY.
//
// It is idempotent, it goes through `enqueueAction()` so the stagger still applies, and its own
// comment explains why it is absolute all the way down: `{"ON":n}`/`{"OFF":n}` on the Arduino have
// always been absolute, because that board checks its own optocouplers and flips a relay only when the
// measured state differs. The capability existed and was reachable only from schedules; the HTTP layer
// merely never exposed it.
//
// So the read-then-toggle machinery is deleted. **This file keeps no state of its own for writing** —
// there is no race to widen, no pending intent, and no reason to refuse a write because a read has not
// landed yet. Worth keeping the mistake visible because it cost the wrong design first: the project
// rule "read the thing you are replacing" applies to our *own* firmware too, not only to HyperHDR.
//
// ── The stagger is not ours to violate, and not ours to duplicate ──────────────────────────────────
//
// Still true, and the reason `/api/setRelay` is safe to call back to back. `processActionQueue` on the
// ESP8266 holds a 12-deep queue and spaces mains switching by `staggerDs` (1.5 s by default), measured
// from when an action actually *runs* rather than when it was queued — so a stalled loop drains paced
// instead of dumping. Inrush on a shared supply is the reason; it is a real brownout risk.
//
// Two consequences:
//
//   1. **We may fire requests back to back.** The device serialises them. Adding a second stagger here
//      would not be belt-and-braces, it would be a duplicate delay on top of the real one — the same
//      mistake `docs/GOTCHAS.md` records for the daemon and any UI.
//
//   2. **We must not report success immediately.** A Matter client that sets three endpoints at once
//      will see the third relay close ~3 s later. Reporting the attribute as changed the moment the
//      HTTP request is accepted would make Google Home show a light as on while it is still off, and
//      the user would learn to distrust the display. So the attribute follows the *device's* reported
//      state, read back, not our intent.
//
// ── Where the state comes from, and why "unknown" needs no inference ───────────────────────────────
//
// `GET /api/state` — **not** `/api/status`, which is the clock/heap/log endpoint and carries no relay
// state at all (the earlier draft named the wrong one):
//
//     {"src":"measured","relays":[0,1,0],"fan":2,"fan_src":"intended","age_ms":1200}
//
// `relays` is what the Arduino *measured* on its optocouplers, which is exactly what a Matter
// attribute should report: it stays correct after somebody uses the wall switch. `fan` is the
// intended speed (`fan_src` says so) because a triac's speed cannot be measured back, and `-1` there
// means the Arduino could not infer it.
//
// The device answers **503 with an `error` string** when it has never heard from the Arduino, or when
// the last word is older than `STATE_STALE_MS` (16 s — three missed 5 s heartbeats). So "I do not
// know" is a real answer we are *given*, not something to infer from a timeout. `known == false` in
// the struct below carries it through to Matter unchanged, because a client cannot tell a stale guess
// from a fresh reading and should not be asked to.
//
// ── Fan speed ─────────────────────────────────────────────────────────────────────────────────────
//
// `GET /changeSpeed?speed=0..4` sets it outright. Note the range is **0-4**, not 0-5 as first written
// here — five steps counting off, and the controller rejects anything higher with a 400.
//
// ── Reaching the board ────────────────────────────────────────────────────────────────────────────
//
// `guard()` on the ESP8266 is DNS-rebinding protection and nothing else: it inspects the Host header
// and admits IP literals, single-label names and `.local`. There is **no token and no auth**, so
// addressing the board by its static `192.168.1.20` passes. Checked, because a bridge that silently
// received 403s would look exactly like a bridge that could not reach the network.

#pragma once

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// Which relay an endpoint drives. Ordered as the room is, not as the wiring is.
///
/// **Zero-based here, one-based on the wire.** `/api/setRelay?relay=` takes 1-3 and rejects 0 with a
/// 400, so every request adds one. Kept zero-based in C because these index arrays, including the
/// `relays` array the device returns.
typedef enum {
    ORBIT_RELAY_MAIN = 0,
    ORBIT_RELAY_NIGHT = 1,
    ORBIT_RELAY_FAN = 2,
    ORBIT_RELAY_COUNT
} orbit_relay_t;

/// What we last *heard* from the relay controller, as opposed to what we asked for.
typedef struct {
    /// Measured on the Arduino's optocouplers, so this survives someone using the wall switch.
    bool on;
    /// Fan only; the *intended* speed, because a triac's speed cannot be read back. 0 when off.
    /// Ignored for the two lights.
    uint8_t speed;
    /// Whether the figures above came from the device at all. False before the first successful read,
    /// and whenever the device answered 503 — which it does when the Arduino has gone quiet. A Matter
    /// attribute should be reported as unknown rather than as a stale guess, because a client cannot
    /// tell the difference.
    bool known;
    /// The device's own `age_ms`: how long since the Arduino last spoke, not since we last polled.
    /// The device already refuses to answer past 16 s, so this is for reporting rather than judging.
    uint32_t age_ms;
} orbit_relay_state_t;

/// Ask the relay controller to put one relay in a definite state.
///
/// Absolute and idempotent — `/api/setRelay` handles both, so this needs no knowledge of the current
/// state and never has to refuse for want of one.
///
/// Returns as soon as the request is accepted, which is **not** when the relay moves: the device
/// queues it behind the inrush stagger. The caller must not treat this as confirmation; the attribute
/// is updated by `orbit_relay_poll` when the device reports the new state.
///
/// `false` means only that the request did not reach the device (or it answered non-2xx). Nothing here
/// ever infers a state from a failure — "I could not tell it" and "it is off" call for different
/// things to appear on somebody's phone.
bool orbit_relay_set(orbit_relay_t which, bool on);

/// Fan speed, 0 to `ORBIT_FAN_MAX_SPEED`. 0 is off. Absolute; `/changeSpeed` needs no read first.
bool orbit_relay_set_fan_speed(uint8_t speed);

/// Told when a relay's reported state changes — including when it becomes *unknown*, which is a
/// change a Matter client needs to see as much as an on/off is.
///
/// Called from the poller's task, never from a Matter thread, and never while the bridge holds its
/// lock — so an observer may call `orbit_relay_get` without deadlocking. It must not block for long:
/// the next poll waits behind it.
///
/// Why an observer rather than having the poller call into Matter directly: it keeps this file plain C
/// with no esp-matter include, which is what lets `relay_state_parse.c` and this module be built and
/// tested on a laptop. The Matter side subscribes; the bridge stays ignorant of it.
typedef void (*orbit_relay_observer_t)(orbit_relay_t which, orbit_relay_state_t state);

/// Register the observer. One only; a second call replaces the first. Pass NULL to stop.
void orbit_relay_set_observer(orbit_relay_observer_t observer);

/// The last state read back from the device. Never blocks; see `orbit_relay_poll`.
orbit_relay_state_t orbit_relay_get(orbit_relay_t which);

/// Read the controller's state and update what Matter reports.
///
/// Called from a task rather than from the Matter attribute handler, because that handler runs on the
/// Matter stack's own thread and an HTTP round trip to a device whose server is known to stall for
/// seconds would block the stack. The same reason the daemon reads this device asynchronously.
void orbit_relay_poll(void);

/// Start the poller. Idempotent.
void orbit_relay_bridge_start(void);

/// Highest fan speed the controller accepts.
///
/// **4, verified against `handleFanSpeed` in the ESP8266's firmware**, which rejects anything above it
/// with a 400. Written as 5 here first, from memory rather than from the source — the kind of guess
/// that would have surfaced as a Matter level control whose top of the range silently did nothing.
#define ORBIT_FAN_MAX_SPEED 4

#ifdef __cplusplus
}
#endif
