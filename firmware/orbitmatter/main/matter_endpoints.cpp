// The Matter side: three endpoints, and the two directions of traffic between them and the relay
// controller.
//
// This is the only file that includes esp-matter. `relay_bridge.*` and `relay_state_parse.*` stay
// plain C with no Matter in them, which is what lets the parser be built and tested on a laptop.
// Traffic crosses in both directions and the two are not symmetric:
//
//   * **Matter -> hardware** is `app_attribute_update_cb`, called by the stack when a client writes.
//   * **hardware -> Matter** is `on_relay_change`, the observer the bridge calls from its poller.
//
// ── The one place this deliberately departs from `relay_bridge.h` ──────────────────────────────────
//
// That header says the attribute must follow the device's measured state and never our intent, so that
// Google Home cannot show a light as on while it is still off. Taken literally, a write would have to
// be *rejected* and then applied a second later by the poller.
//
// It is not taken literally here, and the reason is worth stating. Rejecting a write makes Google Home
// show a failure — for an action that is about to succeed 1.5 s later, once the ESP8266's inrush
// stagger has run. A user shown an error for something that then happens would distrust the display
// more than one shown a light that settles a second late.
//
// So: **a write is accepted when the request reached the device, and refused only when it did not.**
// "I could not tell the controller" is a real failure a client should see. Everything after that is
// corrected by the poller, which `orbit_relay_set` wakes early precisely so the correction arrives in
// about the time the stagger takes rather than a whole poll interval later.
//
// ── The fan is not an on/off, and Matter's fan is not our fan ─────────────────────────────────────
//
// Ours is a power relay plus a separate 0-4 speed. Matter's `fan` device type carries a FanControl
// cluster with `FanMode` (Off/Low/Medium/High/On/Auto/Smart), `PercentSetting` and `PercentCurrent` —
// and in this esp-matter's default (legacy) data model it has **no `multi_speed` feature**, so there is
// no 0-4 `SpeedSetting` to map onto directly. That turns out to be the better set anyway: percent and
// mode are the two Google Home actually supports well.
//
// The mapping, chosen rather than fallen into:
//
//   * `percent = speed * 25`, so 0/25/50/75/100 for speeds 0-4. Percent is the honest control because
//     it is the only one with enough resolution for four steps.
//   * `FanMode` is derived from percent (Off / 1-33 Low / 34-66 Medium / 67-100 High), so speeds 3 and
//     4 both read as High. Information is lost there and it goes in the direction that matters least —
//     a mode is a coarse request, percent carries the detail.
//   * `fan_mode_sequence = 0` (OffLowMedHigh), **not** the config default of 2, which is
//     OffLowMedHighAuto. There is no Auto here, and advertising one would offer a mode that silently
//     did nothing.
//   * Speed is written *before* power, so the fan does not spin up at the previous speed first.
//   * Turning it off leaves the speed alone, so off-then-on returns to the speed it was at, which is
//     what a person expects from a fan switch. But percent is *reported* as 0 whenever the power relay
//     is off, because a fan that is not moving is not running at speed 2.

#include <esp_err.h>
#include <esp_log.h>
#include <nvs_flash.h>

#include <esp_matter.h>

#include "fan_map.h"
#include "orbit_http.h"
#include "orbit_realtime.h"
#include "orbit_led.h"
#include "orbit_mdns.h"
#include "orbit_persist.h"
#include "orbit_state.h"
#include "orbit_ui.h"
#include "relay_bridge.h"

using namespace esp_matter;
using namespace esp_matter::attribute;
using namespace esp_matter::endpoint;
using namespace chip::app::Clusters;

static const char *TAG = "orbit_matter";

/// Endpoint ids, filled in at creation. Matter allocates them; they are not ours to choose.
static uint16_t s_endpoint_id[ORBIT_RELAY_COUNT];

// The mapping itself lives in `fan_map.c` — pure C, no Matter, with native tests in
// `test/test_fan_map.c`. It duplicates two things from Matter's headers so that it can stay testable
// (the speed count and the FanMode values), and this is the seam where the duplication is checked
// rather than trusted. Each assert below is the difference between a rename upstream being a compile
// error and being a fan that quietly stops when asked to run slowly.
_Static_assert(ORBIT_FAN_SPEEDS == ORBIT_FAN_MAX_SPEED,
               "fan_map.h and relay_bridge.h disagree on the number of fan speeds");
static_assert(ORBIT_FAN_MODE_OFF == chip::to_underlying(FanControl::FanModeEnum::kOff), "FanMode Off");
static_assert(ORBIT_FAN_MODE_LOW == chip::to_underlying(FanControl::FanModeEnum::kLow), "FanMode Low");
static_assert(ORBIT_FAN_MODE_MEDIUM == chip::to_underlying(FanControl::FanModeEnum::kMedium),
              "FanMode Medium");
static_assert(ORBIT_FAN_MODE_HIGH == chip::to_underlying(FanControl::FanModeEnum::kHigh), "FanMode High");
static_assert(ORBIT_FAN_MODE_ON == chip::to_underlying(FanControl::FanModeEnum::kOn), "FanMode On");
static_assert(ORBIT_FAN_MODE_AUTO == chip::to_underlying(FanControl::FanModeEnum::kAuto), "FanMode Auto");
static_assert(ORBIT_FAN_MODE_SMART == chip::to_underlying(FanControl::FanModeEnum::kSmart),
              "FanMode Smart");

static int relay_for_endpoint(uint16_t endpoint_id)
{
    for (int i = 0; i < ORBIT_RELAY_COUNT; i++) {
        if (s_endpoint_id[i] == endpoint_id) return i;
    }
    return -1;
}

// ── hardware -> Matter ────────────────────────────────────────────────────────────────────────────

/// The bridge's observer. Runs on the poller's task, not a Matter thread.
///
/// When the controller cannot tell us the state, this reports **nothing** rather than reporting off.
/// Matter has no "unknown" for a Boolean OnOff, so the honest choice between a wrong value and a stale
/// one is the stale one: leaving the last known reading in place at least says "this is what it was",
/// whereas writing false would assert that the light is off — which is the reading most likely to be
/// wrong, and the one that would have Google Home cheerfully report a lit room as dark.
static void on_relay_change(orbit_relay_t which, orbit_relay_state_t state)
{
    uint16_t endpoint_id = s_endpoint_id[which];
    if (endpoint_id == 0) return;

    if (!state.known) {
        ESP_LOGW(TAG, "endpoint %u: the controller no longer knows this relay; leaving the last "
                      "reported value rather than asserting off", endpoint_id);
        return;
    }

    if (which == ORBIT_RELAY_FAN) {
        // Reported as stopped whenever the power relay is open, whatever speed the Arduino last
        // intended — see the note at the top of this file.
        uint8_t percent = state.on ? orbit_percent_from_speed(state.speed) : 0;

        esp_matter_attr_val_t pct = esp_matter_nullable_uint8(percent);
        update(endpoint_id, FanControl::Id, FanControl::Attributes::PercentSetting::Id, &pct);

        esp_matter_attr_val_t cur = esp_matter_uint8(percent);
        update(endpoint_id, FanControl::Id, FanControl::Attributes::PercentCurrent::Id, &cur);

        esp_matter_attr_val_t mode = esp_matter_enum8(orbit_fan_mode_from_percent(percent));
        update(endpoint_id, FanControl::Id, FanControl::Attributes::FanMode::Id, &mode);

        ESP_LOGI(TAG, "fan -> %s, speed %u (%u%%)", state.on ? "on" : "off", state.speed, percent);
        return;
    }

    esp_matter_attr_val_t val = esp_matter_bool(state.on);
    update(endpoint_id, OnOff::Id, OnOff::Attributes::OnOff::Id, &val);
    ESP_LOGI(TAG, "endpoint %u -> %s", endpoint_id, state.on ? "on" : "off");
}

// ── Matter -> hardware ────────────────────────────────────────────────────────────────────────────

/// Apply a fan percent: speed first, then power, and power off at 0.
static esp_err_t apply_fan_percent(uint8_t percent)
{
    uint8_t speed = orbit_speed_from_percent(percent);

    if (speed == 0) {
        // The speed is deliberately left where it was, so off-then-on returns to it.
        return orbit_relay_set(ORBIT_RELAY_FAN, false) ? ESP_OK : ESP_FAIL;
    }

    // Speed before power, so it does not spin up at the previous setting first. Both requests may go
    // back to back: the ESP8266 serialises relay actions behind its own stagger, and adding a delay
    // here would duplicate it.
    if (!orbit_relay_set_fan_speed(speed)) return ESP_FAIL;
    return orbit_relay_set(ORBIT_RELAY_FAN, true) ? ESP_OK : ESP_FAIL;
}

/// Every attribute write from a Matter client lands here.
///
/// Acting on `PRE_UPDATE` and returning an error is what refuses a write; see the note at the top for
/// why only an unreachable controller earns a refusal.
static esp_err_t app_attribute_update_cb(callback_type_t type, uint16_t endpoint_id, uint32_t cluster_id,
                                         uint32_t attribute_id, esp_matter_attr_val_t *val,
                                         void *priv_data)
{
    if (type != PRE_UPDATE) return ESP_OK;

    int which = relay_for_endpoint(endpoint_id);
    if (which < 0) return ESP_OK;

    if (cluster_id == OnOff::Id && attribute_id == OnOff::Attributes::OnOff::Id) {
        bool on = val->val.b;
        ESP_LOGI(TAG, "client asked endpoint %u to turn %s", endpoint_id, on ? "on" : "off");
        return orbit_relay_set((orbit_relay_t)which, on) ? ESP_OK : ESP_FAIL;
    }

    if (cluster_id == FanControl::Id) {
        if (attribute_id == FanControl::Attributes::PercentSetting::Id) {
            // Nullable. A null percent means "no explicit setting" and is not a request to stop, so
            // it is left alone rather than read as 0 — which would switch the fan off on a write that
            // asked for nothing.
            if (val->val.u8 == 0 && (val->type & ESP_MATTER_VAL_NULLABLE_BASE) && val->val.i32 < 0) {
                return ESP_OK;
            }
            ESP_LOGI(TAG, "client asked for %u%% fan", val->val.u8);
            return apply_fan_percent(val->val.u8);
        }
        if (attribute_id == FanControl::Attributes::FanMode::Id) {
            uint8_t percent = orbit_percent_from_fan_mode(val->val.u8);
            ESP_LOGI(TAG, "client asked for fan mode %u (%u%%)", val->val.u8, percent);
            return apply_fan_percent(percent);
        }
    }

    return ESP_OK;
}

/// Identify: a client asking "which physical thing are you?".
///
/// Logged and nothing more, on purpose. The obvious implementation is to blink the relay, and blinking
/// mains relays is exactly what the ESP8266's stagger exists to prevent — an identify request from a
/// phone must not become a burst of contactor operations on a shared supply. The LED strip is the right
/// thing to flash, and it is not ported yet.
static esp_err_t app_identification_cb(identification::callback_type_t type, uint16_t endpoint_id,
                                       uint8_t effect_id, uint8_t effect_variant, void *priv_data)
{
    ESP_LOGI(TAG, "identify on endpoint %u (effect %u) — not blinking a mains relay; see the comment",
             endpoint_id, effect_id);
    return ESP_OK;
}

/// Start everything that needs a working network. Idempotent, and called from more than one event on
/// purpose — see below.
static void services_up(void)
{
    // Every one of these is idempotent, so being called twice is free. That matters because there is
    // no single event that reliably means "the network is usable".
    orbit_relay_bridge_start();
    if (orbit_http_start() != ESP_OK) ESP_LOGE(TAG, "the HTTP surface did not start");
    if (orbit_mdns_start() != ESP_OK) {
        ESP_LOGE(TAG, "wled.local is NOT being advertised — the daemon addresses this node by that "
                      "name, so set ORBIT_WLED to its IP as a fallback");
    }
    if (orbit_realtime_start() != ESP_OK) ESP_LOGE(TAG, "the ambient listener did not start");
}

static void app_event_cb(const ChipDeviceEvent *event, intptr_t arg)
{
    switch (event->Type) {
    case chip::DeviceLayer::DeviceEventType::kInterfaceIpAddressChanged:
        // **This is the event that matters, not kCommissioningComplete.** The first version hung
        // everything off commissioning, which fires exactly once in the node's life — so an
        // already-paired node that rebooted would have come up with no HTTP server, no mDNS, no
        // ambient listener and no relay bridge. It would have looked like a dead node after every
        // power cut, and it would have passed a first-time-setup test perfectly.
        //
        // An IP address arriving is the real precondition: it happens on first commissioning *and* on
        // every subsequent boot once credentials are in NVS.
        ESP_LOGI(TAG, "IP address acquired — starting the networked services");
        services_up();
        break;

    case chip::DeviceLayer::DeviceEventType::kCommissioningComplete:
        // Kept, but only as a belt-and-braces second chance: by now heap is at its most plentiful
        // because BLE has been released. If the IP event already ran these, every call is a no-op.
        ESP_LOGI(TAG, "commissioning complete (free heap %u)",
                 (unsigned)esp_get_free_heap_size());
        services_up();
        break;

    default:
        break;
    }
}

// ── Bring-up ──────────────────────────────────────────────────────────────────────────────────────

extern "C" esp_err_t orbit_matter_start(void)
{
    esp_err_t err = nvs_flash_init();
    if (err == ESP_ERR_NVS_NO_FREE_PAGES || err == ESP_ERR_NVS_NEW_VERSION_FOUND) {
        ESP_ERROR_CHECK(nvs_flash_erase());
        err = nvs_flash_init();
    }
    ESP_ERROR_CHECK(err);

    // Before anything can read it. Costs a mutex and one NVS read — comfortably inside the ~36 KiB
    // of heap available at bootup, unlike the HTTP server and effect engine, which wait for
    // commissioning.
    orbit_state_init();

    // These three need **no network**, so they start here rather than waiting on an IP. A lamp that
    // will not light because the Wi-Fi is down is a worse lamp than one that lights and cannot be
    // told about. Persistence first, so the strip's first frame is the state the user left it in
    // rather than the defaults followed by a visible correction.
    if (orbit_persist_start() != ESP_OK) ESP_LOGE(TAG, "settings will not persist");
    if (orbit_led_start() != ESP_OK) ESP_LOGE(TAG, "the LED render path did not start");
    if (orbit_ui_start() != ESP_OK) ESP_LOGE(TAG, "the encoder/button UI did not start");

    node::config_t node_config;
    node_t *node = node::create(&node_config, app_attribute_update_cb, app_identification_cb);
    if (node == nullptr) {
        ESP_LOGE(TAG, "could not create the Matter node");
        return ESP_FAIL;
    }

    // The two lights. Created before the fan so the endpoint ids run in the order the room does.
    //
    // Every attribute starts at its default rather than at a guess about the room: the poller fills
    // them in within a few seconds, and a wrong initial value would be published to any client that
    // subscribed in between.
    static const char *names[] = { "main light", "night light" };
    for (int i = 0; i < 2; i++) {
        on_off_light::config_t light_config;
        endpoint_t *ep = on_off_light::create(node, &light_config, ENDPOINT_FLAG_NONE, nullptr);
        if (ep == nullptr) {
            ESP_LOGE(TAG, "could not create the %s endpoint", names[i]);
            return ESP_FAIL;
        }
        s_endpoint_id[i] = endpoint::get_id(ep);
        ESP_LOGI(TAG, "%s on endpoint %u", names[i], s_endpoint_id[i]);
    }

    fan::config_t fan_config;
    // OffLowMedHigh. Not the config default of 2 (OffLowMedHighAuto) — there is no Auto here, and
    // offering one would advertise a mode that silently did nothing.
    fan_config.fan_control.fan_mode_sequence =
        chip::to_underlying(FanControl::FanModeSequenceEnum::kOffLowMedHigh);
    endpoint_t *fan_ep = fan::create(node, &fan_config, ENDPOINT_FLAG_NONE, nullptr);
    if (fan_ep == nullptr) {
        ESP_LOGE(TAG, "could not create the fan endpoint");
        return ESP_FAIL;
    }
    s_endpoint_id[ORBIT_RELAY_FAN] = endpoint::get_id(fan_ep);
    ESP_LOGI(TAG, "fan on endpoint %u", s_endpoint_id[ORBIT_RELAY_FAN]);

    // Subscribe now, but do NOT start the bridge here. Its poller makes an HTTP request immediately,
    // and lwIP does not exist until `esp_matter::start()` has brought the network up — doing it here
    // asserted inside `sys_mutex_lock` and boot-looped the node. The start moved to `services_up()`.
    orbit_relay_set_observer(on_relay_change);

    err = esp_matter::start(app_event_cb);
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "esp_matter::start failed: %s", esp_err_to_name(err));
        return err;
    }

    ESP_LOGI(TAG, "Matter started — three endpoints, commissioning open");
    return ESP_OK;
}
