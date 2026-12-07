#include "fan_map.h"

/// 100 / 4 = 25. Derived rather than written, so changing ORBIT_FAN_SPEEDS cannot leave a stale 25
/// behind — which would make the top of the range unreachable and look like a firmware fault.
#define PERCENT_PER_SPEED (100 / ORBIT_FAN_SPEEDS)

uint8_t orbit_speed_from_percent(uint8_t percent)
{
    if (percent > 100) percent = 100;
    // + half a step, so this rounds to nearest instead of truncating.
    uint8_t speed = (uint8_t)((percent + PERCENT_PER_SPEED / 2) / PERCENT_PER_SPEED);
    return speed > ORBIT_FAN_SPEEDS ? ORBIT_FAN_SPEEDS : speed;
}

uint8_t orbit_percent_from_speed(uint8_t speed)
{
    if (speed > ORBIT_FAN_SPEEDS) speed = ORBIT_FAN_SPEEDS;
    return (uint8_t)(speed * PERCENT_PER_SPEED);
}

uint8_t orbit_fan_mode_from_percent(uint8_t percent)
{
    if (percent == 0) return ORBIT_FAN_MODE_OFF;
    if (percent <= 33) return ORBIT_FAN_MODE_LOW;
    if (percent <= 66) return ORBIT_FAN_MODE_MEDIUM;
    return ORBIT_FAN_MODE_HIGH;
}

uint8_t orbit_percent_from_fan_mode(uint8_t mode)
{
    switch (mode) {
    case ORBIT_FAN_MODE_OFF:    return 0;
    case ORBIT_FAN_MODE_LOW:    return 25;
    case ORBIT_FAN_MODE_MEDIUM: return 50;
    case ORBIT_FAN_MODE_HIGH:   return 100;
    // On / Auto / Smart, and anything unrecognised. Full speed rather than no change: see fan_map.h.
    default:                    return 100;
    }
}
