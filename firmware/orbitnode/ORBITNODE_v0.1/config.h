// ─────────────────────────────────────────────────────────────────────────────
// config.h — pins, counts, and every number that came off real hardware.
//
// Everything here is either **measured** (a citation to docs/ follows it) or **ASSUMED**
// (marked ASSUMPTION, and listed again in README.md so it can be checked at the bench).
// The distinction is kept because docs/GOTCHAS.md §1 records a case where a measured
// finding was overturned by an unrepresentative sample, and the fix was to never let a
// guess sit in the same typeface as a measurement.
// ─────────────────────────────────────────────────────────────────────────────
#pragma once

// ── Identity ────────────────────────────────────────────────────────────────

#define ORBIT_NODE_NAME "Orbit Node"
#define ORBIT_NODE_VERSION "0.1.0"

// Reported through /json/info as `ver`.
//
// It deliberately claims a WLED version as well as its own. The legacy Android app
// (legacy/roomcontrol-android/.../WledApi.kt) and the GNOME extension both parse this
// field, and the daemon's WLED driver reads /json/state and /json/info. Announcing a
// plausible WLED version keeps every one of those clients working unmodified, which is
// the whole point of this firmware being a drop-in. `brand` and `orbit` carry the truth
// for anything that wants to know what it is really talking to.
#define WLED_COMPAT_VERSION "0.16.0-orbit"

// ── mDNS name: why this is "wled" and not "orbitnode" ───────────────────────
//
// daemon/src/integration/wled.rs defaults its host to `wled.local` and only overrides it
// from $ORBIT_WLED:
//
//     let host = std::env::var("ORBIT_WLED").unwrap_or_else(|_| "wled.local".to_string());
//
// and its own test asserts that default ("the default host is a name not a dhcp address").
// So keeping the mDNS hostname as `wled` means this firmware needs **zero** changes in the
// daemon, the GNOME extension, or the Android app to take over the strip. Renaming the host
// would be a cosmetic win paid for with a coordinated change across three codebases.
//
// The node still announces what it actually is, via a `_orbit-node._tcp` service record
// (see setupNetwork()), so future discovery does not depend on the misleading hostname.
#define MDNS_HOSTNAME "wled"

// ── Wi-Fi ───────────────────────────────────────────────────────────────────
//
// Hardcoded, following firmware/nodemcu/NODEMCU_v1.5/NODEMCU_v1.5.ino which does the same
// at its line 76. Not an endorsement — it is the convention already in the tree, and
// diverging would mean this node is provisioned differently from the other one.
//
// The IP is not set here on purpose: 192.168.1.30 is a DHCP reservation on the router
// (docs/bias-lighting-setup-documentation.md, "Network"), keyed to this board's MAC. A
// static IP in firmware would be a second source of truth for the same fact.
// WIFI_SSID comes from secrets.h (gitignored) — see secrets.h.example
// WIFI_PASSWORD comes from secrets.h (gitignored) — see secrets.h.example

// Reconnect backoff. The strip must never wait on the radio — see the module note in the
// main sketch about why the render loop is independent of Wi-Fi state.
#define WIFI_RETRY_MS 15000UL

// ── OTA ─────────────────────────────────────────────────────────────────────
//
// ArduinoOTA. docs/archive/TASKS.md T-U2 records that the NodeMCU v1.5 firmware was delivered
// entirely over OTA, and that this is now expected of firmware changes here.
//
// **One password, shared with the NodeMCU, deliberately** — two different passwords on two boards
// on the same bench is how one of them ends up unflashable. That reasoning is kept.
//
// What changed on 2026-09-26 is the value. It was the literal "admin" on both boards, so anyone on
// the Wi-Fi could reflash the room's LED controller — or the relay board next to it, which switches
// mains. It is now 24 random alphanumerics in secrets.h, gitignored, identical on both boards.
// Nothing in the daemon, the app or the hub OTAs these boards, so only manual flashing uses it.
#define OTA_HOSTNAME MDNS_HOSTNAME
// The OTA password lives in secrets.h, which is gitignored. It was the literal "admin" here until
// 2026-09-26, which let anyone on the LAN reflash the room's LED controller. A build without
// secrets.h fails loudly rather than falling back to a default, because a silent fallback to a
// known password is exactly the hole this closed.
#if __has_include("secrets.h")
#include "secrets.h"
#else
#error "secrets.h is missing: copy secrets.h.example to secrets.h and set OTA_PASSWORD"
#endif

// ── LED strip ───────────────────────────────────────────────────────────────
//
// All four measured, from docs/bias-lighting-setup-documentation.md:
//   99 LEDs, WS2812B 60/m, four-sided loop behind a 24" monitor
//   colour order GRB — "verified — red displays as red"
//   data on GPIO 3, through a 74HCT125 level shifter and a 330R series resistor
#define LED_COUNT 99
#define LED_PIN 3
#define LED_COLOR_ORDER GRB

// Power limit. 99 x 55 mA = 5445 mA, which is more than the 5 V 5 A supply can give, and
// the WLED install this replaces was configured with exactly these two numbers (mA/LED 55,
// "Maximum PSU current: 4500 mA", limiter ON). FastLED's limiter is given the same budget
// so a full-white frame cannot brown out the rail — and a brownout here does not just dim
// the strip, it resets the C3 that is also holding the Wi-Fi link.
#define LED_MILLIAMPS_BUDGET 4500
#define LED_VOLTS 5

// Default brightness at first boot. Middling on purpose: the strip faces a wall as a
// wall-wash, so full brightness is rarely wanted, and a dark strip after a reflash looks
// like a failed flash.
#define DEFAULT_BRIGHTNESS 128

// Target render rate. WS2812B at 99 LEDs costs ~3 ms to clock out, so 60 fps is affordable;
// the cap exists to leave the single core time for HTTP, UDP, mDNS and I2S rather than to
// protect the strip. docs/PROJECT_PLAN.md §9a.1 is explicit that this core is the tightest
// budget in the project.
#define RENDER_INTERVAL_MS 16

// ── Realtime (the daemon's ambient path) ────────────────────────────────────
//
// Port 21324 and the DRGB framing are fixed by what daemon/src/integration/wled.rs already
// sends. Not a choice this firmware gets to make — see realtime.h.
#define REALTIME_PORT 21324

// Grace added on top of the hold time the packet itself asks for.
//
// This is the one place the firmware deliberately does *more* than WLED, and it is because
// of a measurement. docs/GOTCHAS.md records the daemon's ambient source as bursty: "median
// inter-chunk gap 0 ms, maximum gap 2002 ms", and an output rate of "10/s idle and 12-21/s
// while playing" against a nominal 25. The daemon asks for a 2-second hold (HOLD_SECS = 2
// in wled.rs). A 2002 ms gap against a 2000 ms hold means the strip flicks back to its
// local effect and then back to ambient, for one frame, at random — which reads as a
// hardware fault rather than as a dropped frame.
//
// 400 ms covers the measured worst case with margin, and is far shorter than any gap that
// would mean the daemon has actually gone away.
#define REALTIME_GRACE_MS 400UL

// ── Microphone (INMP441, I2S) ───────────────────────────────────────────────
//
// Measured pinout from docs/bias-lighting-setup-documentation.md and confirmed again in
// docs/archive/TASKS.md ("the mic and rotary encoder already exist on the PCB (INMP441 on
// GPIO 4/5/6, encoder on GPIO 0/1/7)"). L/R is strapped to GND, so the mic drives the
// left slot only — hence mono capture below.
#define MIC_ENABLED 1
#define MIC_SCK_PIN 4
#define MIC_WS_PIN 5
#define MIC_SD_PIN 6

// 16 kHz is plenty: the top band this firmware cares about is a few kHz, and every extra
// sample is time taken from the same core that renders the strip.
#define MIC_SAMPLE_RATE 16000
#define MIC_FRAME_SAMPLES 256

// How many samples one I2S read asks for, and how many reads a single loop pass may do.
//
// **This is the fix for a microphone that had never delivered a single sample.** The old code asked
// `readBytes` for a whole 256-sample frame — 1024 bytes, 16 ms of audio at 16 kHz — with the 2 ms
// timeout below. The Arduino I2S wrapper *discards* a short read while still consuming the bytes it
// dequeued from DMA (ESP_I2S.cpp: `I2S_ERROR_CHECK_RETURN(..., 0)` and `*bytes_read = 0` on error).
// So whenever this loop ran faster than 16 ms — which it always does, it is driving 99 LEDs at 60 fps
// — every read found a partial buffer, returned zero, and threw those samples away. Measured on the
// device before this change: `level` 0, `dropped_samples` 0, `sent_bytes` 0, permanently, in a room
// with somebody talking in it.
//
// 32 samples is 2 ms of audio, which the 2 ms timeout can actually satisfy.
//
// **Eight reads per pass was not enough, and the arithmetic above was the error.** "Drains up to
// 16 ms — comfortably ahead of production" assumed a loop faster than 62.5 Hz. The measured loop
// rate with 99 LEDs and an effect running is **58 fps**, so eight reads take 8 x 32 x 58 = 14,848
// samples/s off the peripheral while the microphone produces 16,000. The missing 7.2% never
// reaches the ring at all.
//
// Measured on the hub, 2026-09-19, before this change: a 20.0 s capture delivered **18.6 s** of
// audio — 6.9% short, against a predicted 7.2% — with `dropped_samples: 0` and zero datagrams lost
// in flight. Nothing overflowed and nothing was dropped by the network; the samples were simply
// never read. It does not present as a gap, it presents as audio silently compressed in time, which
// clips the ends of words while every counter reads healthy.
//
// Twelve reads gives 12 x 32 x 58 = 22,272 samples/s, about 39% of headroom at the current loop
// rate and still ahead at 45 fps. The extra reads cost nothing when the peripheral is empty: each
// returns short immediately and the loop breaks out.
#define MIC_READ_SAMPLES 32
#define MIC_MAX_READS_PER_LOOP 12

// ── Streaming the microphone to the laptop ──────────────────────────────────
//
// This laptop has no working microphone — measured 2026-08-30: the codec declares a
// [Fixed] Mic at Int Top pin, but it delivers bit-exact zeros at every ALSA and
// PipeWire setting, with capture enabled and boost raised. So the INMP441 here is the
// only microphone in the whole system, and the wake word on the laptop has nothing to
// listen to until these samples reach it.
//
// The samples are ALREADY read every pollAudio() and thrown away after the envelopes are
// computed. Streaming therefore adds no second I2S reader and no extra DMA pressure — it
// keeps what is already in hand. That is what makes this cheap enough to do on this core.
//
// Ring size: 8192 samples of int16 is 16 KB and holds 512 ms. Big enough to ride out a TCP
// stall without a hole in the audio, small enough against the ~278 KB free at link time.
// A hole matters more here than latency does: openWakeWord builds features across frames,
// so a gap is not a glitch, it is a missed wake word.
#define MIC_RING_SAMPLES 8192

// Most bytes handed to TCP in one loop pass. At 62.5 frames/s the stream produces about
// 512 B per frame, so 1024 keeps up with room to catch up after a stall while staying far
// below anything that would visibly delay render().
#define MIC_TX_CHUNK_BYTES 1024

// Samples per datagram. 512 is 32 ms of audio and 1028 bytes on the wire including the header —
// comfortably inside a 1472-byte payload, so it is never fragmented.
//
// **UDP, not TCP, and the reversal is worth recording.** The first implementation used TCP because
// docs/GOTCHAS.md recorded 16.7% packet loss to this device; that measurement turned out to be
// against 192.168.1.105, which is not the strip (the strip is .112, and measures 0% loss over 20
// pings with the pixel stream running). More decisively, TCP did not work: `WiFiClient::write`
// returned 0 on every pass after the first, so exactly 896 bytes were ever delivered before the
// stall timeout closed the socket. UDP on this core never blocks and cannot half-open.
//
// The tradeoff is honest rather than free: a lost datagram is a 32 ms hole in the audio. That is a
// glitch openWakeWord can absorb, where a dead socket is total failure — and the sequence number
// below means a hole is *reported* instead of being mistaken for the wake word not being said.
#define MIC_UDP_SAMPLES 512

// ── Gain for the streamed audio, and why it exists ──────────────────────────
//
// **The INMP441 has no gain pin.** Its sensitivity is fixed at -26 dBFS for 94 dB SPL, so a voice
// three metres away arrives around -60 to -70 dBFS — a fraction of a percent of full scale. Measured
// on the real node: peak 3.5% of full scale, speech band 1.7%, and the daemon compensating with a
// 14-17x software gain. Nothing clipped; the converter's range was simply going unused.
//
// That is fixable here and only here, because of *where* the truncation happens. The microphone
// delivers **24 bits** left-justified in a 32-bit slot, and `pollAudio` took the top 16 with `>> 16` —
// throwing away the low 8 bits. For a signal sitting 60 dB below full scale that is most of the
// signal: about 6 of the 16 bits carried anything, and the daemon's 14x then amplified the
// quantisation steps along with the voice. That is what "mostly filled with disturbance" sounds like.
//
// Applying the gain *before* the truncation instead uses bits the microphone already captured. Same
// final loudness, roughly three more bits of real resolution underneath it.
//
// Q8 fixed point: 256 is unity, so 2048 is 8x. Deliberately not the full 14x — the daemon's
// normaliser is better placed to make the last adjustment, since it can see the whole utterance, and
// leaving headroom means a sudden loud noise clips in neither place. Settable at runtime via
// `POST /api/mic?gain=N` so it can be tuned against real speech without a reflash.
// 2x, and this number was found the hard way rather than reasoned about. Measured on the real node:
//
//   8x, room with music   peak 83%   0 clipped   (no margin left)
//   4x, room with music   peak 38%   0 clipped
//   4x, music played *loudly through the laptop speakers*   peak 100%, **714 samples clipped**
//   2x, same loud playback   peak 67%   0 clipped
//
// The third line is the one that matters. Ambient room noise is not the worst case — the laptop's own
// speakers are, and that is a completely normal condition here: the user's actual complaint was that
// with music playing it could not hear them. Clipping is the single microphone fault that no later
// processing can undo, and at 2x the daemon's own compensation is still 1.0x, so the quieter setting
// costs nothing at all.
#define MIC_STREAM_GAIN_Q8 512

// How fast the DC blocker forgets. The INMP441 has a standing DC offset, and a DC offset costs
// headroom for nothing: it shifts the whole waveform towards one rail so the gain above clips earlier
// than the audio warrants. `>> 10` at 16 kHz is a high-pass at about 2.5 Hz — far below anything in
// speech, so it removes the offset and nothing else.
#define MIC_DC_SHIFT 10

// ── Rotary encoder + button ─────────────────────────────────────────────────
//
// GPIO 0/1/7, measured. docs/archive/TASKS.md: "WLED uses only the encoder's *button*; the rotation
// is wired and unused." So the rotation is new capability this firmware unlocks with no
// soldering, which is why it is in v0.1 rather than deferred.
#define ENCODER_A_PIN 0
#define ENCODER_B_PIN 1
#define BUTTON_PIN 7

// ASSUMPTION — the encoder's common pin and the button's other side go to GND, so both are
// active-low and need the internal pull-ups. This is the ordinary wiring for a bare
// EC11-style module and it is what the docs' "Rotary encoder switch (button) | GPIO 7" row
// implies, but no doc states the common pin explicitly and no schematic is in the tree.
// If the encoder does nothing at the bench, this is the first thing to check: see
// ENCODER_ACTIVE_LOW in ui.h.
#define ENCODER_ACTIVE_LOW 1

// ASSUMPTION — detents per quadrature cycle. EC11-class encoders almost always give four
// state transitions per audible click, so the decoder divides by four to make one click
// equal one step. If a click moves brightness by four steps instead of one, this is why.
#define ENCODER_STEPS_PER_DETENT 4

// How much one detent moves master brightness. 8 gives ~32 clicks end to end, which is a
// comfortable sweep without being twitchy.
#define ENCODER_BRIGHTNESS_STEP 8

// Long-press threshold. Matches the WLED behaviour the user already has in their fingers
// ("Single press → on/off, Long press → cycles colour / brightness").
#define BUTTON_LONG_PRESS_MS 700UL
#define BUTTON_DEBOUNCE_MS 25UL

// ── The face: a 0.96" SSD1306 on I2C ────────────────────────────────────────
//
// Eyes are on screen at all times; Orbit's replies scroll once along the bottom band while the eyes
// look down at them. Costs measured against the stock `default` partition, which it overflows — this
// build REQUIRES:
//
//   esp32:esp32:esp32c3:PartitionScheme=min_spiffs     (1.9 MB app, OTA kept)
//
// which cannot be applied over the air. Set FACE_ENABLED 0 to build for the old partition.
#define FACE_ENABLED 1

// **GPIO 8 and 9 — the pins the board silkscreens SDA and SCL.**
//
// Measured: with the internal pull-ups off, 8 and 9 idle HIGH while 2 and 10 sit LOW. Only the
// display module's own pull-ups can do that, so the panel is wired there and powered.
//
// This was arrived at the long way. The firmware leaves 2, 8 and 10 free (0/1/7 encoder, 3 LED data,
// 4/5/6 I2S mic, 9 the download strap), so 8/10 was chosen, then 2/10 after GPIO 8's onboard LED was
// blamed for a bus that died under traffic. Both were wrong: the core's `makergo_c3_supermini`
// variant defines SDA=8, SCL=9, and those are the labels on the board. "Free according to the
// firmware" is not the same question as "where does this board put I2C".
//
// GPIO 9 is a strapping pin, but only its level at reset matters, and the module's pull-ups hold it
// high — which is the level normal boot requires anyway.
#define FACE_SDA_PIN 8
#define FACE_SCL_PIN 9
#define FACE_I2C_ADDR 0x3C          // 0x3D on some modules; the panel is silent on the wrong one

#define FACE_W 128
#define FACE_H 64

// 20 fps idle, 5 while the strip is driven from the network. One frame is 1024 bytes over I2C at
// 400 kHz — about 25 ms of blocking transfer — and the pixel stream is what would visibly suffer.
#define FACE_FPS_IDLE 20
#define FACE_FPS_BUSY 5

// ── Eye geometry ────────────────────────────────────────────────────────────
// Sized so that a full-height eye plus the text band still leaves the eyes clear of it: the eyes are
// centred at 26 with a half-height of 17, reaching y=43, and the band starts at 52.
#define FACE_EYE_W 34
#define FACE_EYE_H 34
#define FACE_EYE_R 8               // corner radius; large enough to read as round, not as a box
#define FACE_EYE_CY 26
#define FACE_EYE_L_CX 38
#define FACE_EYE_R_CX 90

// How far the gaze travels. Y is deliberately larger than X because looking *down* at the text is
// the gesture that has to be legible from across a room.
#define FACE_GAZE_X 7
#define FACE_GAZE_Y 9

// Alert: how much the eyes grow while listening. Both, so it reads as "wide-eyed" rather than
// "squinting" or "surprised".
#define FACE_ALERT_W 4
#define FACE_ALERT_H 6

// Easing divisor. Every animated value moves (target-current)/N per frame, so larger is slower and
// smoother. 4 at 20 fps settles in about a fifth of a second — quick enough to feel responsive,
// slow enough that nothing snaps.
#define FACE_EASE_DIV 4

#define FACE_BLINK_MS 90
#define FACE_BLINK_EVERY_MS 3200
#define FACE_BLINK_JITTER_MS 2600   // jittered so blinking never falls into a mechanical rhythm
#define FACE_GLANCE_EVERY_MS 2600
#define FACE_GLANCE_JITTER_MS 2600

// ── The reply band ──────────────────────────────────────────────────────────
// 12 px at the bottom: an 8 px glyph with a little air. Scrolls right to left, once, then stops —
// it is a record of what was just said, not a ticker, and perpetual motion in the corner of the eye
// is an irritant.
#define FACE_TEXT_BAND 12
#define FACE_GLYPH_W 6              // default GFX font advance at size 1
#define FACE_SCROLL_PX 2            // per frame: 40 px/s at 20 fps, comfortably readable
#define FACE_TEXT_MAX 240

// Sleepy. Two independent triggers — the clock, and nothing having happened for a while.
#define FACE_SLEEPY_FROM_HOUR 23
#define FACE_SLEEPY_TO_HOUR 7
#define FACE_SLEEP_AFTER_MS 600000UL   // 10 minutes of nothing
#define FACE_TZ "IST-5:30"             // Asia/Kolkata, POSIX form: no DST, so no rules needed
