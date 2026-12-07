#include "orbit_ui.h"

// As in `orbit_realtime.c`: everything down to the `#ifdef ESP_PLATFORM` boundary is portable C, so
// `test/test_orbit_protocol.c` can compile this file with the host compiler and exercise the decode
// and the state machine without a board. `ESP_PLATFORM` is defined only by the IDF build.

// ── The encoder ───────────────────────────────────────────────────────────────────────────────────

/// Indexed by `(previous << 2) | current` and yielding -1, 0 or +1.
///
/// The zeros are the two kinds of nothing. Four of them are "no change" (prev == curr). The other
/// four are the *illegal* transitions — both bits changing at once, which means an edge was missed or
/// a contact bounced — and returning 0 for those is precisely what makes bounce cost a count rather
/// than invent one in the wrong direction. That is the property `test_orbit_protocol.c` checks by
/// walking a bouncing edge and asserting the total does not move.
static const int8_t ENCODER_TABLE[16] = {
    0, -1,  1,  0,
    1,  0,  0, -1,
   -1,  0,  0,  1,
    0,  1, -1,  0,
};

void orbit_encoder_init(orbit_encoder_t *enc, uint8_t a, uint8_t b)
{
    if (enc == NULL) return;
    enc->prev = (uint8_t)(((a ? 1u : 0u) << 1) | (b ? 1u : 0u));
    enc->raw = 0;
}

int8_t orbit_encoder_edge(orbit_encoder_t *enc, uint8_t a, uint8_t b)
{
    if (enc == NULL) return 0;
    const uint8_t curr = (uint8_t)(((a ? 1u : 0u) << 1) | (b ? 1u : 0u));
    const int8_t step = ENCODER_TABLE[(enc->prev << 2) | curr];
    enc->raw += step;
    enc->prev = curr;
    return step;
}

int32_t orbit_encoder_take_detents(orbit_encoder_t *enc)
{
    if (enc == NULL) return 0;
    // C division truncates toward zero, which is the behaviour wanted in *both* directions: three
    // steps forward is no detent yet, and three steps back is no detent yet either. Flooring would
    // make a backwards nudge of one step immediately count as a full click.
    const int32_t detents = enc->raw / ORBIT_ENCODER_STEPS_PER_DETENT;
    enc->raw -= detents * ORBIT_ENCODER_STEPS_PER_DETENT;
    return detents;
}

// ── The button ────────────────────────────────────────────────────────────────────────────────────

void orbit_button_init(orbit_button_t *btn, uint32_t now_ms)
{
    if (btn == NULL) return;
    btn->down = false;
    // Backdated by one debounce window so the very first press is not swallowed. The Arduino build
    // started this at 0 and got the same effect only because `millis()` was already past 25 by the
    // time `pollUi` first ran — true there, and not a thing to depend on.
    btn->changed_ms = now_ms - (uint32_t)ORBIT_BUTTON_DEBOUNCE_MS;
    btn->long_fired = false;
    btn->consumed = false;
}

orbit_button_event_t orbit_button_poll(orbit_button_t *btn, bool pressed, uint32_t now_ms)
{
    if (btn == NULL) return ORBIT_BUTTON_NONE;

    if (pressed != btn->down) {
        // Inside the debounce window the raw level is not believed at all — not even to the extent of
        // restarting the timer, which would let a long enough bounce train hold the input off for
        // ever. Unsigned subtraction throughout, so a wrap of the millisecond counter costs at most
        // one debounce window rather than half of the counter's range.
        if ((now_ms - btn->changed_ms) < (uint32_t)ORBIT_BUTTON_DEBOUNCE_MS) return ORBIT_BUTTON_NONE;

        btn->changed_ms = now_ms;
        btn->down = pressed;

        if (pressed) {
            btn->long_fired = false;
            btn->consumed = false;
            return ORBIT_BUTTON_NONE;
        }
        if (!btn->long_fired && !btn->consumed) return ORBIT_BUTTON_SHORT_PRESS;
        return ORBIT_BUTTON_NONE;
    }

    // Fired while still held, not on release, so the colour changes under the finger. `>=` and not
    // `>`: the boundary is "held for the long-press time", and at a 10 ms poll the difference is
    // otherwise a whole tick of latency on a gesture the user is already waiting out.
    if (btn->down && !btn->long_fired && !btn->consumed
        && (now_ms - btn->changed_ms) >= (uint32_t)ORBIT_BUTTON_LONG_PRESS_MS) {
        btn->long_fired = true;
        return ORBIT_BUTTON_LONG_PRESS;
    }

    return ORBIT_BUTTON_NONE;
}

void orbit_button_consume(orbit_button_t *btn)
{
    if (btn != NULL) btn->consumed = true;
}

bool orbit_button_down(const orbit_button_t *btn)
{
    return btn != NULL && btn->down;
}

// ── What a turn or a press changes ────────────────────────────────────────────────────────────────

static const uint32_t UI_SWATCHES[ORBIT_UI_SWATCH_COUNT] = {
    0xFFA000,  // Warm — the app's first swatch, and this firmware's default colour
    0xFFFFFF,  // White
    0xFF0000,  // Red
    0xFF5000,  // Orange
    0xFFFF00,  // Yellow
    0xFFC828,  // Gold
    0xB4FF00,  // Lime
    0x00FF3C,  // Green
    0x00C8FF,  // Cyan
    0x003CFF,  // Blue
    0xAA00FF,  // Purple
    0xFF0082,  // Pink
};

orbit_rgb_t orbit_ui_swatch(uint8_t index)
{
    if (index >= ORBIT_UI_SWATCH_COUNT) index = 0;
    const uint32_t c = UI_SWATCHES[index];
    orbit_rgb_t out;
    out.r = (uint8_t)((c >> 16) & 0xFF);
    out.g = (uint8_t)((c >> 8) & 0xFF);
    out.b = (uint8_t)(c & 0xFF);
    return out;
}

/// WLED effect ids, so the phone app and the knob name the same effect. See the header on the two
/// mic effects that are not here.
static const uint8_t UI_EFFECTS[ORBIT_UI_EFFECT_COUNT] = {
    0,   // Solid
    2,   // Breathe
    9,   // Rainbow
    88,  // Candle
    45,  // Fire Flicker
    70,  // Noise
};

uint8_t orbit_ui_effect_id(uint8_t index)
{
    if (index >= ORBIT_UI_EFFECT_COUNT) index = 0;
    return UI_EFFECTS[index];
}

uint8_t orbit_ui_brightness_after(uint8_t bri, int32_t detents)
{
    // 32-bit intermediate. `bri + detents * 8` in 8 bits would wrap, and wrapping the wrong way here
    // means turning the knob down one click from 4 lands on 252 — a full-brightness flash in a dark
    // room, which is the one failure a brightness control must not have.
    int32_t target = (int32_t)bri + detents * (int32_t)ORBIT_ENCODER_BRIGHTNESS_STEP;
    if (target < 1) target = 1;
    if (target > 255) target = 255;
    return (uint8_t)target;
}

uint8_t orbit_ui_effect_index_after(uint8_t index, int32_t detents, uint8_t count)
{
    if (count == 0) return 0;
    // `%` on a negative left operand gives a negative result in C, so the modulus is taken on a value
    // already made non-negative. A fast spin backwards is many detents at once, hence the modulus
    // before the addition rather than a loop that could run thousands of times.
    int32_t idx = (int32_t)index + (detents % (int32_t)count);
    while (idx < 0) idx += (int32_t)count;
    return (uint8_t)(idx % (int32_t)count);
}

uint8_t orbit_ui_swatch_index_after(uint8_t index)
{
    return (uint8_t)((index + 1u) % ORBIT_UI_SWATCH_COUNT);
}

// ── The plumbing ──────────────────────────────────────────────────────────────────────────────────

#ifdef ESP_PLATFORM

#include "driver/gpio.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

static const char *TAG = "orbit_ui";

/// 10 ms. Short enough that the 25 ms debounce window is sampled two or three times rather than
/// aliased, and that the long-press boundary lands within a tick of 700 ms. The encoder does not
/// depend on it at all — that is what the interrupts are for.
#define UI_POLL_MS 10

static orbit_encoder_t s_enc;
static orbit_button_t s_btn;
static uint8_t s_effect_index;
static uint8_t s_swatch_index;
static TaskHandle_t s_task;

/// Guards `s_enc` between the ISR and the poll task. A spinlock rather than a mutex because one side
/// is an interrupt, where taking a mutex is not allowed; the critical section is a handful of
/// instructions either way.
static portMUX_TYPE s_enc_lock = portMUX_INITIALIZER_UNLOCKED;

static inline uint32_t now_ms(void)
{
    return (uint32_t)(esp_timer_get_time() / 1000);
}

/// Read the two encoder contacts as *logical* levels.
///
/// Pull-ups mean a closed contact reads low, so active-low wiring is inverted here and nowhere else.
/// Keeping the inversion at the pins is what lets `ENCODER_TABLE` stay in the conventional
/// orientation — a wiring assumption baked into the table would be unreadable and untestable.
static inline void read_encoder(uint8_t *a, uint8_t *b)
{
    uint8_t la = (uint8_t)gpio_get_level(ORBIT_ENCODER_A_PIN);
    uint8_t lb = (uint8_t)gpio_get_level(ORBIT_ENCODER_B_PIN);
#if ORBIT_ENCODER_ACTIVE_LOW
    la = !la;
    lb = !lb;
#endif
    *a = la;
    *b = lb;
}

/// Both pins share one handler: the decode needs whichever of them just moved *and* the other one, so
/// there is nothing for a per-pin handler to do differently.
static void IRAM_ATTR encoder_isr(void *arg)
{
    (void)arg;
    uint8_t a, b;
    read_encoder(&a, &b);
    portENTER_CRITICAL_ISR(&s_enc_lock);
    orbit_encoder_edge(&s_enc, a, b);
    portEXIT_CRITICAL_ISR(&s_enc_lock);
}

// ── Applying a gesture ────────────────────────────────────────────────────────────────────────────
//
// Every one of these goes through `orbit_state_modify`, so a knob turn and a `/json/state` POST
// arriving at the same moment cannot interleave into a state that was never asked for. The edits are
// straight-line arithmetic with no logging and no blocking, as that callback requires.

static void edit_brightness(orbit_node_state_t *state, void *ctx)
{
    const int32_t detents = *(const int32_t *)ctx;
    state->bri = orbit_ui_brightness_after(state->bri, detents);
    // Turning the knob up wakes the strip. Adjusting the brightness of something that is off is a
    // request to see the result. Only upwards: turning *down* an already-off strip is somebody
    // pre-setting it, not asking for light.
    if (!state->on && detents > 0) state->on = true;
}

static void edit_effect(orbit_node_state_t *state, void *ctx)
{
    state->fx = *(const uint8_t *)ctx;
}

static void edit_swatch(orbit_node_state_t *state, void *ctx)
{
    state->col = *(const orbit_rgb_t *)ctx;
    // A long press on a dark strip should show the colour it just picked.
    state->on = true;
}

static void edit_toggle(orbit_node_state_t *state, void *ctx)
{
    (void)ctx;
    state->on = !state->on;
}

// ── The poll task ─────────────────────────────────────────────────────────────────────────────────

static void ui_task(void *arg)
{
    (void)arg;

    orbit_button_init(&s_btn, now_ms());

    TickType_t last = xTaskGetTickCount();
    for (;;) {
        const uint32_t now = now_ms();

        portENTER_CRITICAL(&s_enc_lock);
        const int32_t detents = orbit_encoder_take_detents(&s_enc);
        portEXIT_CRITICAL(&s_enc_lock);

        if (detents != 0) {
            if (orbit_button_down(&s_btn)) {
                s_effect_index = orbit_ui_effect_index_after(s_effect_index, detents,
                                                             ORBIT_UI_EFFECT_COUNT);
                uint8_t fx = orbit_ui_effect_id(s_effect_index);
                orbit_state_modify(edit_effect, &fx);
                // Before anything can release the button, so the release cannot also toggle power.
                orbit_button_consume(&s_btn);
                ESP_LOGI(TAG, "effect %u", (unsigned)fx);
            } else {
                int32_t d = detents;
                orbit_state_modify(edit_brightness, &d);
            }
        }

        // Active low, with the internal pull-up holding it high when nothing is pressed.
        const bool pressed = (gpio_get_level(ORBIT_BUTTON_PIN) == 0);
        switch (orbit_button_poll(&s_btn, pressed, now)) {
        case ORBIT_BUTTON_SHORT_PRESS:
            orbit_state_modify(edit_toggle, NULL);
            break;
        case ORBIT_BUTTON_LONG_PRESS: {
            s_swatch_index = orbit_ui_swatch_index_after(s_swatch_index);
            orbit_rgb_t col = orbit_ui_swatch(s_swatch_index);
            orbit_state_modify(edit_swatch, &col);
            ESP_LOGI(TAG, "swatch %u (%u,%u,%u)", (unsigned)s_swatch_index, col.r, col.g, col.b);
            break;
        }
        case ORBIT_BUTTON_NONE:
        default:
            break;
        }

        // `vTaskDelayUntil`, so the poll interval does not drift with however long a state edit took.
        // The debounce and long-press windows are measured against `esp_timer`, not against the tick
        // count, so drift would not break them — but a jittery poll makes a bench trace of a bounce
        // much harder to read than it needs to be.
        vTaskDelayUntil(&last, pdMS_TO_TICKS(UI_POLL_MS));
    }
}

esp_err_t orbit_ui_start(void)
{
    if (s_task != NULL) return ESP_OK;  // idempotent, as documented

    gpio_config_t enc_cfg = {
        .pin_bit_mask = (1ULL << ORBIT_ENCODER_A_PIN) | (1ULL << ORBIT_ENCODER_B_PIN),
        .mode = GPIO_MODE_INPUT,
        .pull_up_en = GPIO_PULLUP_ENABLE,
        .pull_down_en = GPIO_PULLDOWN_DISABLE,
        // Both edges. A quadrature decoder that saw only rising edges would see two of the four
        // states and could not tell direction at all.
        .intr_type = GPIO_INTR_ANYEDGE,
    };
    esp_err_t err = gpio_config(&enc_cfg);
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "encoder pins %d/%d: %s", ORBIT_ENCODER_A_PIN, ORBIT_ENCODER_B_PIN,
                 esp_err_to_name(err));
        return err;
    }

    gpio_config_t btn_cfg = {
        .pin_bit_mask = (1ULL << ORBIT_BUTTON_PIN),
        .mode = GPIO_MODE_INPUT,
        .pull_up_en = GPIO_PULLUP_ENABLE,
        .pull_down_en = GPIO_PULLDOWN_DISABLE,
        // Polled, not interrupt-driven. A 25 ms debounce needs a clock more than it needs an edge,
        // and an interrupt per bounce on a dirty contact is work for no information.
        .intr_type = GPIO_INTR_DISABLE,
    };
    err = gpio_config(&btn_cfg);
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "button pin %d: %s", ORBIT_BUTTON_PIN, esp_err_to_name(err));
        return err;
    }

    // Seed `prev` from the pins as they rest, before the first interrupt can arrive. Without it the
    // first edge is decoded against a `prev` of 0 and can invent a count in either direction — a knob
    // that jumps one click the first time it is touched after a reboot.
    uint8_t a, b;
    read_encoder(&a, &b);
    orbit_encoder_init(&s_enc, a, b);

    err = gpio_install_isr_service(0);
    if (err != ESP_OK && err != ESP_ERR_INVALID_STATE) {
        // `INVALID_STATE` means somebody else installed it first, which is fine and expected on a
        // board that also runs Matter. Anything else is not.
        ESP_LOGE(TAG, "gpio isr service: %s", esp_err_to_name(err));
        return err;
    }

    err = gpio_isr_handler_add(ORBIT_ENCODER_A_PIN, encoder_isr, NULL);
    if (err == ESP_OK) err = gpio_isr_handler_add(ORBIT_ENCODER_B_PIN, encoder_isr, NULL);
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "encoder isr: %s", esp_err_to_name(err));
        gpio_isr_handler_remove(ORBIT_ENCODER_A_PIN);
        gpio_isr_handler_remove(ORBIT_ENCODER_B_PIN);
        return err;
    }

    // 3 KB, priority 3 — below the render task (5) and the relay poller (4). A knob turn that lands
    // one frame late is imperceptible; a frame that lands late is not.
    if (xTaskCreate(ui_task, "orbit_ui", 3072, NULL, 3, &s_task) != pdPASS) {
        ESP_LOGE(TAG, "could not start the UI task");
        gpio_isr_handler_remove(ORBIT_ENCODER_A_PIN);
        gpio_isr_handler_remove(ORBIT_ENCODER_B_PIN);
        s_task = NULL;
        return ESP_ERR_NO_MEM;
    }

    ESP_LOGI(TAG, "encoder on GPIO %d/%d, button on GPIO %d", ORBIT_ENCODER_A_PIN,
             ORBIT_ENCODER_B_PIN, ORBIT_BUTTON_PIN);
    return ESP_OK;
}

#endif  // ESP_PLATFORM
