// Reading the ESP8266's `/api/state` body. Pure C, no ESP-IDF — so it can be compiled and tested on a
// laptop, which is the only reason it is a separate file from `relay_bridge.c`.
//
// Why it is worth separating. A parser is the classic thing that reads correctly and behaves wrongly:
// every failure mode here ("all three lights report off", "the fan is stuck at 0") looks like a wiring
// fault or a Matter problem on the device, and none of them is visible in review. `daemon/`'s tests and
// `android/app/src/test/` exist for the same reason — the slider bug that read fine and behaved
// terribly. See `test/test_relay_state_parse.c`, which feeds it the exact strings the firmware's
// `snprintf` produces, including both of its 503 bodies.
//
// The shape being parsed, from `handleState()` in `firmware/nodemcu/NODEMCU_v1.6/NODEMCU_v1.6.ino`:
//
//     {"src":"measured","relays":[0,1,0],"fan":2,"fan_src":"intended","age_ms":1200}

#pragma once

#include <stdbool.h>
#include <stdint.h>

/// Relays the controller reports. Three: main light, night light, fan power.
///
/// Deliberately not taken from `relay_bridge.h` — this file stays free of that include so the tests
/// need no ESP headers. `relay_bridge.c` asserts at compile time that the two agree.
#define ORBIT_PARSE_RELAYS 3

typedef enum {
    /// Every relay state was read.
    ORBIT_PARSE_OK = 0,
    /// No `relays` array at all. A 200 in this shape means the firmware changed under us — a
    /// different problem from a quiet Arduino, and ours to fix rather than the wiring's.
    ORBIT_PARSE_NO_RELAYS,
    /// The array was there but ran out early. Caught explicitly so a short array cannot read the
    /// following key's digits as a relay state.
    ORBIT_PARSE_SHORT_RELAYS,
} orbit_parse_result_t;

typedef struct {
    /// Measured on the Arduino's optocouplers, so these survive someone using the wall switch.
    bool relay_on[ORBIT_PARSE_RELAYS];
    /// False when `fan` is absent or negative. **-1 is the Arduino saying it could not infer the
    /// speed, which is not the same as speed 0** — the fan may well be running.
    bool fan_known;
    /// The device's figure, unclamped. Clamping belongs to the caller, which is the part that knows
    /// what range Matter is offering.
    long fan_raw;
    /// The device's own `age_ms`: since the Arduino last spoke, not since we last polled. 0 when
    /// absent.
    uint32_t age_ms;
} orbit_parsed_state_t;

/// Parse a `/api/state` success body.
///
/// On anything but `ORBIT_PARSE_OK`, `*out` is left zeroed and must not be read as state — the caller
/// reports unknown instead. Never call this with a 503 body; those carry an `error` string and no
/// state, and are the device's own way of saying it does not know.
orbit_parse_result_t orbit_parse_state(const char *body, orbit_parsed_state_t *out);
