// The relay bridge. See `relay_bridge.h` for the contract and for why this file is much smaller than
// the design it replaced — `/api/setRelay` is absolute and idempotent, so there is no read-then-toggle
// and no write-side state to keep.

#include "relay_bridge.h"

#include "relay_state_parse.h"

#include <stdio.h>
#include <string.h>

#include "esp_http_client.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "freertos/task.h"

static const char *TAG = "orbit_relay";

// The parser deliberately does not include `relay_bridge.h`, so that its tests need no ESP headers.
// This is the seam where the two counts must agree, checked at compile time rather than trusted.
_Static_assert(ORBIT_PARSE_RELAYS == ORBIT_RELAY_COUNT,
               "relay_state_parse.h and relay_bridge.h disagree on how many relays exist");

// The relay controller's static address, set in its own firmware (`local_IP(192,168,1,111)`), so this
// is not a DHCP guess. An IP literal rather than a hostname on purpose: `guard()` over there admits IP
// literals unconditionally, whereas mDNS resolution is one more thing to fail at boot on a network the
// bridge has only just joined.
#ifndef ORBIT_RELAY_HOST
#define ORBIT_RELAY_HOST "192.168.1.20"
#endif

// Generous, because the ESP8266's single-threaded web server genuinely does stall for seconds while it
// services OTA or drains its action queue. A short timeout here would turn "busy" into "unreachable"
// and drop the Matter attribute to unknown for no reason.
#define ORBIT_HTTP_TIMEOUT_MS 6000

// Long enough that the bridge is not a traffic source of its own, short enough that a wall-switch
// press shows up in Google Home while the user is still standing there. The Arduino only speaks every
// 5 s, so polling faster than that cannot learn anything new.
#define ORBIT_POLL_INTERVAL_MS 5000

// `/api/state` is ~90 bytes today; 512 leaves room for the error strings, which are prose and longer
// than the success case.
#define ORBIT_RESPONSE_MAX 512

static orbit_relay_state_t s_state[ORBIT_RELAY_COUNT];
static SemaphoreHandle_t s_lock;
static TaskHandle_t s_task;
static orbit_relay_observer_t s_observer;

// ── HTTP ──────────────────────────────────────────────────────────────────────────────────────────

/// GET `path`, collecting up to `ORBIT_RESPONSE_MAX` bytes of body into `out` when `out` is non-NULL.
///
/// Returns the HTTP status, or -1 if the request could not be performed at all. The distinction
/// matters: a 503 is the device telling us it does not know its own state, which is information, while
/// -1 is the network failing, which is a different thing to report.
static int orbit_http_get(const char *path, char *out, size_t out_len)
{
    char url[160];
    snprintf(url, sizeof(url), "http://%s%s", ORBIT_RELAY_HOST, path);

    esp_http_client_config_t cfg = {
        .url = url,
        .method = HTTP_METHOD_GET,
        .timeout_ms = ORBIT_HTTP_TIMEOUT_MS,
        // The default is to follow redirects and retry; this device does neither, and a retry inside
        // the client would re-send a *write* we may not want re-sent. Writes here are idempotent, so
        // this is belt rather than braces, but it keeps the request count honest.
        .disable_auto_redirect = true,
    };

    esp_http_client_handle_t client = esp_http_client_init(&cfg);
    if (client == NULL) {
        ESP_LOGE(TAG, "could not create an HTTP client for %s", path);
        return -1;
    }

    int status = -1;
    esp_err_t err = esp_http_client_open(client, 0);
    if (err != ESP_OK) {
        ESP_LOGW(TAG, "%s unreachable: %s", path, esp_err_to_name(err));
        goto done;
    }

    // Must be fetched before the status line is valid.
    if (esp_http_client_fetch_headers(client) < 0) {
        ESP_LOGW(TAG, "%s: no headers", path);
        goto done;
    }
    status = esp_http_client_get_status_code(client);

    if (out != NULL && out_len > 0) {
        int n = esp_http_client_read_response(client, out, (int)out_len - 1);
        out[n > 0 ? n : 0] = '\0';
    }

done:
    esp_http_client_close(client);
    esp_http_client_cleanup(client);
    return status;
}

// ── Writes ────────────────────────────────────────────────────────────────────────────────────────

bool orbit_relay_set(orbit_relay_t which, bool on)
{
    if (which < 0 || which >= ORBIT_RELAY_COUNT) return false;

    // +1: zero-based in C, one-based on the wire. `relay=0` is a 400 over there.
    char path[64];
    snprintf(path, sizeof(path), "/api/setRelay?relay=%d&on=%d", (int)which + 1, on ? 1 : 0);

    int status = orbit_http_get(path, NULL, 0);
    if (status < 200 || status > 299) {
        ESP_LOGW(TAG, "setRelay %d -> %d failed (status %d)", (int)which + 1, on ? 1 : 0, status);
        return false;
    }

    // Deliberately does NOT write s_state. The relay has not moved yet — it is queued behind the
    // inrush stagger — and the attribute must follow the device's measured state, not our intent.
    // Poll once promptly so the confirmation does not wait a whole interval, then let the poller
    // carry it; the notify is why the task waits with a timeout rather than a plain delay.
    if (s_task != NULL) xTaskNotifyGive(s_task);
    return true;
}

bool orbit_relay_set_fan_speed(uint8_t speed)
{
    if (speed > ORBIT_FAN_MAX_SPEED) {
        // Refused here rather than sent: the device answers 400, and a Matter level control whose top
        // of the range silently did nothing is exactly the bug the header's closing note is about.
        ESP_LOGW(TAG, "fan speed %u is above the controller's maximum of %d", speed,
                 ORBIT_FAN_MAX_SPEED);
        return false;
    }

    char path[48];
    snprintf(path, sizeof(path), "/changeSpeed?speed=%u", speed);

    int status = orbit_http_get(path, NULL, 0);
    if (status < 200 || status > 299) {
        ESP_LOGW(TAG, "changeSpeed %u failed (status %d)", speed, status);
        return false;
    }

    if (s_task != NULL) xTaskNotifyGive(s_task);
    return true;
}

// ── Reads ─────────────────────────────────────────────────────────────────────────────────────────

void orbit_relay_set_observer(orbit_relay_observer_t observer)
{
    s_observer = observer;
}

/// Publish one relay's state to the observer, if it changed.
///
/// Called with the lock **released**, on purpose: an observer is expected to call back into
/// `orbit_relay_get` (to read the fan's speed alongside its relay, say), and doing that while we held
/// the mutex would deadlock on the first notification. So the comparison happens under the lock, the
/// call does not.
static void orbit_announce(orbit_relay_t which, orbit_relay_state_t before, orbit_relay_state_t after)
{
    if (s_observer == NULL) return;

    // `age_ms` moves on every poll and is not a state change — announcing on it would wake Matter five
    // times a minute to say nothing. `known` is included because becoming unknown is exactly the
    // transition a client must see.
    bool changed = before.known != after.known || before.on != after.on ||
                   (which == ORBIT_RELAY_FAN && before.speed != after.speed);
    if (changed) s_observer(which, after);
}

/// Mark every relay unknown. Used whenever the device cannot tell us — which is a state to report, not
/// a state to paper over with the last thing we happened to hear.
static void orbit_forget(void)
{
    if (s_lock == NULL) return;  // nothing to forget before the bridge starts; see orbit_relay_get
    orbit_relay_state_t before[ORBIT_RELAY_COUNT], after[ORBIT_RELAY_COUNT];

    xSemaphoreTake(s_lock, portMAX_DELAY);
    for (int i = 0; i < ORBIT_RELAY_COUNT; i++) {
        before[i] = s_state[i];
        s_state[i].known = false;
        after[i] = s_state[i];
    }
    xSemaphoreGive(s_lock);

    for (int i = 0; i < ORBIT_RELAY_COUNT; i++) orbit_announce((orbit_relay_t)i, before[i], after[i]);
}

void orbit_relay_poll(void)
{
    char body[ORBIT_RESPONSE_MAX];
    int status = orbit_http_get("/api/state", body, sizeof(body));

    if (status != 200) {
        // 503 is the device saying the Arduino has gone quiet (never spoke, or older than its 16 s
        // staleness limit). Anything else is worse. Both mean the same thing to Matter: unknown.
        if (status == 503) {
            ESP_LOGI(TAG, "the controller does not know its own state yet");
        } else {
            ESP_LOGW(TAG, "/api/state returned %d", status);
        }
        orbit_forget();
        return;
    }

    // Parsed by `relay_state_parse.c`, which is pure C and has native tests — every failure mode of
    // this parse ("all three lights report off", "the fan is stuck at 0") looks like an Arduino or
    // Matter fault on the device and is invisible in review.
    //
    // Hand-written rather than cJSON, and the reason has been narrowed since it was first written
    // here. cJSON **is** reachable in the Matter build — `espressif/cjson` is a declared dependency of
    // esp_matter, so it resolves into `managed_components/` and its header is on the path. What is
    // true is that nothing links it today (`nm` on the ELF finds no cJSON symbols; --gc-sections drops
    // it), so using it would add ~30 KB rather than cost nothing. With ~570 KiB of headroom that is
    // affordable — it is simply not worth it *here*, because this body is one flat object emitted by a
    // single `snprintf` in `handleState()`.
    //
    // The distinction matters for anything with a different input: this parser is safe only because
    // its producer is known. Client-supplied JSON should use cJSON, not this.
    orbit_parsed_state_t parsed;
    orbit_parse_result_t r = orbit_parse_state(body, &parsed);
    if (r != ORBIT_PARSE_OK) {
        // A 200 whose body is the wrong shape is a firmware mismatch, not a quiet Arduino. Logged
        // distinctly because the fix is different: this one is ours, not the wiring's.
        ESP_LOGW(TAG, "/api/state did not parse (%s) - firmware mismatch?",
                 r == ORBIT_PARSE_NO_RELAYS ? "no relays array" : "short relays array");
        orbit_forget();
        return;
    }

    uint8_t fan_speed = 0;
    if (parsed.fan_known) {
        fan_speed = (uint8_t)(parsed.fan_raw > ORBIT_FAN_MAX_SPEED ? ORBIT_FAN_MAX_SPEED
                                                                   : parsed.fan_raw);
    }

    orbit_relay_state_t before[ORBIT_RELAY_COUNT], after[ORBIT_RELAY_COUNT];

    xSemaphoreTake(s_lock, portMAX_DELAY);
    for (int i = 0; i < ORBIT_RELAY_COUNT; i++) {
        before[i] = s_state[i];
        s_state[i].on = parsed.relay_on[i];
        s_state[i].age_ms = parsed.age_ms;
        s_state[i].known = true;

        if (i == ORBIT_RELAY_FAN) {
            // The fan's *power* relay is measured like any other, so `on` is trustworthy. Its speed
            // is not measurable, so the two halves of this endpoint have different confidence: only
            // the speed can be unknown while the relay is known.
            s_state[i].speed = parsed.fan_known ? fan_speed : 0;
        }
        after[i] = s_state[i];
    }
    xSemaphoreGive(s_lock);

    for (int i = 0; i < ORBIT_RELAY_COUNT; i++) orbit_announce((orbit_relay_t)i, before[i], after[i]);
}

orbit_relay_state_t orbit_relay_get(orbit_relay_t which)
{
    orbit_relay_state_t copy = { .on = false, .speed = 0, .known = false, .age_ms = 0 };
    if (which < 0 || which >= ORBIT_RELAY_COUNT) return copy;

    // The lock does not exist until `orbit_relay_bridge_start()` has run, and that now waits for the
    // network — so anything asking before then must get "unknown" rather than a NULL semaphore.
    //
    // This boot-looped the node on the bench: `app_main`'s status loop calls this from the moment it
    // starts, and `xSemaphoreTake(NULL, ...)` trips `configASSERT(xQueue)` in queue.c. Returning
    // unknown is not a workaround but the honest answer — before the bridge has spoken to the relay
    // controller, nothing here is known.
    if (s_lock == NULL) return copy;

    // The lock does not exist until `orbit_relay_bridge_start()` has run, and that now waits for the
    // network — so anything asking before then must get "unknown" rather than a NULL semaphore.
    //
    // This crashed the node on the bench: `app_main`'s status loop calls this every ten seconds from
    // the moment it boots, `xSemaphoreTake(NULL, ...)` hits `configASSERT(xQueue)` in queue.c, and the
    // node boot-looped. Returning unknown is not a workaround, it is the honest answer — before the
    // bridge has spoken to the controller, nothing here is known.
    if (s_lock == NULL) return copy;

    xSemaphoreTake(s_lock, portMAX_DELAY);
    copy = s_state[which];
    xSemaphoreGive(s_lock);
    return copy;
}

// ── The poller ────────────────────────────────────────────────────────────────────────────────────

static void orbit_relay_task(void *arg)
{
    (void)arg;
    for (;;) {
        orbit_relay_poll();
        // Waits for the interval, but a write wakes it early so a Matter client sees its own change
        // confirmed in about the time the stagger takes rather than in a whole poll interval.
        // Cleared on entry so several writes in a row collapse into one extra poll.
        ulTaskNotifyTake(pdTRUE, pdMS_TO_TICKS(ORBIT_POLL_INTERVAL_MS));
    }
}

void orbit_relay_bridge_start(void)
{
    if (s_task != NULL) return;  // idempotent, as documented

    if (s_lock == NULL) {
        s_lock = xSemaphoreCreateMutex();
        if (s_lock == NULL) {
            ESP_LOGE(TAG, "no memory for the state lock; the bridge will not start");
            return;
        }
    }

    // Everything starts unknown. Reporting "off" before the first read would be a guess, and it is the
    // guess most likely to be wrong at boot — the lights are usually on when somebody is setting this
    // up.
    for (int i = 0; i < ORBIT_RELAY_COUNT; i++) {
        s_state[i].on = false;
        s_state[i].speed = 0;
        s_state[i].known = false;
        s_state[i].age_ms = 0;
    }

    // 4 KB: the JSON is small, but esp_http_client plus TLS-less socket setup is not, and a stack
    // overflow here would look like a Matter crash rather than a bridge one.
    if (xTaskCreate(orbit_relay_task, "orbit_relay", 4096, NULL, 4, &s_task) != pdPASS) {
        ESP_LOGE(TAG, "could not start the relay poller");
        s_task = NULL;
    }
}
