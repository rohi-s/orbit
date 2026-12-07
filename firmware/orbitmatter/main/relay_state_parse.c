#include "relay_state_parse.h"

#include <stdlib.h>
#include <string.h>

/// Point just past `"key":` in `body`, or NULL if the key is absent.
///
/// A scanner, not a validator: it finds the key anywhere in the body. Acceptable because the only
/// producer is one `snprintf` in the ESP8266's `handleState()`, and a body that is not that shape ends
/// up reported as unknown either way.
///
/// **Pass the key with its quotes.** That is what stops a search for `fan` from matching `fan_src`,
/// which sits immediately after it in the real body and would yield the string `"intended"` — parsing
/// to no number, so the fan would silently read as unknown forever.
static const char *after_key(const char *body, const char *key)
{
    const char *p = strstr(body, key);
    if (p == NULL) return NULL;
    p = strchr(p + strlen(key), ':');
    return p == NULL ? NULL : p + 1;
}

/// Read one base-10 integer at `*p`, advancing `*p` past it. False if there is no number there, which
/// is how a truncated or reshaped body is caught rather than read as a zero.
static bool parse_int(const char **p, long *out)
{
    char *end = NULL;
    long v = strtol(*p, &end, 10);
    if (end == *p) return false;
    *p = end;
    *out = v;
    return true;
}

orbit_parse_result_t orbit_parse_state(const char *body, orbit_parsed_state_t *out)
{
    memset(out, 0, sizeof(*out));
    if (body == NULL) return ORBIT_PARSE_NO_RELAYS;

    const char *rp = after_key(body, "\"relays\"");
    if (rp != NULL) rp = strchr(rp, '[');
    if (rp == NULL) return ORBIT_PARSE_NO_RELAYS;
    rp++;

    for (int i = 0; i < ORBIT_PARSE_RELAYS; i++) {
        // Skip whatever separates the numbers rather than assuming exactly ",". Stops at ']' so a
        // short array is caught here instead of running on into the next key's digits — which is the
        // bug this loop is shaped to prevent: `"relays":[1,0]` would otherwise take `age_ms`'s first
        // digit as the third relay.
        while (*rp != '\0' && *rp != ']' && *rp != '-' && (*rp < '0' || *rp > '9')) rp++;

        long v;
        if (*rp == ']' || !parse_int(&rp, &v)) return ORBIT_PARSE_SHORT_RELAYS;
        out->relay_on[i] = v != 0;
    }

    long fan;
    const char *fp = after_key(body, "\"fan\"");
    if (fp != NULL && parse_int(&fp, &fan) && fan >= 0) {
        out->fan_known = true;
        out->fan_raw = fan;
    }

    long age;
    const char *ap = after_key(body, "\"age_ms\"");
    if (ap != NULL && parse_int(&ap, &age) && age >= 0) out->age_ms = (uint32_t)age;

    return ORBIT_PARSE_OK;
}
