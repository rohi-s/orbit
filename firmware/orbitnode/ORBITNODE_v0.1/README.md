# Orbit Node v0.1 — ESP32-C3 LED firmware

Replaces WLED 16.0.1 on the bias-lighting strip behind the monitor. Phase 7 step 1 of
`docs/PROJECT_PLAN.md`.

**Status: **FLASHED AND RUNNING** since 2026-08-22 (was: compiles, never run on hardware).** Everything below marked ASSUMPTION was not in the
docs and could not be measured from here. Nothing in this directory has been flashed.

---

## What it has to be compatible with, and why

This firmware was written against existing callers rather than against a specification, because
the specification is the callers. Three of them, none modified:

| Caller | Speaks | Needs |
|---|---|---|
| `daemon/src/integration/wled.rs` | UDP 21324, DRGB | `/json/state` → `seg[0].stop`, `live`, `bri`, `on`; `/json/info` → `live`, `lm`, `lip` |
| `daemon/src/integration/light.rs` | `GET /win&FX={id}` | WLED effect **ids**, not names |
| `legacy/roomcontrol-android/…/WledApi.kt` | `/json/state` GET+POST, `/json/info`, `/json/eff`, `/json/pal` | partial-merge POST, `lor`, device-supplied effect/palette name lists |

### The exact wire format implemented

From `daemon/src/integration/wled.rs`, which is already running against the real strip:

```
UDP → port 21324
  byte 0    : 2      protocol = DRGB
  byte 1    : 2      hold seconds (HOLD_SECS in wled.rs)
  byte 2..  : r,g,b  per LED, strip order, from pixel 0
```

99 LEDs → 299 bytes → one datagram. The daemon's own test pins it down:

```rust
assert_eq!(buf, vec![2, HOLD_SECS, 1, 2, 3, 4, 5, 6]);
assert_eq!(2 + 99 * 3, 299);
```

**Stereo needs nothing special.** `set_halves()` in `wled.rs` builds an ordinary DRGB frame with
indices 45-98 the left channel's colour and 0-44 the right's. Those groups are the *screen's* two
sides, not the index range's: the strip enters the frame at the bottom right, so the sides are 45
and 54 pixels and the split is nowhere near index 49. `docs/LED_STRIP_LAYOUT.md` has the count.
The split is in the pixel data, so this firmware receives it by receiving DRGB, and it does not
need to agree with any of the above because it never computes the split.

WARLS (1), DRGBW (3) and DNRGB (4) are also implemented. Orbit does not send them; HyperHDR and
the WLED phone app do, and `PROJECT_PLAN.md` Phase 7 step 5 keeps HyperHDR in place until the
node surpasses it.

### Every response carries a Content-Length

`daemon/src/integration/http.rs` is a hand-rolled client and says what it does not implement:
"No chunked request bodies, no keep-alive, no HTTP/2." Its body reader understands
`Content-Length` or read-to-EOF and nothing else. So no handler here streams with
`CONTENT_LENGTH_UNKNOWN` — `/json` was originally written that way and was changed, because a
chunked reply reaches that client with hex chunk-size lines interleaved into the JSON and fails
to parse for a reason invisible from either end. Worth knowing before adding an endpoint.

### One deliberate deviation from WLED

The hold time from the packet gets **+400 ms** (`REALTIME_GRACE_MS`). `docs/GOTCHAS.md` measured
the daemon's ambient output as bursty — "maximum gap **2002 ms**", at "10/s idle and 12-21/s
while playing" against a nominal 25 — while the daemon asks for a 2000 ms hold. A 2002 ms gap
against a 2000 ms hold drops the strip back to its local effect for one frame at random, which
reads as a hardware fault. The grace covers the measured worst case.

---

## Pins

All measured, from `docs/bias-lighting-setup-documentation.md` and confirmed in `docs/archive/TASKS.md`
("the mic and rotary encoder already exist on the PCB").

| Function | GPIO | Source |
|---|---|---|
| LED data → 74HCT125 → 330 Ω → strip DIN | **3** | measured |
| INMP441 SCK | **4** | measured |
| INMP441 WS | **5** | measured |
| INMP441 SD | **6** | measured |
| Encoder button | **7** | measured |
| Encoder A / B | **0 / 1** | measured — wired, unused by WLED |

**Checked against the ESP32-C3 strapping pins:** the C3's strapping pins are GPIO 2, 8 and 9,
and GPIO 18/19 are USB D−/D+. None of the six above collide with any of them, so this pinout
needs no boot-time workarounds. Worth stating because `PROJECT_PLAN.md` §9a.1 asked for exactly
this check: "Verify peripheral/pin availability on the Super Mini before committing to the
pinout — RMT + I2S + encoder interrupts on a C3 is close to the limit."

Peripheral budget: LEDs use RMT, the mic uses I2S0, the encoder uses two GPIO interrupts. No
contention — RMT and I2S are separate peripherals on the C3.

### Other measured hardware facts honoured

- 99 LEDs, WS2812B, **GRB** ("verified — red displays as red")
- 55 mA/LED, **4500 mA** ceiling on a 5 V 5 A supply → `FastLED.setMaxPowerInVoltsAndMilliamps`
- data line goes through a 74HCT125 level shifter, so 3.3 V drive is fine
- 192.168.1.30 is a **DHCP reservation**, so no static IP is set in firmware

---

## Assumptions — the things to check at the bench

Flagged because the docs did not say. Roughly in order of how likely they are to be wrong.

1. **ASSUMPTION — the encoder and button are active-low with the common pin to GND.**
   `ENCODER_ACTIVE_LOW` in `config.h`. Ordinary for an EC11-style module, and implied by the
   docs' pin table, but there is no schematic in the tree. *Symptom if wrong:* the knob does
   nothing, or moves brightness in bursts of noise. *Fix:* flip `ENCODER_ACTIVE_LOW` to 0.

2. **ASSUMPTION — four quadrature transitions per detent.**
   `ENCODER_STEPS_PER_DETENT`. Near-universal for EC11. *Symptom if wrong:* one click moves
   brightness by 4 steps (set it to 1) or takes 4 clicks to move once (set it to 2).

3. **ASSUMPTION — microphone gain.** No signal level for this mic in this enclosure is recorded
   anywhere, so `audio.h` uses an AGC rather than a gain constant: the loudest thing heard in
   the last few seconds becomes full scale. This should adapt on its own, but the noise gate
   (`agcPeak / 12 + 4`) is a guess. *Symptom if wrong:* room-audio effects shimmer in a silent
   room (raise the divisor) or barely move (lower it).

4. **ASSUMPTION — the INMP441 transmits 24-bit left-justified in a 32-bit slot, left channel
   only.** The 32-bit slot is from the part's datasheet; "left channel only" is from the docs
   ("L/R | GND"). `audio.h` takes `raw >> 16`. *Symptom if wrong:* level reads as zero, or as
   permanently full scale.

5. **ASSUMPTION — board options.** `esp32:esp32:esp32c3` with `CDCOnBoot=cdc,FlashSize=4M`.
   There is no Super Mini entry in the core's board list, and no doc records the flash size.
   4 MB is what an ESP32-C3-MINI-1 normally carries. *Symptom if wrong:* the image will not fit,
   which shows up at flash time, not at compile time.

6. **ASSUMPTION — the strip's electrical start point is pixel 0 of the data stream** and the
   daemon's "left half" therefore corresponds to the physical left of the monitor. The docs say
   LED 0 sits "on the bottom edge, ~12 LEDs from the bottom-right corner", which means the first
   50 pixels wrap from bottom-right, along the bottom, and up the left side. **So the stereo
   halves may well not line up with the monitor's left and right.** This firmware cannot fix
   that — the split is computed in `wled.rs` — but it is the thing most likely to look wrong on
   first run. If it does, the fix is a rotation offset, and it belongs on the daemon side.

7. **Not an assumption but worth stating: the mDNS hostname is deliberately still `wled`.**
   `wled.rs` defaults to `wled.local` and its unit test asserts that default. Renaming the host
   would be a cosmetic win paid for with a coordinated change across the daemon, the extension
   and the phone app. The node advertises `_orbit-node._tcp` with a version TXT record so
   discovery does not have to rely on the misleading name.

---

## Build

```sh
./build.sh              # compile
./build.sh --ota        # compile, then push to wled.local:3232
```

Current build, `arduino-cli 1.5.1` + `esp32:esp32@3.3.11` + `FastLED@3.10.5`, zero warnings:

```
==> compiling for esp32:esp32:esp32c3
Sketch uses 1269946 bytes (62%) of program storage space. Maximum is 2031616 bytes.
Global variables use 49476 bytes (15%) of dynamic memory, leaving 278204 bytes for local variables. Maximum is 327680 bytes.
```

### The partition scheme is load-bearing

Built against the core's `default` scheme the first time, the image came out at **1,277,576
bytes — 97% of the 1.2 MB app partition**. That is not a number to tidy up later: at 97% the
next feature does not fit, and an OTA update needs a *second* app partition of the same size to
receive the image into.

`build.sh` therefore pins `PartitionScheme=no_fs` — "No FS 4MB (2MB APP x2)" — which gives two
2,031,616-byte app slots and drops the SPIFFS partition this firmware never uses. State lives
in NVS, which `no_fs` still provides. Same image, 62%.

**This one has to be right on the single USB flash.** The partition table lives in flash outside
the app slots, so a partition-scheme change cannot itself be delivered over the air.

Toolchain, installed user-local (no root needed):

```sh
arduino-cli config add board_manager.additional_urls \
  https://espressif.github.io/arduino-esp32/package_esp32_index.json
arduino-cli core update-index
arduino-cli core install esp32:esp32@3.3.11
arduino-cli lib install FastLED        # 3.10.5
# ArduinoJson 7.4.3 was already installed for the ESP8266 firmware
```

`arduino-cli`, not PlatformIO or ESP-IDF: `firmware/nodemcu/NODEMCU_v1.4/build/` contains an
`esp8266.esp8266.nodemcuv2` directory, which is an arduino-cli FQBN build path, and there is no
`platformio.ini` or `CMakeLists.txt` anywhere under `firmware/`.

### OTA

ArduinoOTA on port 3232, hostname `wled`, password `admin` — the same password as the ESP8266's
`setupOTA()`, deliberately, because two different passwords on two boards on one bench is how one
of them ends up unflashable.

`docs/archive/TASKS.md` records that NodeMCU v1.5 was delivered entirely over OTA, so this is the
expected delivery path. **The first flash of this firmware must be over USB** — WLED's own OTA
will not accept a non-WLED image. Everything after that is `./build.sh --ota`.

During an update the strip goes dark and draws a dim blue progress bar. That is not decoration:
flash writes draw current, a full-white frame is already near the supply's limit, and a brownout
mid-erase is the one failure here that genuinely bricks the board rather than merely annoying
its owner.

---

## Files

| File | What |
|---|---|
| `ORBITNODE_v0.1.ino` | setup/loop, Wi-Fi, mDNS, OTA, render tick. Read its header first — it explains the cooperative loop that is the actual fix for the starvation problem. |
| `config.h` | every pin and constant, each marked measured or ASSUMPTION |
| `state.h` | local intent vs realtime stream, and the rule for which wins |
| `realtime.h` | UDP 21324, WARLS/DRGB/DRGBW/DNRGB |
| `effects.h` | standalone effects at WLED-compatible ids |
| `audio.h` | INMP441 I2S, three bands by filter cascade |
| `ui.h` | encoder + button |
| `api.h` | the WLED-compatible HTTP API |
| `webpage.h` | built-in control page |
| `persist.h` | state across a power cut, debounced |
| `build.sh` | compile / OTA |

---

## What still needs hands at home

In the order that de-risks fastest.

1. **USB-flash it once.** `arduino-cli upload -p /dev/ttyACM0 --fqbn esp32:esp32:esp32c3 …`, or
   the Arduino IDE. WLED cannot OTA a foreign image, so this first step is physical.
   *Keep the WLED binary somewhere first* — reverting is otherwise also a USB job.
2. **Confirm the strip lights at all, and that red is red.** GRB is documented as verified, but
   it is verified for WLED's configuration, not for this one.
3. **Check the LED count end to end.** `curl http://wled.local/json/state | jq .seg[0].stop`
   should say 99, and `orbitctl light selftest` should report 99 rather than falling back to
   `DEFAULT_LEDS`.
4. **Run the daemon's own self-test**, which is the real compatibility check and already exists:
   `Wled::self_test()` paints red, green, blue and then reads `/json/info` back for
   `live`, `lm`, `lip`. A PASS naming `lm=UDP` means the whole realtime path works.
5. **`orbitctl ambient on` with music playing.** Watch for the stereo split landing where you
   expect it — see assumption 6, which is the one I would bet on being wrong.
6. **Turn the knob.** This has never worked before, so there is no prior behaviour to compare
   against; assumptions 1 and 2 are both about this.
7. **Try the mic:** long-press to nothing, then hold the button and turn to reach
   `Orbit Room Level` / `Orbit Room Bands`. Or `curl 'http://wled.local/win&FX=100'`.
8. **Pull the power mid-effect** and confirm the colour comes back (`persist.h`).
9. **Then OTA a trivial change**, to prove the update path before it is needed in anger.

### Regression checks that already exist and should be run

- `orbitctl light status` — `backend` must read `wled-direct`, `leds` 99
- `orbitctl light effect rainbow` — exercises `/win&FX=9`, the `&`-not-`?` path
- the phone app's WLED screen — exercises `/json/eff`, `/json/pal` and the partial-merge POST
- the GNOME extension's light controls — exercises `POST /json/state` and the `lor` toggle

---

## Deliberately not done

- **No daemon-side changes.** None are needed: this firmware was written to fit `wled.rs` as it
  is. Ambient, `light status`, effects and the self-test should all work unmodified.
- **No native Orbit protocol yet.** `docs/PROTOCOL.md` defines only the phone↔laptop wire, and
  inventing a node protocol that nothing speaks would have meant shipping a strip that works
  with less than it does today. The mDNS `_orbit-node._tcp` record is the hook for when there is
  one.
- **No multi-segment support.** This strip is one continuous four-sided loop, so segments could
  not be tested here, and an untestable feature is a broken feature that does not know it.
- **No wake word, no on-node FFT.** `PROJECT_PLAN.md` Phase 8, and §9a.1's warning about this
  core's budget. `audio.h` explains why three filters beat a 256-point FFT for driving three
  colour channels.
- **No screen-region-aware ambient.** Phase 7 step 2, and it is daemon-side work — the node just
  receives pixels.
