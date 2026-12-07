#include "orbit_state.h"

#include <string.h>

#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "nvs.h"
#include "nvs_flash.h"

static const char *TAG = "orbit_state";

/// Our own NVS namespace, in our own `orbit` partition — see `partitions.csv`. Deliberately not
/// sharing Matter's KVS: an erase for one reason would otherwise take the other's data with it, and
/// "the fabric was forgotten because a brightness write went wrong" is not a failure worth allowing.
#define ORBIT_NVS_NAMESPACE "orbit"
#define ORBIT_NVS_PARTITION "orbit"
#define KEY_BOOT_COUNT "boots"

static orbit_node_state_t s_state;
static orbit_realtime_t s_realtime;
static uint32_t s_boot_count;
static SemaphoreHandle_t s_lock;
static bool s_ready;

/// The defaults from the Arduino build, restated. "Warm" (255,160,0) is the app's first swatch and its
/// fallback, so starting anywhere else would make a fresh node disagree with the phone on its own
/// colour before anybody had touched either.
static void orbit_state_defaults(orbit_node_state_t *s)
{
    s->on = true;
    s->bri = ORBIT_DEFAULT_BRIGHTNESS;
    s->fx = 0;
    s->sx = 128;
    s->ix = 128;
    s->pal = 0;
    s->col = (orbit_rgb_t){ .r = 255, .g = 160, .b = 0 };
    s->col2 = (orbit_rgb_t){ .r = 0, .g = 0, .b = 0 };
    s->lor = 0;
}

/// Count this boot, in NVS.
///
/// Failures here are logged and swallowed: a boot counter that cannot be written is a lost diagnostic,
/// not a reason to refuse to start. The node's job is to light a room.
static void orbit_count_boot(void)
{
    nvs_handle_t h;
    esp_err_t err = nvs_open_from_partition(ORBIT_NVS_PARTITION, ORBIT_NVS_NAMESPACE, NVS_READWRITE, &h);
    if (err != ESP_OK) {
        // Falls back to the default partition, because a node flashed with an older table has no
        // `orbit` partition and should still boot rather than log an error for ever.
        err = nvs_open(ORBIT_NVS_NAMESPACE, NVS_READWRITE, &h);
    }
    if (err != ESP_OK) {
        ESP_LOGW(TAG, "no NVS for the boot counter: %s", esp_err_to_name(err));
        return;
    }

    uint32_t boots = 0;
    if (nvs_get_u32(h, KEY_BOOT_COUNT, &boots) != ESP_OK) boots = 0;
    boots++;

    if (nvs_set_u32(h, KEY_BOOT_COUNT, boots) == ESP_OK && nvs_commit(h) == ESP_OK) {
        s_boot_count = boots;
    } else {
        // Report the number we would have written. It is right for this boot even though it will not
        // survive to the next one, and saying 0 would be a lie in the other direction.
        s_boot_count = boots;
        ESP_LOGW(TAG, "could not persist the boot counter");
    }
    nvs_close(h);
}

void orbit_state_init(void)
{
    if (s_ready) return;

    if (s_lock == NULL) {
        s_lock = xSemaphoreCreateMutex();
        if (s_lock == NULL) {
            ESP_LOGE(TAG, "no memory for the state lock");
            return;
        }
    }

    orbit_state_defaults(&s_state);
    memset(&s_realtime, 0, sizeof(s_realtime));
    s_realtime.proto_name = "";

    orbit_count_boot();
    s_ready = true;
    ESP_LOGI(TAG, "state ready (boot %u)", (unsigned)s_boot_count);
}

orbit_node_state_t orbit_state_get(void)
{
    orbit_node_state_t copy;
    xSemaphoreTake(s_lock, portMAX_DELAY);
    copy = s_state;
    xSemaphoreGive(s_lock);
    return copy;
}

void orbit_state_set(const orbit_node_state_t *next)
{
    xSemaphoreTake(s_lock, portMAX_DELAY);
    s_state = *next;
    xSemaphoreGive(s_lock);
}

void orbit_state_modify(orbit_state_edit_t edit, void *ctx)
{
    if (edit == NULL) return;
    xSemaphoreTake(s_lock, portMAX_DELAY);
    edit(&s_state, ctx);
    xSemaphoreGive(s_lock);
}

orbit_realtime_t orbit_realtime_get(void)
{
    orbit_realtime_t copy;
    xSemaphoreTake(s_lock, portMAX_DELAY);
    copy = s_realtime;
    xSemaphoreGive(s_lock);
    return copy;
}

void orbit_realtime_set(const orbit_realtime_t *next)
{
    xSemaphoreTake(s_lock, portMAX_DELAY);
    s_realtime = *next;
    xSemaphoreGive(s_lock);
}

bool orbit_realtime_holds(uint32_t now_ms)
{
    bool holds;
    xSemaphoreTake(s_lock, portMAX_DELAY);

    // Both halves under one lock, because this answers a question about `lor` and the stream together
    // and the two are written by different tasks — the HTTP worker sets `lor`, the UDP listener sets
    // the stream. Reading them separately could answer "no" for a combination that never existed.
    if (!s_realtime.active || s_state.lor != 0) {
        holds = false;
    } else if (s_realtime.hold_ms == ORBIT_HOLD_INDEFINITE) {
        holds = true;
    } else {
        // Unsigned subtraction, so this stays correct across the 49-day `millis()` wrap rather than
        // going false for the whole second half of the range.
        holds = (now_ms - s_realtime.last_packet_ms) < s_realtime.hold_ms;
    }

    xSemaphoreGive(s_lock);
    return holds;
}

uint32_t orbit_boot_count(void)
{
    return s_boot_count;
}
