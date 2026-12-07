// The node's own state — the WLED-shaped intent the Android app talks to, ported off Arduino.
//
// ── The assumption that stops being true in this port ─────────────────────────────────────────────
//
// `firmware/orbitnode/ORBITNODE_v0.1/state.h` keeps `state`, `realtime` and `leds` as plain globals,
// and says why:
//
//     Plain globals rather than a class. This is a single-translation-unit Arduino sketch on a
//     single core with no threads; an accessor layer would add indirection and no safety.
//
// That was correct there and is **wrong here**. This firmware is FreeRTOS with several tasks that all
// touch this state: Matter's own stack thread, `esp_http_server`'s worker, the relay bridge's poller,
// the realtime UDP listener and the render tick. `state.bri` read while another task writes it is a
// genuine race, and the symptom — an occasional wrong frame, or a `/json/state` response that
// disagrees with itself field by field — is the kind that gets blamed on the network for a week.
//
// So the accessor layer that would have been pure overhead on the ESP8266 is load-bearing on the C3.
// It is also what lets the HTTP surface and the effect engine be written against a stable contract at
// the same time instead of one after the other.
//
// **Snapshot semantics.** Readers take a copy of the whole struct rather than reading fields one at a
// time, because a `/json/state` reply assembled from six separately-locked reads can describe a state
// that never existed — brightness from before a change and effect id from after it.
//
// ── What is deliberately not carried over ─────────────────────────────────────────────────────────
//
// `WIFI_SSID` / `WIFI_PASSWORD` from `config.h` are **dropped**. Matter provisions the network during
// commissioning, so the credentials are neither needed nor wanted, and a hardcoded password in
// firmware is worth losing on its own merits.
//
// `audio.h` and the `MIC_*` configuration are dropped too — voice is halted, and the RAM matters here
// in a way it did not before: free heap is ~36 KiB at bootup.

#pragma once

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// ── Constants carried over from config.h ──────────────────────────────────────────────────────────

#define ORBIT_NODE_NAME "Orbit Node"
#define ORBIT_NODE_VERSION "0.1.0"

/// Reported to the Android app as WLED's version. The app branches on it, so it is a compatibility
/// claim rather than a label — see `WledApi.kt`.
#define ORBIT_WLED_COMPAT_VERSION "0.16.0-orbit"

#define ORBIT_LED_COUNT 99
#define ORBIT_LED_PIN 3
#define ORBIT_DEFAULT_BRIGHTNESS 128
#define ORBIT_RENDER_INTERVAL_MS 16

/// The current budget, unchanged: 4.5 A at 5 V.
#define ORBIT_LED_MILLIAMPS_BUDGET 4500
#define ORBIT_LED_VOLTS 5

#define ORBIT_REALTIME_PORT 21324
#define ORBIT_REALTIME_GRACE_MS 400UL

#define ORBIT_ENCODER_A_PIN 0
#define ORBIT_ENCODER_B_PIN 1
#define ORBIT_BUTTON_PIN 7
#define ORBIT_ENCODER_ACTIVE_LOW 1
#define ORBIT_ENCODER_STEPS_PER_DETENT 4
#define ORBIT_ENCODER_BRIGHTNESS_STEP 8
#define ORBIT_BUTTON_LONG_PRESS_MS 700UL
#define ORBIT_BUTTON_DEBOUNCE_MS 25UL

// ── Colour ────────────────────────────────────────────────────────────────────────────────────────

/// Replaces FastLED's `CRGB`.
///
/// Byte order here is **RGB**, the order the API speaks. The strip's own GRB wire order is the LED
/// driver's business and is applied when the frame is pushed out, not stored here — keeping the wire
/// order out of the state is what stops a red/green swap from leaking into `/json/state`.
typedef struct {
    uint8_t r;
    uint8_t g;
    uint8_t b;
} orbit_rgb_t;

// ── Intent ────────────────────────────────────────────────────────────────────────────────────────

/// Field names match WLED's because they go out over `/json/state` verbatim and the Android app
/// deserialises them by name (`WledSeg` in `WledApi.kt`). Renaming any of these breaks the app.
typedef struct {
    bool on;
    uint8_t bri;

    uint8_t fx;   ///< effect id
    uint8_t sx;   ///< effect speed
    uint8_t ix;   ///< effect intensity
    uint8_t pal;  ///< palette id

    orbit_rgb_t col;   ///< primary; defaults to "Warm" (255,160,0), the app's first swatch
    orbit_rgb_t col2;  ///< secondary, for effects that want a background

    /// Live override, WLED semantics exactly:
    ///   0 — realtime data wins (the default, and what the daemon assumes)
    ///   1 — ignore realtime until the stream stops, then fall back to 0
    ///   2 — ignore realtime until reboot
    ///
    /// This field is why the app works during ambient playback at all. A direct write with `lor == 0`
    /// while a stream is running is, in the words of the original notes, "accepted, stored, and
    /// invisible — worse than failing, because it looks like it worked."
    uint8_t lor;
} orbit_node_state_t;

/// Anything with `HOLD_INDEFINITE` asked to keep the strip until told otherwise.
#define ORBIT_HOLD_INDEFINITE 0xFFFFFFFFUL

typedef struct {
    bool active;
    uint32_t last_packet_ms;
    uint32_t hold_ms;

    /// Dotted quad of whoever is streaming, for reporting. 0 when nothing is.
    uint32_t source_ip;
    const char *proto_name;

    uint32_t frames;
    uint32_t frames_dropped;

    /// Packets understood but suppressed by `lor`. Reported because "the daemon is streaming and the
    /// strip is ignoring it" is otherwise invisible, and is the single most confusing state this
    /// firmware can be in.
    uint32_t frames_overridden;
} orbit_realtime_t;

// ── Accessors ─────────────────────────────────────────────────────────────────────────────────────

/// Must be called once before anything else touches the state. Idempotent.
void orbit_state_init(void);

/// A consistent copy of the whole intent. Never a partial read; see the note at the top.
orbit_node_state_t orbit_state_get(void);

/// Replace the whole intent. Callers that want to change one field read, modify and write — under
/// `orbit_state_modify` if the change must not race another writer.
void orbit_state_set(const orbit_node_state_t *next);

/// Read-modify-write under one lock, for changes that depend on the current value (a brightness step
/// from the encoder, say). The callback runs with the lock held: it must not block, and must not call
/// back into this module.
typedef void (*orbit_state_edit_t)(orbit_node_state_t *state, void *ctx);
void orbit_state_modify(orbit_state_edit_t edit, void *ctx);

orbit_realtime_t orbit_realtime_get(void);
void orbit_realtime_set(const orbit_realtime_t *next);

/// Whether realtime data currently owns the strip, given `lor` and the hold window.
bool orbit_realtime_holds(uint32_t now_ms);

/// Boot count, reported through the status API beside the reset reason.
///
/// Kept in NVS rather than RTC memory, deliberately: `RTC_DATA_ATTR` survives a reset but not a power
/// cycle, so on a board that is never deep-slept it would read 1 for ever — a permanently plausible
/// number that could never reveal the crash-loop it exists to reveal.
uint32_t orbit_boot_count(void);

#ifdef __cplusplus
}
#endif
