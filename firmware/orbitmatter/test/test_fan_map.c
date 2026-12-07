// Native tests for the fan mapping. Build and run:
//
//     cc -Wall -Wextra -Werror -I../main -o /tmp/tf test_fan_map.c ../main/fan_map.c && /tmp/tf

#include <stdio.h>

#include "fan_map.h"

static int failures;

#define CHECK(cond, ...)                                     \
    do {                                                     \
        if (!(cond)) {                                       \
            printf("  FAIL %s:%d — ", __func__, __LINE__);    \
            printf(__VA_ARGS__);                             \
            printf("\n");                                    \
            failures++;                                      \
        }                                                    \
    } while (0)

/// The five speeds map onto the five round percentages, and the top of the range is reachable — the
/// failure a wrong PERCENT_PER_SPEED would cause, and the one that looks like a broken fan.
static void speeds_map_to_round_percentages(void)
{
    const uint8_t expect[] = { 0, 25, 50, 75, 100 };
    for (uint8_t s = 0; s <= ORBIT_FAN_SPEEDS; s++) {
        CHECK(orbit_percent_from_speed(s) == expect[s], "speed %u should be %u%%, got %u%%", s,
              expect[s], orbit_percent_from_speed(s));
    }
}

/// Every speed survives a round trip through percent. If this fails, a client reading back what it
/// just wrote sees a different figure.
static void speed_survives_a_round_trip(void)
{
    for (uint8_t s = 0; s <= ORBIT_FAN_SPEEDS; s++) {
        uint8_t back = orbit_speed_from_percent(orbit_percent_from_speed(s));
        CHECK(back == s, "speed %u round-tripped to %u", s, back);
    }
}

/// **Rounding, not truncation.** With truncation 60 % and 74 % would both land on speed 2; 60 % is
/// nearer to 50 % than to 75 %, and 74 % is nearer to 75 %.
static void percent_rounds_to_the_nearest_speed(void)
{
    CHECK(orbit_speed_from_percent(60) == 2, "60%% is nearest speed 2, got %u",
          orbit_speed_from_percent(60));
    CHECK(orbit_speed_from_percent(74) == 3, "74%% is nearest speed 3, got %u",
          orbit_speed_from_percent(74));
    CHECK(orbit_speed_from_percent(13) == 1, "13%% rounds up to speed 1, got %u",
          orbit_speed_from_percent(13));
    CHECK(orbit_speed_from_percent(12) == 0, "12%% rounds down to off, got %u",
          orbit_speed_from_percent(12));
    CHECK(orbit_speed_from_percent(1) == 0, "1%% rounds to off, got %u", orbit_speed_from_percent(1));
}

/// A percent above 100 is out of spec but must clamp, not wrap — `speed * 25` on a wrapped value would
/// send the controller a speed it answers 400 to.
static void percent_is_clamped_not_wrapped(void)
{
    CHECK(orbit_speed_from_percent(101) == ORBIT_FAN_SPEEDS, "101%% should clamp to the top speed");
    CHECK(orbit_speed_from_percent(200) == ORBIT_FAN_SPEEDS, "200%% should clamp to the top speed");
    CHECK(orbit_speed_from_percent(255) == ORBIT_FAN_SPEEDS, "255%% should clamp to the top speed");
    CHECK(orbit_percent_from_speed(9) == 100, "a speed above the maximum should clamp to 100%%");
}

/// **Nothing but 0 may produce Off.** A mode of Off switches the fan's power relay, so a thresholding
/// mistake here would stop the fan on a request to run it slowly.
static void only_zero_percent_is_off(void)
{
    CHECK(orbit_fan_mode_from_percent(0) == ORBIT_FAN_MODE_OFF, "0%% is Off");
    for (uint8_t p = 1; p <= 100; p++) {
        CHECK(orbit_fan_mode_from_percent(p) != ORBIT_FAN_MODE_OFF,
              "%u%% must not read as Off", p);
    }
}

static void modes_are_thirds(void)
{
    CHECK(orbit_fan_mode_from_percent(25) == ORBIT_FAN_MODE_LOW, "25%% is Low");
    CHECK(orbit_fan_mode_from_percent(33) == ORBIT_FAN_MODE_LOW, "33%% is still Low");
    CHECK(orbit_fan_mode_from_percent(34) == ORBIT_FAN_MODE_MEDIUM, "34%% is Medium");
    CHECK(orbit_fan_mode_from_percent(50) == ORBIT_FAN_MODE_MEDIUM, "50%% is Medium");
    CHECK(orbit_fan_mode_from_percent(66) == ORBIT_FAN_MODE_MEDIUM, "66%% is still Medium");
    CHECK(orbit_fan_mode_from_percent(67) == ORBIT_FAN_MODE_HIGH, "67%% is High");
    CHECK(orbit_fan_mode_from_percent(100) == ORBIT_FAN_MODE_HIGH, "100%% is High");
}

/// The documented information loss, pinned so it is a decision rather than a surprise: speeds 3 and 4
/// both read as High.
static void speeds_three_and_four_both_read_high(void)
{
    CHECK(orbit_fan_mode_from_percent(orbit_percent_from_speed(3)) == ORBIT_FAN_MODE_HIGH,
          "speed 3 reads High");
    CHECK(orbit_fan_mode_from_percent(orbit_percent_from_speed(4)) == ORBIT_FAN_MODE_HIGH,
          "speed 4 reads High");
    // And percent still tells them apart, which is what makes the loss acceptable.
    CHECK(orbit_percent_from_speed(3) != orbit_percent_from_speed(4),
          "percent must still distinguish speeds 3 and 4");
}

/// A mode a client writes must land on a speed that actually runs the fan — Low becoming speed 0 would
/// mean "fan low" switched it off.
static void every_running_mode_produces_a_running_speed(void)
{
    const uint8_t running[] = { ORBIT_FAN_MODE_LOW, ORBIT_FAN_MODE_MEDIUM, ORBIT_FAN_MODE_HIGH,
                                ORBIT_FAN_MODE_ON, ORBIT_FAN_MODE_AUTO, ORBIT_FAN_MODE_SMART };
    for (unsigned i = 0; i < sizeof(running) / sizeof(running[0]); i++) {
        uint8_t pct = orbit_percent_from_fan_mode(running[i]);
        uint8_t speed = orbit_speed_from_percent(pct);
        CHECK(speed >= 1, "mode %u gave %u%% -> speed %u, which does not run", running[i], pct, speed);
        CHECK(speed <= ORBIT_FAN_SPEEDS, "mode %u gave speed %u, above the maximum", running[i], speed);
    }
    CHECK(orbit_percent_from_fan_mode(ORBIT_FAN_MODE_OFF) == 0, "Off is the only mode that stops it");
}

/// Off is the only mode that stops the fan, including for values outside the enum.
static void unknown_modes_run_rather_than_stop(void)
{
    for (uint8_t m = 7; m < 20; m++) {
        CHECK(orbit_speed_from_percent(orbit_percent_from_fan_mode(m)) >= 1,
              "an unrecognised mode %u must not be read as a request to stop", m);
    }
}

int main(void)
{
    speeds_map_to_round_percentages();
    speed_survives_a_round_trip();
    percent_rounds_to_the_nearest_speed();
    percent_is_clamped_not_wrapped();
    only_zero_percent_is_off();
    modes_are_thirds();
    speeds_three_and_four_both_read_high();
    every_running_mode_produces_a_running_speed();
    unknown_modes_run_rather_than_stop();

    if (failures == 0) {
        printf("  all fan_map tests passed\n");
        return 0;
    }
    printf("  %d check(s) failed\n", failures);
    return 1;
}
