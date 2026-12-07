// Entry point.
//
// Thin on purpose: the ordering that matters (endpoints, then observer, then bridge, then Matter) lives
// in `matter_endpoints.cpp` so it is stated once. What is left here is the loop that logs what the
// bridge believes, which exists so the "unknown rather than off" behaviour is observable on a board
// that cannot reach the relay controller — asserting it in a comment is not the same as seeing it.
//
// Still to come, and the reason this is not the finished firmware: the node's own application code
// (`effects.h`, `state.h`, `ui.h`, `realtime.h`, `persist.h`, `webpage.h`, and `api.h` rewritten on
// `esp_http_server`). Those must start **after** commissioning, not from here — free heap is ~36 KiB
// at bootup and only reaches ~102-112 KiB once BLE is released. The hook is `kCommissioningComplete`
// in `matter_endpoints.cpp`. See README.md for the measurements.

#include "esp_err.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

#include "relay_bridge.h"

/// Defined in `matter_endpoints.cpp`. It creates the three endpoints, subscribes to the bridge, starts
/// the bridge and then starts Matter — in that order, so the first successful poll is not missed.
esp_err_t orbit_matter_start(void);

static const char *TAG = "orbitmatter";

void app_main(void)
{
    ESP_LOGI(TAG, "orbitmatter starting");

    // Starts the bridge itself, after registering the observer. Not called here as well: doing both
    // would be harmless (the bridge is idempotent) but it would put the ordering in two places.
    ESP_ERROR_CHECK(orbit_matter_start());

    // Report what the bridge believes, so the "unknown rather than off" behaviour is observable on a
    // board with no network rather than only asserted in a comment.
    const char *names[] = { "main light", "night light", "fan power" };
    for (;;) {
        for (int i = 0; i < ORBIT_RELAY_COUNT; i++) {
            orbit_relay_state_t s = orbit_relay_get((orbit_relay_t)i);
            if (!s.known) {
                ESP_LOGI(TAG, "%s: unknown", names[i]);
            } else if (i == ORBIT_RELAY_FAN) {
                ESP_LOGI(TAG, "%s: %s, speed %u (age %ums)", names[i], s.on ? "on" : "off", s.speed,
                         s.age_ms);
            } else {
                ESP_LOGI(TAG, "%s: %s (age %ums)", names[i], s.on ? "on" : "off", s.age_ms);
            }
        }
        vTaskDelay(pdMS_TO_TICKS(10000));
    }
}
