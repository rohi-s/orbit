// ─────────────────────────────────────────────────────────────────────────────
// persist.h — remember the local intent across a power cut.
//
// ## Why this is not optional
//
// The strip is behind a wall-mounted monitor on a shared 5 V supply, and it has a documented
// history of power trouble — docs/bias-lighting-setup-documentation.md has a whole section
// called "Flicker resolution (what fixed it)" about inrush and mains noise on this rail. So
// power interruptions are an expected event here, not a rare one.
//
// Without this file every interruption resets the strip to Warm at brightness 128, and the
// user re-picks their colour by hand. WLED persisted its state, so losing that would be a
// visible regression rather than a missing nicety.
//
// ## Why the write is debounced
//
// The encoder emits a step per detent and the brightness slider in the web UI emits on every
// change. Writing NVS on each one would put thousands of writes a week onto flash whose
// endurance is finite, to record intermediate values nobody wanted. So changes mark the state
// dirty and a single write happens once things have been still for a moment.
//
// Realtime frames are deliberately *not* persisted, and that is the whole point of the
// local/realtime split in state.h: what gets remembered is what the user chose, never what the
// laptop was streaming when the power went out.
// ─────────────────────────────────────────────────────────────────────────────
#pragma once

#include <Preferences.h>
#include "state.h"

// Long enough that a knob sweep or a slider drag is one write rather than thirty.
#define PERSIST_DEBOUNCE_MS 4000UL

static Preferences prefs;
static bool persistDirty = false;
static uint32_t persistDirtyAtMs = 0;

// What is believed to be on flash. Every mutation path — the button, the encoder, the JSON
// API, /win — just writes to `state` and is never asked to announce that it did; this snapshot
// is what lets the change be noticed instead of reported.
static NodeState persistedState;

// The last value seen by this function, which is what makes "has it been still?" answerable.
// Comparing against `persistedState` alone cannot tell a settled change from an ongoing one.
static NodeState lastSeenState;

static bool stateDiffers(const NodeState& a, const NodeState& b) {
  // `lor` is excluded on purpose. Live override is a transient workaround for "the laptop is
  // streaming and I want the strip back" — persisting it would mean a reboot could leave
  // ambient lighting permanently disabled with no visible cause.
  return a.on != b.on || a.bri != b.bri || a.fx != b.fx || a.sx != b.sx
      || a.ix != b.ix || a.pal != b.pal || a.col != b.col || a.col2 != b.col2;
}

void loadState() {
  // Read-write, because the boot counter is incremented here. It is the one value that must be
  // written on every boot rather than debounced — its whole purpose is to survive a device that
  // is rebooting repeatedly, which is exactly the case where a debounced write never lands.
  prefs.begin("orbitnode", false);
  bootCount = prefs.getUInt("boots", 0) + 1;
  prefs.putUInt("boots", bootCount);
  state.on = prefs.getBool("on", state.on);
  state.bri = prefs.getUChar("bri", state.bri);
  state.fx = prefs.getUChar("fx", state.fx);
  state.sx = prefs.getUChar("sx", state.sx);
  state.ix = prefs.getUChar("ix", state.ix);
  state.pal = prefs.getUChar("pal", state.pal);
  uint32_t c1 = prefs.getUInt("col", ((uint32_t)state.col.r << 16) | ((uint32_t)state.col.g << 8) | state.col.b);
  uint32_t c2 = prefs.getUInt("col2", 0);
  prefs.end();

  state.col = CRGB((c1 >> 16) & 0xFF, (c1 >> 8) & 0xFF, c1 & 0xFF);
  state.col2 = CRGB((c2 >> 16) & 0xFF, (c2 >> 8) & 0xFF, c2 & 0xFF);
  persistedState = state;
  lastSeenState = state;
}

void pollPersist(uint32_t now) {
  // Anything moved since the last poll: re-arm and wait. A knob sweep lands here repeatedly
  // and so never gets interrupted by a write halfway through.
  if (stateDiffers(state, lastSeenState)) {
    lastSeenState = state;
    persistDirtyAtMs = now;
    persistDirty = true;
    return;
  }
  if (!persistDirty) return;
  if ((now - persistDirtyAtMs) < PERSIST_DEBOUNCE_MS) return;

  // Settled. Write only if it is genuinely different from what is on flash — a change that
  // was undone before the timer expired needs no write at all.
  if (!stateDiffers(state, persistedState)) {
    persistDirty = false;
    return;
  }

  prefs.begin("orbitnode", false);
  prefs.putBool("on", state.on);
  prefs.putUChar("bri", state.bri);
  prefs.putUChar("fx", state.fx);
  prefs.putUChar("sx", state.sx);
  prefs.putUChar("ix", state.ix);
  prefs.putUChar("pal", state.pal);
  prefs.putUInt("col", ((uint32_t)state.col.r << 16) | ((uint32_t)state.col.g << 8) | state.col.b);
  prefs.putUInt("col2", ((uint32_t)state.col2.r << 16) | ((uint32_t)state.col2.g << 8) | state.col2.b);
  prefs.end();

  persistedState = state;
  persistDirty = false;
}
