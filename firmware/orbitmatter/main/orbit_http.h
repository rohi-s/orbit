// The node's HTTP surface, ported from `firmware/orbitnode/ORBITNODE_v0.1/api.h` onto ESP-IDF's
// `esp_http_server`.
//
// The routes and every JSON field name are a **compatibility contract**, not a design. Three clients
// already speak it and none of them are being changed:
//
//   * `daemon/src/integration/wled.rs`  — GET /json/state (reads `seg[0].stop`, `live`, `bri`, `on`),
//                                          GET /json/info (reads `live`, `lm`, `lip`)
//   * `daemon/src/integration/light.rs` — GET /win&FX={id}  (note the `&`, not `?`)
//   * the Android app                   — GET /json/state, /json/info, /json/eff, /json/pal and a
//                                          partial POST to /json/state, merged and echoed back
//                                          (`legacy/roomcontrol-android/.../WledApi.kt`, and the live
//                                          `android/.../OrbitDirect.kt` which posts the same shape)
//
// Renaming or dropping a field here breaks one of those silently, which is why `orbit_http.c` carries
// the emitted documents as literal text rather than through any serialiser that might reorder or
// re-spell them.
//
// ── Lifecycle ─────────────────────────────────────────────────────────────────────────────────────
//
// `orbit_http_start()` is deliberately **not** callable from `app_main`. Free heap is ~36 KiB at boot
// and only rises to ~102-112 KiB once Matter commissioning releases BLE, and this server holds ~10 KiB
// of that while idle, ~11 KiB serving a GET and up to ~21 KiB mid-POST while cJSON holds a parse tree
// (the accounting, and the caps that bound the last figure, are at the top of `orbit_http.c`). Call it
// after commissioning completes; call it again as often as you like, it is idempotent.
//
// `orbit_state_init()` must already have been called — this module only reads and writes state through
// the accessors in `orbit_state.h` and never initialises them.

#pragma once

#include "esp_err.h"

#ifdef __cplusplus
extern "C" {
#endif

/// Start the HTTP server on port 80. Idempotent: a second call while it is already running returns
/// ESP_OK and does nothing.
///
/// Returns whatever `httpd_start()` returned on failure (`ESP_ERR_HTTPD_ALLOC_MEM` when the heap is
/// too tight, `ESP_ERR_HTTPD_TASK` when the task will not launch), leaving nothing running.
esp_err_t orbit_http_start(void);

/// Stop the server and release everything it holds, including its ~8 KiB task stack. Safe to call when
/// it is not running.
void orbit_http_stop(void);

#ifdef __cplusplus
}
#endif
