// Native tests for `orbit_parse_state`. Build and run:
//
//     cc -Wall -Wextra -Werror -I../main -o /tmp/t test_relay_state_parse.c ../main/relay_state_parse.c && /tmp/t
//
// No ESP-IDF, no hardware, no flash cycle. The bodies below are the literal output of the `snprintf`
// calls in `firmware/nodemcu/NODEMCU_v1.6/NODEMCU_v1.6.ino` (`handleState`), copied rather than
// invented — a test built from a remembered format would agree with a wrong parser.

#include <stdio.h>
#include <string.h>

#include "relay_state_parse.h"

static int failures;

#define CHECK(cond, ...)                                     \
    do {                                                     \
        if (!(cond)) {                                       \
            printf("  FAIL %s:%d — ", __func__, __LINE__);   \
            printf(__VA_ARGS__);                             \
            printf("\n");                                    \
            failures++;                                      \
        }                                                    \
    } while (0)

/// The real success body, with the fan running.
static void the_ordinary_body(void)
{
    const char *body =
        "{\"src\":\"measured\",\"relays\":[0,1,0],\"fan\":2,\"fan_src\":\"intended\",\"age_ms\":1200}";
    orbit_parsed_state_t s;
    CHECK(orbit_parse_state(body, &s) == ORBIT_PARSE_OK, "should parse");
    CHECK(!s.relay_on[0], "main light should be off");
    CHECK(s.relay_on[1], "night light should be on");
    CHECK(!s.relay_on[2], "fan power should be off");
    CHECK(s.fan_known && s.fan_raw == 2, "fan should be 2, got known=%d raw=%ld", s.fan_known,
          s.fan_raw);
    CHECK(s.age_ms == 1200, "age_ms should be 1200, got %u", s.age_ms);
}

/// All three on, and the top of the fan range.
static void everything_on(void)
{
    const char *body =
        "{\"src\":\"measured\",\"relays\":[1,1,1],\"fan\":4,\"fan_src\":\"intended\",\"age_ms\":0}";
    orbit_parsed_state_t s;
    CHECK(orbit_parse_state(body, &s) == ORBIT_PARSE_OK, "should parse");
    CHECK(s.relay_on[0] && s.relay_on[1] && s.relay_on[2], "all three should be on");
    CHECK(s.fan_known && s.fan_raw == 4, "fan should be 4");
    CHECK(s.age_ms == 0, "age_ms 0 is a legitimate reading, not a missing one");
}

/// **The one that matters most.** `fan_src` sits immediately after `fan` in the real body and its
/// value is the string "intended". Searching for `fan` without quotes finds `fan_src` first in some
/// orderings and parses no number at all — the fan would read as unknown forever, on a device where
/// that looks like an Arduino fault.
static void fan_src_does_not_shadow_fan(void)
{
    // Deliberately reordered so a naive `strstr(body, "fan")` hits `fan_src` first.
    const char *body =
        "{\"src\":\"measured\",\"relays\":[1,0,1],\"fan_src\":\"intended\",\"fan\":3,\"age_ms\":50}";
    orbit_parsed_state_t s;
    CHECK(orbit_parse_state(body, &s) == ORBIT_PARSE_OK, "should parse");
    CHECK(s.fan_known && s.fan_raw == 3, "fan should be 3 even with fan_src first, got known=%d raw=%ld",
          s.fan_known, s.fan_raw);
}

/// `-1` is the Arduino saying it could not infer the speed. It must not become speed 0: the fan may
/// be running, and reporting 0 would show a running fan as off in Google Home.
static void a_fan_of_minus_one_is_unknown_not_off(void)
{
    const char *body =
        "{\"src\":\"measured\",\"relays\":[1,1,1],\"fan\":-1,\"fan_src\":\"intended\",\"age_ms\":300}";
    orbit_parsed_state_t s;
    CHECK(orbit_parse_state(body, &s) == ORBIT_PARSE_OK, "should still parse the relays");
    CHECK(!s.fan_known, "fan -1 must be unknown");
    CHECK(s.relay_on[2], "the fan's power relay is measured and stays trustworthy");
}

/// A short array must be refused, not padded. Without the `]` check the loop would read `age_ms`'s
/// first digit as the third relay — a wrong state rather than an absent one, which is worse.
static void a_short_relays_array_is_refused(void)
{
    const char *body = "{\"src\":\"measured\",\"relays\":[1,0],\"fan\":2,\"age_ms\":900}";
    orbit_parsed_state_t s;
    CHECK(orbit_parse_state(body, &s) == ORBIT_PARSE_SHORT_RELAYS, "a 2-element array must be refused");
}

/// The two real 503 bodies. They carry an `error` string and no state. The caller is not supposed to
/// pass these in at all, but if it ever does they must not parse as "everything off".
static void the_error_bodies_never_parse_as_state(void)
{
    const char *never_spoke =
        "{\"error\":\"no state received from the Arduino yet. Check the return wire: Arduino D1 (TX) "
        "-> level shifter -> NodeMCU D1, common ground.\"}";
    const char *stale =
        "{\"error\":\"state is stale (17004 ms since the Arduino last spoke). It may have reset, or "
        "the return wire is loose.\"}";

    orbit_parsed_state_t s;
    CHECK(orbit_parse_state(never_spoke, &s) == ORBIT_PARSE_NO_RELAYS, "the no-state body has no relays");
    CHECK(orbit_parse_state(stale, &s) == ORBIT_PARSE_NO_RELAYS, "the stale body has no relays");

    // The stale body contains "17004", and a looser scanner could find a number and believe it.
    CHECK(s.age_ms == 0, "no digits from an error string may leak into age_ms, got %u", s.age_ms);
}

/// `/api/status` is the clock/heap/log endpoint and carries no relay state. An earlier draft of the
/// header named it as the source, so this pins that mistake: its body must be refused rather than
/// mined for whatever numbers it happens to contain.
static void the_status_endpoint_body_is_refused(void)
{
    const char *status =
        "{\"t\":\"20:14\",\"sync\":1,\"min\":1214,\"dow\":1,\"up\":98311,\"heap\":31240,"
        "\"rssi\":-52,\"ip\":\"192.168.1.20\",\"stag\":15,\"boots\":37,\"rst\":\"External System\","
        "\"q\":0,\"log\":[]}";
    orbit_parsed_state_t s;
    CHECK(orbit_parse_state(status, &s) == ORBIT_PARSE_NO_RELAYS,
          "/api/status must not parse as relay state");
}

/// Defensive, not expected: truncation at the transport, and a NULL.
static void malformed_input_is_refused_rather_than_guessed(void)
{
    orbit_parsed_state_t s;
    CHECK(orbit_parse_state("", &s) == ORBIT_PARSE_NO_RELAYS, "an empty body has no relays");
    CHECK(orbit_parse_state(NULL, &s) == ORBIT_PARSE_NO_RELAYS, "NULL must not crash");
    CHECK(orbit_parse_state("{\"relays\":[1,", &s) == ORBIT_PARSE_SHORT_RELAYS, "truncated mid-array");
    CHECK(orbit_parse_state("{\"relays\":", &s) == ORBIT_PARSE_NO_RELAYS, "no array at all");
    CHECK(orbit_parse_state("{\"relays\":[]}", &s) == ORBIT_PARSE_SHORT_RELAYS, "an empty array");
}

/// Whitespace is not in the firmware's output today, but a reformat of that `snprintf` should not
/// silently break the bridge.
static void whitespace_is_tolerated(void)
{
    const char *body = "{ \"relays\" : [ 1 , 0 , 1 ] , \"fan\" : 2 , \"age_ms\" : 40 }";
    orbit_parsed_state_t s;
    CHECK(orbit_parse_state(body, &s) == ORBIT_PARSE_OK, "spaced-out JSON should still parse");
    CHECK(s.relay_on[0] && !s.relay_on[1] && s.relay_on[2], "states should survive the spaces");
    CHECK(s.fan_known && s.fan_raw == 2, "fan should survive the spaces");
}

int main(void)
{
    the_ordinary_body();
    everything_on();
    fan_src_does_not_shadow_fan();
    a_fan_of_minus_one_is_unknown_not_off();
    a_short_relays_array_is_refused();
    the_error_bodies_never_parse_as_state();
    the_status_endpoint_body_is_refused();
    malformed_input_is_refused_rather_than_guessed();
    whitespace_is_tolerated();

    if (failures == 0) {
        printf("  all relay_state_parse tests passed\n");
        return 0;
    }
    printf("  %d check(s) failed\n", failures);
    return 1;
}
