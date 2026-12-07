// ─────────────────────────────────────────────────────────────────────────────
// audio.h — the INMP441 microphone, for "room mode".
//
// ## What this is for, and what it is deliberately not
//
// docs/ORBIT.md §6.4 splits audio-reactive lighting into two modes on purpose:
//
//   * **Room mode** — this file. The node reads its own mic and drives the strip. Its whole
//     value is that it works with the laptop off.
//   * **Source mode** — the laptop captures its own output, computes the FFT, and sends
//     colours. Already built: daemon/src/ambient.rs. Its module note is blunt about why it is
//     the better of the two — "That listens to the *room*, which on a desk means it responds
//     to typing, speech and the fan as much as to music, and cannot tell them apart."
//
// So room mode is the fallback, not the headline, and it is scoped accordingly. Source mode
// arrives as realtime pixels and needs nothing from this file.
//
// ## Why three one-pole filters and not an FFT
//
// docs/PROJECT_PLAN.md §9a.1: "Adding FFT *and* wake-word detection to that core is the
// tightest budget in the project. Scope the on-node DSP deliberately; §3's 'the laptop does
// the work' applies here as much as to the phone."
//
// Three bands is all the strip can show — it has three thirds and three colour channels. A
// 256-point FFT would compute 128 bins to average them back down to three, on a core with no
// hardware floating point (ESP32-C3 is RISC-V RV32IMC: no FPU, so every float is a library
// call). The filter cascade below is two multiply-accumulates per sample in fixed point, and
// it produces the same three numbers.
//
// If a real spectrum is ever wanted on-node, that is the moment to reconsider — not before.
// ─────────────────────────────────────────────────────────────────────────────
#pragma once

#include <Arduino.h>
#include "config.h"

#if MIC_ENABLED
#include <ESP_I2S.h>
static I2SClass i2sMic;
#endif

// Whether the mic actually came up. Reported through /api/status, because "room mode does
// nothing" has two very different causes — no I2S, or a silent room — and guessing between
// them at the bench wastes an evening.
static bool micReady = false;

// Envelope state, 0..255 each.
static uint8_t envLevel = 0;
static uint8_t envBass = 0;
static uint8_t envMid = 0;
static uint8_t envTreble = 0;

// Slow-moving peak, for automatic gain.
//
// There is no measured sensitivity figure for this microphone in this enclosure — the docs
// record the wiring but never a signal level, and there is no hardware here to measure it on.
// A hardcoded gain constant would therefore be a guess that only shows up as "the lights
// barely move" or "the lights are always full". An AGC turns that unknown into a self-
// correcting one: the loudest thing heard in the last few seconds becomes full scale.
static uint32_t agcPeak = 1;

// Filter memories, Q0 with Q12 coefficients (see the note on int32 headroom below).
static int32_t lpBass = 0;
static int32_t lpMid = 0;

// One-pole coefficients in Q12, alpha = 2*pi*fc/fs at fs = 16 kHz:
//   250 Hz  -> 0.098 -> 402
//   2000 Hz -> 0.785 -> 3215
// Q12 rather than Q15 for headroom: the product (x - y) * alpha must stay inside int32, and
// with 16-bit samples Q15 peaks at 2.1e9 against a 2.147e9 limit. Q12 peaks at 2.7e8.
// Overflow here would not look like a bug, it would look like the microphone clipping.
#define ALPHA_BASS_Q12 402
#define ALPHA_MID_Q12 3215

// Attack and release, as fractions out of 256 applied per update.
//
// Copied in spirit from daemon/src/ambient.rs, whose status note describes the tuning as
// "heavily smoothed with a fast attack and slow release. It is bias lighting behind a
// monitor, so it is meant to breathe rather than strobe." Room mode should not feel like a
// different instrument from source mode.
#define ENV_ATTACK 160
#define ENV_RELEASE 12

// Release is applied on a clock, not per call.
//
// This is the fix for the failure docs/GOTCHAS.md names directly: "any loop shaped `read a
// chunk → update → repeat` stops updating when playback stops. For a visualiser that means
// the lights freeze on the last colour instead of fading, which looks like a smoothing bug."
// Here the read can return nothing — the I2S timeout is short on purpose — so decay must not
// be conditional on samples arriving.
#define ENV_DECAY_INTERVAL_MS 20
static uint32_t lastDecayMs = 0;

void setupAudio() {
#if MIC_ENABLED
  // Pin order is setPins(bclk, ws, dout, din, mclk). The INMP441 is input only, so dout is
  // -1; there is no MCLK on the PCB (the docs' AudioReactive config records "Pin I2S MCLK:
  // unused"), so -1 there too — the C3 generates BCLK itself as master.
  i2sMic.setPins(MIC_SCK_PIN, MIC_WS_PIN, -1, MIC_SD_PIN, -1);

  // 32-bit slots, mono. The INMP441 is a 24-bit part that transmits left-justified in a
  // 32-bit slot, and its L/R pin is strapped to GND on this PCB
  // (docs/bias-lighting-setup-documentation.md: "L/R | GND (left channel)"), so only the
  // left slot ever carries data. Asking for stereo would fill half the buffer with silence
  // and halve the effective sample rate.
  micReady = i2sMic.begin(I2S_MODE_STD, MIC_SAMPLE_RATE, I2S_DATA_BIT_WIDTH_32BIT, I2S_SLOT_MODE_MONO);

  // Short timeout so a quiet or wedged I2S peripheral cannot stall the render loop. The
  // strip must keep animating even if the microphone stops entirely — that is the difference
  // between a dead microphone and a dead strip.
  i2sMic.setTimeout(2);
#endif
}

// ── Microphone streaming to the laptop ─────────────────────────────────────
//
// See config.h for why this exists and why it is nearly free. The short version: this is the only
// microphone in the system, and pollAudio() already has the samples in hand.
// `used` is not decoration. Without it the optimiser deleted this array outright — verified twice:
// `nm` showed no symbol named micRing and none above 3,880 bytes, and **doubling MIC_RING_SAMPLES
// changed the reported RAM figure by exactly zero bytes**. Everything around it survived (micHead,
// micTail, micStreaming, pollMicStream, handleOrbitMic), so the build looked entirely healthy while
// the one thing carrying the audio did not exist. That is the worst shape a bug can have on a device
// that is awkward to flash.
static int16_t micRing[MIC_RING_SAMPLES] __attribute__((used));
static volatile uint16_t micHead = 0;   // write index
static volatile uint16_t micTail = 0;   // read index
// `volatile` because this is driven from an HTTP handler and read by the render loop. On a single
// core that is the same thread of control, so it is not a memory-ordering claim — it is a statement
// that the value is not deducible from this translation unit. Without it the optimiser proved
// `micStreaming` was always false and **deleted the entire 16 KB ring buffer**: verified by `nm`,
// which showed no symbol above 3,880 bytes and none named micRing at all. The code compiled, linked,
// and would have done nothing whatsoever on the device.
static volatile bool micStreaming = false;
static WiFiUDP micUdp;
static uint32_t micSeq = 0;
static IPAddress micDest;
static uint16_t micDestPort = 0;
static uint32_t micLastTx = 0;
static uint32_t micSentBytes = 0;
static uint32_t micDroppedSamples = 0;
// Running DC estimate for the streamed path, and the runtime-settable gain. See config.h.
static int32_t micDc = 0;
static uint16_t micStreamGain = MIC_STREAM_GAIN_Q8;

static inline uint16_t micRingUsed() {
  return (uint16_t)((micHead - micTail) & (MIC_RING_SAMPLES - 1));
}

// Push one sample, dropping the OLDEST on overflow.
//
// Dropping the oldest rather than the newest is deliberate: if the network has stalled, the useful
// audio is the most recent — somebody is speaking now. Keeping stale audio and discarding live
// speech is the wrong way round, and the dropped count is reported so a hole is never silent.
static inline void micPush(int16_t s) {
  uint16_t next = (uint16_t)((micHead + 1) & (MIC_RING_SAMPLES - 1));
  if (next == micTail) {
    micTail = (uint16_t)((micTail + 1) & (MIC_RING_SAMPLES - 1));
    micDroppedSamples++;
  }
  micRing[micHead] = s;
  micHead = next;
}

bool micStreamStart(IPAddress dest, uint16_t port) {
  micDest = dest;
  micDestPort = port;
  micStreaming = true;
  // Written separately, not chained: `a = b = 0` on volatile operands is deprecated, and the
  // compiler is right to say so — the value of the inner assignment is what it objects to.
  micTail = 0;
  micHead = 0;         // start clean; stale audio would arrive as a jump
  micDroppedSamples = 0;
  micSentBytes = 0;
  micLastTx = millis();
  return true;
}

void micStreamStop() {
  micStreaming = false;
  micUdp.stop();
  micTail = 0;
  micHead = 0;
}

bool micStreamActive() {
  return micStreaming;
}

uint32_t micStreamSent() {
  return micSentBytes;
}

void micSetStreamGain(uint16_t q8) {
  // Bounded: unity at the bottom, 64x at the top. Above that the 24-bit sample overflows the 32-bit
  // multiply for loud input, and a gain that high would mean the microphone is in the wrong place
  // rather than that it needs more amplification.
  if (q8 < 16) q8 = 16;
  if (q8 > 16384) q8 = 16384;
  micStreamGain = q8;
}

uint16_t micStreamGainNow() { return micStreamGain; }

uint32_t micStreamDropped() {
  return micDroppedSamples;
}

// Reported so "cannot connect" and "connected but cannot write" are distinguishable from the laptop.
// They look identical in `sent_bytes` and need completely different fixes.
// Kept in the status shape even though UDP has no connection: what it now reports is whether the
// socket is open, which is the closest true statement. Renaming the JSON field would break the
// daemon's own diagnostics message for no gain.
bool micStreamConnected() {
  return micStreaming;
}

// Drain the ring to TCP, bounded, once per loop pass.
//
// Bounded twice over: at most MIC_TX_CHUNK_BYTES, and never more than the socket says it can take
// without blocking. The founding rule of this loop is that nothing in it may stall render(), and a
// blocking write on a congested link is exactly how that happens.
void pollMicStream(uint32_t now) {
#if MIC_ENABLED
  if (!micStreaming) return;

  // One datagram per pass at most. At 62.5 frames/s of capture and 32 ms per datagram the loop
  // produces roughly two datagrams' worth per three passes, so one per pass keeps up with margin
  // while bounding the work exactly the way pollRealtime bounds itself to 8 reads.
  if (micRingUsed() < MIC_UDP_SAMPLES) return;

  // Header: a 4-byte big-endian sequence number, and nothing else. No magic and no version — this
  // socket is told where to send by the daemon that opened it, so a stray datagram would have to be
  // aimed deliberately, and a length field would only restate what recvfrom already reports.
  static uint8_t pkt[4 + MIC_UDP_SAMPLES * 2];
  pkt[0] = (uint8_t)(micSeq >> 24);
  pkt[1] = (uint8_t)(micSeq >> 16);
  pkt[2] = (uint8_t)(micSeq >> 8);
  pkt[3] = (uint8_t)(micSeq);

  // Copied out of the ring rather than sent in two pieces: a datagram is all-or-nothing, so the
  // wrap has to be resolved before it goes.
  for (uint16_t i = 0; i < MIC_UDP_SAMPLES; i++) {
    uint16_t idx = (uint16_t)((micTail + i) & (MIC_RING_SAMPLES - 1));
    int16_t v = micRing[idx];
    pkt[4 + i * 2] = (uint8_t)(v & 0xFF);          // little-endian, matching s16le on the laptop
    pkt[5 + i * 2] = (uint8_t)((v >> 8) & 0xFF);
  }

  if (micUdp.beginPacket(micDest, micDestPort) != 1) return;
  micUdp.write(pkt, sizeof(pkt));
  if (micUdp.endPacket() == 1) {
    micTail = (uint16_t)((micTail + MIC_UDP_SAMPLES) & (MIC_RING_SAMPLES - 1));
    micSentBytes += sizeof(pkt);
    micSeq++;
    micLastTx = now;
  }
  // A failed send is not fatal and not counted as sent: the samples stay in the ring and go in the
  // next pass, or age out and show up in dropped_samples. Nothing here can wedge.
#endif
}

// Move an envelope towards a target with asymmetric time constants.
static inline uint8_t envFollow(uint8_t current, uint8_t target) {
  if (target > current) {
    return (uint8_t)(current + (((uint16_t)(target - current) * ENV_ATTACK) >> 8));
  }
  return current;  // decay is handled on the clock, in decayAudio()
}

static void decayAudio(uint32_t now) {
  if ((now - lastDecayMs) < ENV_DECAY_INTERVAL_MS) return;
  lastDecayMs = now;
  uint8_t* envs[] = { &envLevel, &envBass, &envMid, &envTreble };
  for (uint8_t i = 0; i < 4; i++) {
    uint8_t v = *envs[i];
    *envs[i] = (v > 1) ? (uint8_t)(v - (((uint16_t)v * ENV_RELEASE) >> 8) - 1) : 0;
  }
  // Let the AGC forget loud events, or one door slam would flatten the strip's response for
  // the rest of the evening.
  agcPeak = agcPeak - (agcPeak >> 8) + 1;
}

// Called every loop. Non-blocking by construction: if no samples are ready, only the decay
// runs.
void pollAudio(uint32_t now) {
  decayAudio(now);

#if MIC_ENABLED
  if (!micReady) return;

  // Accumulators persist across loop passes: one I2S read is 2 ms of audio and the envelopes are
  // computed per MIC_FRAME_SAMPLES, so a frame is now gathered over several reads rather than demanded
  // in one. See config.h — asking for a whole frame at once is why this microphone delivered nothing.
  static uint32_t sumLevel = 0, sumBass = 0, sumMid = 0, sumTreble = 0;
  static uint16_t gathered = 0;

  static int32_t frame[MIC_READ_SAMPLES];
  for (uint8_t pass = 0; pass < MIC_MAX_READS_PER_LOOP; pass++) {
    size_t got = i2sMic.readBytes((char*)frame, sizeof(frame));
    if (got < sizeof(frame)) break;  // nothing more ready; keep what we have for next pass
    for (uint16_t i = 0; i < MIC_READ_SAMPLES; i++) {
    // >> 16 takes the left-justified 24-bit sample down to roughly 16-bit signed, which is
    // the range the Q12 filter headroom above is calculated for.
      // Two scales from one sample, on purpose. The 24-bit value is what the microphone actually
      // delivered — left-justified in the 32-bit slot, so `>> 8` recovers it intact. `s` is then the
      // 16-bit version the envelope maths and the Q12 filter headroom below are calibrated for, and
      // must not change: the strip's music reactivity is tuned against this scale.
      int32_t s24 = frame[i] >> 8;
      int32_t s = s24 >> 8;

      // The laptop gets the *24-bit* sample, gained and only then truncated — see
      // MIC_STREAM_GAIN_Q8 in config.h. Taking the top 16 bits first threw away the low 8, which for
      // a voice sitting 60 dB below full scale is most of the signal; the daemon's 14x compensation
      // was then amplifying quantisation steps rather than audio.
      if (micStreaming) {
        // DC blocker, before the gain rather than after it: the offset is what would otherwise eat
        // the headroom the gain needs.
        micDc += (s24 - micDc) >> MIC_DC_SHIFT;
        // 64-bit multiply, and it is not caution for its own sake: a full-scale 24-bit sample
        // (8.4e6) times the maximum gain (64x, as Q8 16384) is 1.4e11, which does not fit in int32.
        // It would wrap to a full-scale spike of the *opposite* sign — a click, and to a recogniser a
        // consonant that was never spoken. The input never actually reaches full scale here, which is
        // exactly why this would have sat undetected until the one loud noise that found it.
        int64_t v = ((int64_t)(s24 - micDc) * (int64_t)micStreamGain) >> 16;
        // Clamped, not wrapped, for the same reason.
        if (v > 32767) v = 32767;
        else if (v < -32768) v = -32768;
        micPush((int16_t)v);
      }

    lpBass += ((s - lpBass) * ALPHA_BASS_Q12) >> 12;
    lpMid += ((s - lpMid) * ALPHA_MID_Q12) >> 12;

    // Band-splitting by difference rather than by three separate bandpasses: bass is what got
    // through the low filter, mid is what the wider filter passed and the narrow one did not,
    // treble is what neither passed. Half the arithmetic, same three numbers.
      sumBass += abs(lpBass);
      sumMid += abs(lpMid - lpBass);
      sumTreble += abs(s - lpMid);
      sumLevel += abs(s);
      gathered++;
    }
  }

  // Only fold into the envelopes once a whole frame's worth has been gathered, so the numbers mean
  // exactly what they meant before this restructuring.
  if (gathered < MIC_FRAME_SAMPLES) return;

  uint32_t avg = sumLevel / gathered;
  if (avg > agcPeak) agcPeak = avg;

  // Noise gate. Without it the AGC hunts on the room's noise floor and the strip shimmers in
  // a silent room, which is worse than doing nothing.
  const uint32_t floor = agcPeak / 12 + 4;
  uint32_t denom = (agcPeak > floor) ? (agcPeak - floor) : 1;

  auto scaleBand = [&](uint32_t sum) -> uint8_t {
    uint32_t v = sum / gathered;
    if (v <= floor) return 0;
    uint32_t n = ((v - floor) * 255) / denom;
    return (uint8_t)(n > 255 ? 255 : n);
  };

  envLevel = envFollow(envLevel, scaleBand(sumLevel));
  envBass = envFollow(envBass, scaleBand(sumBass));
  envMid = envFollow(envMid, scaleBand(sumMid));
  envTreble = envFollow(envTreble, scaleBand(sumTreble));

  sumLevel = sumBass = sumMid = sumTreble = 0;
  gathered = 0;
#endif
}

uint8_t audioLevel() {
  return envLevel;
}

void audioBands(uint8_t* bass, uint8_t* mid, uint8_t* treble) {
  *bass = envBass;
  *mid = envMid;
  *treble = envTreble;
}

bool audioAvailable() {
  return micReady;
}
