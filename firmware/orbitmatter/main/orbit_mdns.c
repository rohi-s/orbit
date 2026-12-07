#include "orbit_mdns.h"

#include <stdio.h>

#include "esp_log.h"
#include "mdns.h"

#include "orbit_state.h"

static const char *TAG = "orbit_mdns";
static bool s_started;

/// The hostname the daemon resolves. `wled`, so that `wled.local` answers.
///
/// It is WLED's name rather than Orbit's because this node has always presented itself as WLED to the
/// Android app and to the daemon's light path — the compatibility claim in `ORBIT_WLED_COMPAT_VERSION`
/// is the same decision. Renaming it here would be a breaking change dressed as tidying.
#define ORBIT_MDNS_HOSTNAME "wled"

esp_err_t orbit_mdns_start(void)
{
    if (s_started) return ESP_OK;

    // `mdns_init` is safe to call even though Matter has its own responder: with
    // CONFIG_USE_MINIMAL_MDNS=y, CHIP never touches this component, so this is the only user of it.
    // See the header for why sharing one responder was rejected.
    esp_err_t err = mdns_init();
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "mdns_init failed: %s — the daemon will not find wled.local",
                 esp_err_to_name(err));
        return err;
    }

    err = mdns_hostname_set(ORBIT_MDNS_HOSTNAME);
    if (err != ESP_OK) {
        // Logged loudly because this is the failure that looks like a dead node. Everything else here
        // is a nicety; this line is the node's address.
        ESP_LOGE(TAG, "could not claim %s.local: %s", ORBIT_MDNS_HOSTNAME, esp_err_to_name(err));
        return err;
    }
    mdns_instance_name_set(ORBIT_NODE_NAME);

    // `_http._tcp` and `_wled._tcp`, as the Arduino build published them. The second is what a WLED
    // client scans for, and the Android app's discovery uses it.
    mdns_service_add(NULL, "_http", "_tcp", 80, NULL, 0);
    mdns_service_add(NULL, "_wled", "_tcp", 80, NULL, 0);

    // `_orbit-node._tcp` with TXT, because the hostname alone can no longer identify this board — it
    // deliberately answers to WLED's name, so something has to say "this is Orbit's node, this is what
    // it has". The keys are the Arduino build's.
    char leds[8];
    char port[8];
    snprintf(leds, sizeof(leds), "%d", ORBIT_LED_COUNT);
    snprintf(port, sizeof(port), "%d", ORBIT_REALTIME_PORT);

    mdns_txt_item_t txt[] = {
        { "version", ORBIT_NODE_VERSION },
        { "leds", leds },
        { "realtime", port },
    };
    mdns_service_add(NULL, "_orbit-node", "_tcp", 80, txt, sizeof(txt) / sizeof(txt[0]));

    s_started = true;
    ESP_LOGI(TAG, "advertising %s.local (_http, _wled, _orbit-node)", ORBIT_MDNS_HOSTNAME);
    return ESP_OK;
}
