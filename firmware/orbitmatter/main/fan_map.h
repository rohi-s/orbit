// Translating between our fan's 0-4 speed and Matter's FanControl cluster. Pure C, no esp-matter — so
// it can be tested on a laptop, for the same reason `relay_state_parse.h` is separate.
//
// ── Why this needs testing rather than reading ────────────────────────────────────────────────────
//
// It is four small functions of arithmetic, and every one of them can be wrong in a way that reads
// fine: a truncation instead of a rounding makes 74 % and 50 % the same speed; an off-by-one in the
// mode thresholds makes "medium" mean high; a percent-per-step derived from the wrong constant makes
// the top of the range unreachable. On the device these present as "the fan ignores Google Home", and
// none of them is visible in a diff. `daemon/`'s and `android/`'s tests exist for exactly this shape
// of bug.
//
// ── The mismatch being papered over ───────────────────────────────────────────────────────────────
//
// Ours is a power relay plus a 0-4 speed (`GET /changeSpeed?speed=0..4`). Matter's FanControl, in this
// esp-matter's default (legacy) data model, has **no `multi_speed` feature** — so there is no 0-4
// `SpeedSetting` to map onto. What it has is `FanMode` (Off/Low/Medium/High/On/Auto/Smart) and
// `PercentSetting`, which are also the two Google Home supports well.
//
// So percent is the real control — it is the only one with the resolution for four steps — and mode is
// a coarse view of it. Speeds 3 and 4 both read as High. That loss is deliberate and in the direction
// that costs least: a mode is a coarse request to begin with, and percent still carries the detail.

#pragma once

#include <stdbool.h>
#include <stdint.h>

// Included from `matter_endpoints.cpp`, which is C++. Without this the C++ side mangles these names
// and the link fails on four undefined references — which is exactly what happened first.
#ifdef __cplusplus
extern "C" {
#endif

/// Highest speed the relay controller accepts, verified against `handleFanSpeed` in the ESP8266's
/// firmware, which rejects anything above it with a 400.
///
/// Deliberately duplicated from `relay_bridge.h` rather than included from it, so these tests need no
/// ESP headers. `matter_endpoints.cpp` asserts at compile time that the two agree.
#define ORBIT_FAN_SPEEDS 4

/// Matter's `FanControl::FanModeEnum`, as plain integers.
///
/// Duplicated for the same reason, and `matter_endpoints.cpp` static-asserts each one against
/// `chip::app::Clusters::FanControl::FanModeEnum`. Writing them out here rather than including
/// Matter's headers is what keeps this module testable; asserting them there is what stops the
/// duplication from drifting into a silent wrong answer.
#define ORBIT_FAN_MODE_OFF    0
#define ORBIT_FAN_MODE_LOW    1
#define ORBIT_FAN_MODE_MEDIUM 2
#define ORBIT_FAN_MODE_HIGH   3
#define ORBIT_FAN_MODE_ON     4
#define ORBIT_FAN_MODE_AUTO   5
#define ORBIT_FAN_MODE_SMART  6

/// Percent (0-100) to one of our speeds (0-4), to the **nearest** step.
///
/// Rounds rather than truncates. A client sending 60 % means "a bit over half"; truncation would put
/// 60 % and 50 % on the same speed while sending 74 % to speed 2 as well.
uint8_t orbit_speed_from_percent(uint8_t percent);

/// One of our speeds (0-4) as a percent: 0, 25, 50, 75, 100.
uint8_t orbit_percent_from_speed(uint8_t speed);

/// A `FanMode` for a percent. Off at 0, then Low / Medium / High by third.
uint8_t orbit_fan_mode_from_percent(uint8_t percent);

/// The percent a `FanMode` a client wrote asks for.
///
/// `On`, `Auto` and `Smart` all become 100 %. There is no automatic mode here to offer, and reading
/// "on" as full speed is better than reading it as "no change" — a client that says on expects the fan
/// to move.
uint8_t orbit_percent_from_fan_mode(uint8_t mode);

#ifdef __cplusplus
}
#endif
