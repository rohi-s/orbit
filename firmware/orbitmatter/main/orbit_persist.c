#include "orbit_persist.h"

#include <string.h>

#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "nvs.h"

#include "orbit_state.h"

static const char *TAG = "orbit_persist";

/// Long enough that a knob sweep or a slider drag is one write rather than thirty.
#define PERSIST_DEBOUNCE_MS 4000UL

/// How often the writer looks. Well under the debounce, so the settle is measured accurately, and far
/// enough apart to cost nothing.
#define PERSIST_POLL_MS 500UL

/// Orbit's own NVS partition and namespace — the same one `orbit_state.c` keeps the boot counter in.
/// Deliberately not Matter's KVS: an erase for one reason should not take the other's data with it.
#define NVS_PART "orbit"
#define NVS_NS "orbit"

static orbit_node_state_t s_persisted;  ///< what is believed to be on flash
static orbit_node_state_t s_last_seen;  ///< what the last poll saw, so "has it been still?" is answerable
static bool s_dirty;
static uint32_t s_dirty_at_ms;
static TaskHandle_t s_task;

/// `lor` is excluded on purpose — see the header.
static bool differs(const orbit_node_state_t *a, const orbit_node_state_t *b)
{
    return a->on != b->on || a->bri != b->bri || a->fx != b->fx || a->sx != b->sx ||
           a->ix != b->ix || a->pal != b->pal ||
           a->col.r != b->col.r || a->col.g != b->col.g || a->col.b != b->col.b ||
           a->col2.r != b->col2.r || a->col2.g != b->col2.g || a->col2.b != b->col2.b;
}

/// Open our namespace, falling back to the default partition so a node flashed with an older
/// partition table still works instead of logging an error for ever.
static esp_err_t open_ns(nvs_open_mode_t mode, nvs_handle_t *out)
{
    esp_err_t err = nvs_open_from_partition(NVS_PART, NVS_NS, mode, out);
    if (err != ESP_OK) err = nvs_open(NVS_NS, mode, out);
    return err;
}

static uint32_t pack(orbit_rgb_t c)
{
    return ((uint32_t)c.r << 16) | ((uint32_t)c.g << 8) | c.b;
}

static orbit_rgb_t unpack(uint32_t v)
{
    orbit_rgb_t c = { (uint8_t)((v >> 16) & 0xFF), (uint8_t)((v >> 8) & 0xFF), (uint8_t)(v & 0xFF) };
    return c;
}

static void load(void)
{
    nvs_handle_t h;
    if (open_ns(NVS_READONLY, &h) != ESP_OK) {
        // First boot, or no NVS. The defaults in `orbit_state.c` stand, which is correct rather than
        // merely tolerable: they are the app's own default swatch.
        ESP_LOGI(TAG, "nothing saved yet; keeping defaults");
        s_persisted = orbit_state_get();
        s_last_seen = s_persisted;
        return;
    }

    orbit_node_state_t s = orbit_state_get();

    uint8_t u8;
    uint32_t u32;
    if (nvs_get_u8(h, "on", &u8) == ESP_OK) s.on = u8 != 0;
    if (nvs_get_u8(h, "bri", &u8) == ESP_OK) s.bri = u8;
    if (nvs_get_u8(h, "fx", &u8) == ESP_OK) s.fx = u8;
    if (nvs_get_u8(h, "sx", &u8) == ESP_OK) s.sx = u8;
    if (nvs_get_u8(h, "ix", &u8) == ESP_OK) s.ix = u8;
    if (nvs_get_u8(h, "pal", &u8) == ESP_OK) s.pal = u8;
    if (nvs_get_u32(h, "col", &u32) == ESP_OK) s.col = unpack(u32);
    if (nvs_get_u32(h, "col2", &u32) == ESP_OK) s.col2 = unpack(u32);
    nvs_close(h);

    // `lor` is left at its default, never restored. See the header.
    orbit_state_set(&s);
    s_persisted = s;
    s_last_seen = s;
    ESP_LOGI(TAG, "restored: on=%d bri=%u fx=%u pal=%u", s.on, s.bri, s.fx, s.pal);
}

static void save(const orbit_node_state_t *s)
{
    nvs_handle_t h;
    if (open_ns(NVS_READWRITE, &h) != ESP_OK) {
        ESP_LOGW(TAG, "could not open NVS to save");
        return;
    }
    nvs_set_u8(h, "on", s->on ? 1 : 0);
    nvs_set_u8(h, "bri", s->bri);
    nvs_set_u8(h, "fx", s->fx);
    nvs_set_u8(h, "sx", s->sx);
    nvs_set_u8(h, "ix", s->ix);
    nvs_set_u8(h, "pal", s->pal);
    nvs_set_u32(h, "col", pack(s->col));
    nvs_set_u32(h, "col2", pack(s->col2));
    if (nvs_commit(h) != ESP_OK) ESP_LOGW(TAG, "commit failed");
    nvs_close(h);
}

static void persist_task(void *arg)
{
    (void)arg;
    uint32_t now = 0;
    for (;;) {
        vTaskDelay(pdMS_TO_TICKS(PERSIST_POLL_MS));
        now += PERSIST_POLL_MS;

        orbit_node_state_t s = orbit_state_get();

        // Anything moved since the last look: re-arm and wait. A knob sweep lands here repeatedly and
        // so never gets interrupted by a write halfway through.
        if (differs(&s, &s_last_seen)) {
            s_last_seen = s;
            s_dirty_at_ms = now;
            s_dirty = true;
            continue;
        }
        if (!s_dirty) continue;
        if ((now - s_dirty_at_ms) < PERSIST_DEBOUNCE_MS) continue;

        // Settled. Write only if it genuinely differs from flash — a change undone before the timer
        // expired needs no write at all.
        if (!differs(&s, &s_persisted)) {
            s_dirty = false;
            continue;
        }
        save(&s);
        s_persisted = s;
        s_dirty = false;
        ESP_LOGD(TAG, "saved");
    }
}

esp_err_t orbit_persist_start(void)
{
    if (s_task != NULL) return ESP_OK;

    load();

    // 3 KB: NVS writes are not shallow. Priority 2, below the render task and the relay poller — a late
    // save is invisible, a late frame is not.
    if (xTaskCreate(persist_task, "orbit_persist", 3072, NULL, 2, &s_task) != pdPASS) {
        ESP_LOGE(TAG, "could not start the persistence task; settings will not be saved");
        s_task = NULL;
        return ESP_ERR_NO_MEM;
    }
    return ESP_OK;
}
