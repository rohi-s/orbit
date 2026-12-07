// The effects engine, ported from Arduino/FastLED to plain C11.
//
// ── What this is a port of ────────────────────────────────────────────────────────────────────────
//
// `firmware/orbitnode/ORBITNODE_v0.1/effects.h`, all 27 effects of it, with FastLED's vocabulary
// swapped for `orbit_color.h`'s and `millis()` swapped for a `now_ms` argument. That original file
// states why it exists at all and the reasoning has not changed, so it is not repeated here beyond
// the two things a caller has to know:
//
//   * **The effect ids are WLED's, not sequential.** Two callers already speak in WLED numbers and
//     neither is being changed: `daemon/src/integration/light.rs` holds a hardcoded name→id table and
//     sets effects with `GET /win&FX={id}`, and the legacy Android app posts `{"seg":[{"fx":N}]}` and
//     fills its dropdown from `/json/eff`. Gaps in the id space are reported as "RSVD", which is
//     WLED's own spelling, so a dropdown built by index shows something truthful rather than a blank.
//   * **Ids >= 100 are Orbit's.** That block is empty in WLED, so nothing is shadowed.
//
// ── Why it is pure C with no ESP-IDF ──────────────────────────────────────────────────────────────
//
// Time arrives as `now_ms` and the frame arrives as a pointer. There is no `millis()`, no FreeRTOS, no
// `esp_log`, and no file-scope mutable state that a test cannot reach. That is what lets
// `test/test_orbit_effects.c` build and run on the laptop with a plain `cc`, which is the whole point:
// the bugs this module produces — a fade tail that restarts, a write one past the end, an effect that
// is subtly static — are invisible in review and obvious on a strip, and a strip is not always in the
// room.
//
// ── The frame is bytes, not pixels ────────────────────────────────────────────────────────────────
//
// `frame_rgb` is `count * 3` bytes in RGB order, which is exactly `orbit_led.c`'s `s_frame`. Taking it
// as bytes rather than as `orbit_rgb_t *` means no cast and no aliasing question at the one call site
// that matters, and the per-pixel helpers inside the .c cost nothing after inlining.
//
// **The previous frame's contents are an input.** Chase, Twinkle, Dissolve, Fireworks and Rain all
// fade what is already there and then add to it; handing them a freshly-zeroed buffer every tick would
// render them as bare sparks with no tails. `orbit_led.c` already keeps one persistent buffer, so this
// works by construction — but a second caller with a scratch buffer would get a different, wrong
// effect, and this is the sentence that says so.

#pragma once

#include <stdbool.h>
#include <stdint.h>

#include "orbit_color.h"
#include "orbit_state.h"

#ifdef __cplusplus
extern "C" {
#endif

// ── Effect ids ────────────────────────────────────────────────────────────────────────────────────

#define ORBIT_FX_ROOM_LEVEL 100
#define ORBIT_FX_ROOM_BANDS 101
#define ORBIT_FX_SUNRISE 102

/// The highest id that exists at all. `/json/eff` emits `ORBIT_FX_MAX_ID + 1` entries so that list
/// index means effect id, filling the gaps with "RSVD".
#define ORBIT_FX_MAX_ID 102

// ── Effect and palette names ──────────────────────────────────────────────────────────────────────
//
// These live here, not in `orbit_http.c`. That file carries its own copy today with a comment saying
// so ("when the effect engine is ported they should move to it and this file should include its
// header instead"); this is that header. The list must keep agreeing with
// `daemon/src/integration/light.rs`'s `WLED_EFFECTS` table, and one copy is hard enough to keep in
// step with it.

typedef struct {
    uint8_t id;
    const char *name;
} orbit_fx_entry_t;

/// Only the effects that are really implemented, in ascending id order. Not indexed by id — there are
/// gaps. Use `orbit_fx_name` to go from an id to a name.
extern const orbit_fx_entry_t ORBIT_FX[];

/// The number of *real* effects (30), which is deliberately not `ORBIT_FX_MAX_ID + 1` (103). WLED
/// reports the first as `info.fxcount` while serving the second from `/json/eff`; that inconsistency
/// is WLED's and is preserved, because a client that trusted `fxcount` to size the list would already
/// be wrong against real WLED.
extern const uint8_t ORBIT_FX_COUNT;

/// Palette names, indexed by palette id, gaps filled with "RSVD" for the same reason.
extern const char *const ORBIT_PALETTES[];
extern const uint8_t ORBIT_PALETTE_COUNT;

/// The name of an effect id, or "RSVD" for a slot that is not implemented.
const char *orbit_fx_name(uint8_t id);

/// Whether an id names a real effect. An id that does not still renders — as Solid — because a dark
/// strip after setting an effect is indistinguishable from a crash, while a lit strip in the wrong
/// style is obviously a fallback.
bool orbit_fx_exists(uint8_t id);

// ── Render context ────────────────────────────────────────────────────────────────────────────────
//
// Five effects are not pure functions of `(state, now_ms)`: Rain walks a head position, Candle holds a
// flicker level and its next step time, Sunrise remembers when it started, and the whole sparkle
// family draws from a pseudo-random sequence. In the Arduino original each of those was a `static`
// inside its function, plus FastLED's file-scope `rand16seed`.
//
// **Why that state is here rather than file-scope, given the render task is the only caller today.**
// It is not thread safety — one task is one task, and adding a mutex to a 99-pixel loop would be
// theatre. It is that a hidden `static` is exactly what makes an effect untestable: "Candle changes
// over time" and "Candle is stable when nothing has changed" cannot both be asserted if the previous
// test left the level at 203. A context the test can zero costs one pointer in the inner loop and buys
// every one of those assertions. The second reason is smaller but real: `orbit_effects_render` keeps a
// module-global default context so the render task's call stays one line, and if a second consumer
// ever appears — a preview renderer for the built-in page, say — it gets its own context instead of
// stealing the strip's random sequence and its Sunrise start time.
typedef struct {
    /// FastLED's `rand16seed`, seeded to FastLED's own `RAND16_SEED` (1337) by
    /// `orbit_effects_ctx_init`. Mutable, and the reason the sparkle family cannot be a pure function.
    uint16_t rand16seed;

    uint16_t rain_head;

    uint8_t candle_level;
    uint32_t candle_next_ms;

    uint32_t sunrise_start_ms;
    bool sunrise_running;

    /// Last effect id rendered, so a change can reset per-effect state. This replaces the original's
    /// `effectSelected(id)` hook, which `orbit_http.c` records as "could not be ported" because it
    /// belonged to an engine that did not exist yet. Detecting the change here rather than requiring a
    /// notification means nothing can forget to call it — and the thing it resets, Sunrise, fails
    /// silently and slowly when it is forgotten (the ramp resumes mid-dawn instead of starting at
    /// night, fifteen minutes from anyone noticing).
    uint8_t last_fx;
    bool have_last_fx;

    /// Room-mode input, 0..255 each. See `orbit_effects_set_audio_ctx`.
    uint8_t audio_level;
    uint8_t audio_bass;
    uint8_t audio_mid;
    uint8_t audio_treble;
} orbit_effects_ctx_t;

/// Zero a context and seed its RNG. Safe to call again to reset; `orbit_effects_reset` does exactly
/// this to the module-global default context.
void orbit_effects_ctx_init(orbit_effects_ctx_t *ctx);

// ── Rendering ─────────────────────────────────────────────────────────────────────────────────────

/// Render one frame of `state->fx` into `frame_rgb`, using the module-global default context.
///
/// `frame_rgb` must be at least `count * 3` bytes and holds the previous frame on entry (see the note
/// at the top). A NULL frame, a NULL state or a zero count is a no-op rather than a crash.
///
/// Brightness is **not** applied here. `orbit_led.c` applies it once, after the power limiter, so that
/// the encoder and the app's slider work uniformly across every effect instead of each effect having
/// to remember them — and so the limiter always sees full-scale values to reason about.
void orbit_effects_render(uint8_t *frame_rgb, uint16_t count, const orbit_node_state_t *state,
                          uint32_t now_ms);

/// The same, against a caller-owned context. This is what the tests use.
void orbit_effects_render_ctx(orbit_effects_ctx_t *ctx, uint8_t *frame_rgb, uint16_t count,
                              const orbit_node_state_t *state, uint32_t now_ms);

/// Reset the default context: fresh RNG seed, Sunrise back to night, Candle back to its starting
/// level. Exposed mostly so a caller can restart Sunrise deliberately.
void orbit_effects_reset(void);

/// Feed the two Room-mode effects.
///
/// `orbit_state.h` drops `audio.h` and the `MIC_*` configuration outright and voice was halted on
/// 2026-08-31, so nothing calls this today and both Room effects render a silent room — a dark strip
/// with the floor the original gives it, not black. The effects are still ported and still listed,
/// because their ids are already in `daemon/src/integration/light.rs` and in the app's dropdown, and
/// an id that vanishes is a 400 nobody can explain. When a microphone comes back, it calls this; no
/// other part of the engine changes.
void orbit_effects_set_audio(uint8_t level, uint8_t bass, uint8_t mid, uint8_t treble);
void orbit_effects_set_audio_ctx(orbit_effects_ctx_t *ctx, uint8_t level, uint8_t bass, uint8_t mid,
                                 uint8_t treble);

/// Resolve `state->pal` to a palette, as the original's `currentPalette()` did. Exposed because it is
/// worth testing on its own and because the "Random Cycle" palette is the one part of the colour path
/// that depends on the clock.
orbit_palette16_t orbit_effects_palette(const orbit_node_state_t *state, uint32_t now_ms);

// ── FastLED pieces `orbit_color` deliberately left out ────────────────────────────────────────────
//
// `orbit_color.h` says why they are not there: neither is a colour primitive, both carry their own
// state or tables, and both deserve their own tests. They are here, ported from the same FastLED
// checkout (d5e9f0d8 in ~/orbit-references/fastled) by the same rule — the real tables and the real
// constants, read out of the source, not reconstructed.

/// FastLED's 2-D `inoise8`, from `src/noise.cpp.hpp`. Output 0..255, centred near 128.
///
/// Only the 2-D form is ported, because `fxNoise` and `fxFireFlicker` are the only callers and both
/// use it. The 1-D and 3-D forms are a different set of gradient cases, not a special case of this
/// one, and porting code with no caller is how a table gets a typo nobody finds.
uint8_t orbit_inoise8(uint16_t x, uint16_t y);

/// The signed pre-scaling value, -64..+64. Exposed for the tests; effects want `orbit_inoise8`.
int8_t orbit_inoise8_raw(uint16_t x, uint16_t y);

/// FastLED's `rand16seed` LCG: `X(n+1) = 2053 * X(n) + 13849`, all in 16 bits.
///
/// The seed is an in/out parameter rather than a global, for the reasons on `orbit_effects_ctx_t`.
/// Sequence and constants are FastLED's exactly, so a strip renders the same sparkle it always did.
uint16_t orbit_random16(uint16_t *seed);
uint8_t orbit_random8(uint16_t *seed);

/// `random8(lim)` — 0..lim-1, by FastLED's `(r * lim) >> 8`, which is not uniform and is not meant to
/// be. `lim == 0` yields 0.
uint8_t orbit_random8_below(uint16_t *seed, uint8_t lim);

/// `random8(min, lim)`.
uint8_t orbit_random8_between(uint16_t *seed, uint8_t min, uint8_t lim);

/// `random16(lim)` — 0..lim-1, by `(lim * r) >> 16`. `lim == 0` yields 0.
uint16_t orbit_random16_below(uint16_t *seed, uint16_t lim);

#ifdef __cplusplus
}
#endif
