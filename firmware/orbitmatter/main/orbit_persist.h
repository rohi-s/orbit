// Keeping brightness, colour and effect across a power cut. Ported from
// `orbitnode/ORBITNODE_v0.1/persist.h` onto NVS.
//
// Two decisions carried over verbatim, both of which are the reason the original works well:
//
//   * **Debounced, not write-on-change.** A knob sweep or a slider drag is one flash write rather
//     than thirty. `PERSIST_DEBOUNCE_MS` is 4 s of stillness.
//   * **`lor` is never persisted.** Live override is a transient "the laptop is streaming and I want
//     the strip back"; persisting it would let a reboot leave ambient lighting permanently disabled
//     with no visible cause.
//
// The mutation paths — encoder, button, JSON API, `/win`, Matter — are never asked to announce that
// they changed anything. This module notices, by comparing snapshots. That is what keeps persistence
// from being a thing every writer has to remember.

#pragma once

#include <stdint.h>

#include "esp_err.h"

#ifdef __cplusplus
extern "C" {
#endif

/// Restore the saved state into the live intent, then start the debounced writer.
///
/// Call **before** the render path starts, so the strip's first frame is the state the user left it
/// in rather than the defaults followed by a visible correction.
esp_err_t orbit_persist_start(void);

#ifdef __cplusplus
}
#endif
