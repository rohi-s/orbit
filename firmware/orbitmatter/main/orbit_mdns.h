// Advertising the node as `wled.local`, plus the three service records the Arduino build published.
//
// ── This is not cosmetic ──────────────────────────────────────────────────────────────────────────
//
// The daemon addresses this node **by name**: `ORBIT_WLED` defaults to `wled.local` in both
// `daemon/src/voice/wake.rs:157` and `daemon/src/integration/wled.rs:1254`. Without this the daemon
// cannot reach the node at all — no ambient stream, no control — and the failure presents as a dead
// node rather than as a missing service, which is the expensive way for it to fail.
//
// ── Two mDNS responders, and why that is the chosen risk ──────────────────────────────────────────
//
// Matter needs mDNS too, and this build has `CONFIG_USE_MINIMAL_MDNS=y`: CHIP runs its **own** minimal
// responder and does not use the `espressif/mdns` component at all (`nm` on the ELF before this change
// found no `mdns_*` symbols). Two options, both imperfect:
//
//   1. Switch Matter to the platform responder (`USE_MINIMAL_MDNS=n`) and share one. Rejected:
//      `ESP32DnssdImpl.cpp:164` calls `mdns_hostname_set(service->mHostName)` on every publish, with
//      Matter's own MAC-derived name. It would overwrite `wled` whenever it re-advertised, so the
//      daemon's route would disappear at exactly the moments Matter was busiest.
//
//   2. Leave Matter's responder alone and run the espressif component alongside it for our records
//      only. **Chosen.** It cannot perturb commissioning, which is the thing the user actually asked
//      for, and the two responders defend different names for the same address — which mDNS permits.
//
// The honest cost of (2) is that two responders share UDP 5353, and **that has not been verified on
// hardware.** If it does misbehave on the bench, the escape hatch is already built and costs nothing:
// the daemon reads `ORBIT_WLED`, so pointing it at the node's IP address bypasses mDNS entirely. That
// is one environment variable, not a firmware change — which is why this risk was acceptable to take
// rather than design around.

#pragma once

#include "esp_err.h"

#ifdef __cplusplus
extern "C" {
#endif

/// Publish the hostname and services. Idempotent.
///
/// Call once the network is up — from the commissioning hook with the rest, not from `app_main`.
/// Calling it before there is an IP publishes records for an address that does not exist yet.
esp_err_t orbit_mdns_start(void);

#ifdef __cplusplus
}
#endif
