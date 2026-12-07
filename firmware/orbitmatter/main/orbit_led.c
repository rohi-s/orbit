#include "orbit_led.h"

#include <string.h>

#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "freertos/task.h"
#include "led_strip.h"

#include "orbit_effects.h"
#include "orbit_power.h"

static const char *TAG = "orbit_led";

/// The frame the render task pushes. 99 * 3 = 297 bytes, plus the same again for the realtime staging
/// buffer below. Small enough to be static, which is the point: allocating it would put a failure
/// path in the render loop for no benefit.
static uint8_t s_frame[ORBIT_LED_COUNT * 3];

/// Where `orbit_led_submit_frame` leaves a stream frame for the render task to pick up. Separate from
/// `s_frame` so a packet arriving mid-render cannot tear the frame being pushed.
static uint8_t s_incoming[ORBIT_LED_COUNT * 3];
static bool s_incoming_valid;
static SemaphoreHandle_t s_incoming_lock;

static led_strip_handle_t s_strip;
static TaskHandle_t s_task;
static uint8_t s_actual_brightness;
static uint32_t s_last_draw_ma;

// ── Submission from the ambient stream ────────────────────────────────────────────────────────────

void orbit_led_submit_frame(const orbit_rgb_t *pixels, uint16_t count)
{
    if (pixels == NULL || s_incoming_lock == NULL) return;

    if (count > ORBIT_LED_COUNT) count = ORBIT_LED_COUNT;

    xSemaphoreTake(s_incoming_lock, portMAX_DELAY);
    for (uint16_t i = 0; i < count; i++) {
        s_incoming[i * 3 + 0] = pixels[i].r;
        s_incoming[i * 3 + 1] = pixels[i].g;
        s_incoming[i * 3 + 2] = pixels[i].b;
    }
    // A short frame leaves the rest dark rather than keeping the previous frame's tail, which would
    // show as a stripe of stale colour at the end of the strip whenever the sender changed length.
    if (count < ORBIT_LED_COUNT) {
        memset(&s_incoming[count * 3], 0, (size_t)(ORBIT_LED_COUNT - count) * 3);
    }
    s_incoming_valid = true;
    xSemaphoreGive(s_incoming_lock);
}

// ── Rendering ─────────────────────────────────────────────────────────────────────────────────────

/// One tick: decide what the frame is, limit it, push it.
static void render_once(void)
{
    orbit_node_state_t state = orbit_state_get();
    // `esp_timer`, not `xTaskGetTickCount() * portTICK_PERIOD_MS`, which is what this was first
    // written as. Two reasons, and the second is the real one:
    //
    //   * The tick clock has 10 ms granularity at the default 100 Hz, and the render tick is 16 ms —
    //     so a quantised clock makes effect motion step unevenly at exactly the rate the effects move.
    //   * Every other module here (`orbit_http.c`, the ambient listener) already timestamps with
    //     `esp_timer`. Two clocks that agree to within a tick still means the hold window is compared
    //     against a different clock from the one that stamped it. Nothing decides differently today —
    //     the shortest hold is 2400 ms — but that is a coincidence of the current numbers, not a
    //     property anyone is maintaining.
    uint32_t now_ms = (uint32_t)(esp_timer_get_time() / 1000);

    bool took_stream = false;
    if (orbit_realtime_holds(now_ms)) {
        xSemaphoreTake(s_incoming_lock, portMAX_DELAY);
        if (s_incoming_valid) {
            memcpy(s_frame, s_incoming, sizeof(s_frame));
            took_stream = true;
        }
        xSemaphoreGive(s_incoming_lock);
    }

    // The effect engine is pure and takes time as a parameter, which is what let it be tested against
    // 42,811 assertions on a laptop. Nothing here needs to know which effect is selected.
    if (!took_stream) orbit_effects_render(s_frame, ORBIT_LED_COUNT, &state, now_ms);

    // Power off is a black frame that is still *pushed*, not a skipped push. Skipping would leave the
    // strip showing whatever it had — "off" that stays lit is the single most obvious possible bug.
    uint8_t wanted = state.on ? state.bri : 0;

    uint8_t safe = orbit_power_limit(s_frame, ORBIT_LED_COUNT, wanted, ORBIT_LED_MILLIAMPS_BUDGET);
    if (safe != wanted) {
        // Logged at debug, not info: a limited frame is normal operation for a bright white scene, and
        // logging it per tick at 62 Hz would drown everything else.
        ESP_LOGD(TAG, "power limiter: %u -> %u", wanted, safe);
    }
    s_actual_brightness = safe;
    s_last_draw_ma = orbit_power_estimate_ma(s_frame, ORBIT_LED_COUNT, safe);

    esp_err_t set_err = ESP_OK;
    for (uint16_t i = 0; i < ORBIT_LED_COUNT; i++) {
        // Brightness applied here rather than stored, so the buffer always holds the colours the API
        // reports and the limiter always sees full-scale values to reason about.
        uint32_t r = ((uint32_t)s_frame[i * 3 + 0] * safe) / 255u;
        uint32_t g = ((uint32_t)s_frame[i * 3 + 1] * safe) / 255u;
        uint32_t b = ((uint32_t)s_frame[i * 3 + 2] * safe) / 255u;
        esp_err_t e = led_strip_set_pixel(s_strip, i, r, g, b);
        if (e != ESP_OK && set_err == ESP_OK) set_err = e;
    }
    esp_err_t ref_err = led_strip_refresh(s_strip);

    // **These were unchecked, and a dark strip was the result.** Both calls can fail — a bad RMT
    // configuration, a pixel index the driver rejects — and with the returns dropped the render loop
    // would push 62 doomed frames a second in complete silence while the log said "render started".
    // Reported once per second at most, because a broken strip must not also flood the console.
    static uint32_t last_complaint_ms;
    if ((set_err != ESP_OK || ref_err != ESP_OK) && (now_ms - last_complaint_ms) > 1000) {
        last_complaint_ms = now_ms;
        ESP_LOGE(TAG, "the strip is not accepting frames: set_pixel=%s refresh=%s",
                 esp_err_to_name(set_err), esp_err_to_name(ref_err));
    }

    // Proof of life, once, so "is it rendering at all?" is answerable from the log rather than by
    // looking at the strip — which is exactly the question that cannot be answered remotely.
    static bool announced;
    if (!announced && set_err == ESP_OK && ref_err == ESP_OK) {
        announced = true;
        ESP_LOGI(TAG, "first frame pushed: bri %u (wanted %u), %u mA, first px (%u,%u,%u)", safe,
                 wanted, (unsigned)s_last_draw_ma, s_frame[0], s_frame[1], s_frame[2]);
    }
}

static void render_task(void *arg)
{
    (void)arg;
    TickType_t last = xTaskGetTickCount();
    for (;;) {
        render_once();
        // `vTaskDelayUntil`, not `vTaskDelay`: the latter drifts by however long the render took, and
        // an uneven frame rate is visible on a strip as jitter in any moving effect.
        vTaskDelayUntil(&last, pdMS_TO_TICKS(ORBIT_RENDER_INTERVAL_MS));
    }
}

// ── Bring-up ──────────────────────────────────────────────────────────────────────────────────────

esp_err_t orbit_led_start(void)
{
    if (s_task != NULL) return ESP_OK;  // idempotent, as documented

    if (s_incoming_lock == NULL) {
        s_incoming_lock = xSemaphoreCreateMutex();
        if (s_incoming_lock == NULL) return ESP_ERR_NO_MEM;
    }

    led_strip_config_t strip_config = {
        .strip_gpio_num = ORBIT_LED_PIN,
        .max_leds = ORBIT_LED_COUNT,
        .led_model = LED_MODEL_WS2812,
        // GRB lives here and nowhere else — see orbit_state.h on why the wire order stays out of the
        // state and out of the API.
        .color_component_format = LED_STRIP_COLOR_COMPONENT_FMT_GRB,
        .flags = { .invert_out = false },
    };

    led_strip_rmt_config_t rmt_config = {
        .clk_src = RMT_CLK_SRC_DEFAULT,
        .resolution_hz = 10 * 1000 * 1000,  // 10 MHz: 0.1 µs per tick, the WS2812 timing granularity
        .mem_block_symbols = 0,             // 0 = the driver's default; the C3 has no DMA for RMT
        .flags = { .with_dma = false },
    };

    esp_err_t err = led_strip_new_rmt_device(&strip_config, &rmt_config, &s_strip);
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "could not open the LED strip on GPIO %d: %s", ORBIT_LED_PIN,
                 esp_err_to_name(err));
        return err;
    }

    // Dark before the first render, so a reboot does not flash whatever the RMT buffer happened to
    // hold.
    led_strip_clear(s_strip);

    // 3 KB: the render loop itself is shallow, but `led_strip_refresh` blocks inside the RMT driver.
    // Priority 5, above the relay poller (4) — a late frame is visible and a late relay poll is not.
    if (xTaskCreate(render_task, "orbit_led", 3072, NULL, 5, &s_task) != pdPASS) {
        ESP_LOGE(TAG, "could not start the render task");
        led_strip_del(s_strip);
        s_strip = NULL;
        s_task = NULL;
        return ESP_ERR_NO_MEM;
    }

    ESP_LOGI(TAG, "render started: %d LEDs on GPIO %d, %d ms tick, %d mA budget", ORBIT_LED_COUNT,
             ORBIT_LED_PIN, ORBIT_RENDER_INTERVAL_MS, ORBIT_LED_MILLIAMPS_BUDGET);
    return ESP_OK;
}

uint8_t orbit_led_actual_brightness(void)
{
    return s_actual_brightness;
}

uint32_t orbit_led_last_draw_ma(void)
{
    return s_last_draw_ma;
}
