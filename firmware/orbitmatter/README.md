# Orbit Node, with Matter

The ESP32-C3 node, ported from Arduino to ESP-IDF so it can run Espressif's Matter stack alongside
what it already does. The point is voice control of the room that does not depend on Orbit, the
laptop being awake, or the microphone across the room: a Matter device is understood natively by
Google Home, Apple Home and Alexa, commissioned by QR code, and works on the LAN with no cloud.

## Why this is a port and not a second board

The first estimate said Matter could not fit, and that was wrong — arithmetic, not measurement. It
added Orbit's 1244 KB to Matter's 1442 KB, but **both figures already contain the same ~1 MB of
platform**: Wi-Fi, TLS, mDNS, the HAL. Measured directly by compiling a bare sketch with the same
platform pieces:

| | flash | RAM |
|---|---|---|
| Platform base alone (WiFi + WebServer + mDNS + OTA) | 1033 KB | 41 KB |
| Orbit's node firmware | 1244 KB | 66 KB |
| **Orbit's own application code** | **211 KB** | **23 KB** |
| esp-matter light example — *see the correction below* | ~~1442 KB~~ | 190 KB |
| Available | 1984 KB | 320 KB |

### Corrected 2026-09-08, by building it rather than citing it

**The 1442 KB figure was not an image size.** It comes from `docs/en/optimizations.rst` ("Used Flash
1,476,960" for esp32c3) and is a *code + rodata* metric. DRAM `.text` also lives in flash, so the
flashed image is larger by ~108 KiB. Any budget built on that number understates itself.

Built unmodified for esp32c3 and measured on disk:

| | image | % of a 1920 KiB slot |
|---|---|---|
| esp-matter `light`, stock | **1600.2 KiB** (1,638,640 B) | 83.3 % |
| esp-matter `light`, lean flags | **1480.1 KiB** (1,515,648 B) | 77.1 % |

Lean = esp-matter's own documented levers: `ENABLE_CHIP_SHELL=n`, `LIBC_NEWLIB_NANO_FORMAT=y`,
`COMPILER_OPTIMIZATION_SIZE=y`, assertions off. 120 KiB of flash and 11.6 KiB of DRAM bought back —
worth taking, since the stock example ships `-Og` rather than `-Os` and `libesp_stdio.a` alone is 154 KB
of printf tables.

Add Orbit's own 211 KB plus `esp_http_server`: **~1851 KiB stock (96 %)**, **~1731 KiB lean (90 %)**.
So it fits, but **the lean flags are not optional** — that is the difference between 70 KiB of headroom
and 190 KiB.

### Dual OTA fits. The stock table already is one.

The earlier worry was unfounded. `examples/light/partitions.csv` is already a two-slot 4 MB layout, and
both slots are `0x1E0000`:

```
bootloader 0x0 | table 0xC000 | esp_secure_cert 0xD000 8K | nvs 0x10000 48K | nvs_keys 4K
otadata 8K | phy_init 4K | ota_0 0x20000 1920K | ota_1 0x200000 1920K | fctry 0x3E0000 24K
```

**1920 KiB is the hard ceiling** for dual OTA on 4 MB: trimming `esp_secure_cert`, `nvs_keys` and `nvs`
frees only 40 KiB, below the 64 KiB alignment step. Two tables were validated with IDF's own
`gen_esp32part.py`:

* **A (recommended)** — stock plus `coredump 64K` and an `orbit 32K` NVS in the unused 104 KiB tail.
  Keeps the coredump partition the node has today and gives Orbit its own NVS rather than sharing
  Matter's KVS.
* **B (only if 1920 KiB is exceeded)** — table back at `0x8000`, slots at `0x1F0000` = **1984 KiB**, at
  the node's existing app offsets. Costs `esp_secure_cert` and shrinks nvs to 20 KiB shared with
  Matter's KVS. Safe, because the measured bootloader is 20.6 KiB.

Either table **cannot be delivered over the air** — offsets move — so switching to it needs the one USB
flash `build.sh` already warns about.

### The binding constraint is RAM, and it is not what the table above suggests

Link-time DRAM remain is 140 KiB (152 lean), which looks comfortable and is misleading.
`optimizations.rst` measures free **heap** at **~36 KiB at bootup** (46 KiB with the shell off), rising
to ~102–112 KiB only once BLE is released after commissioning.

Orbit's own application wants 23 KB of RAM, plus an HTTP server, JSON buffers and effect state. Into
36 KiB that does not go. **Design consequence: Orbit's HTTP surface and effect engine must start after
commissioning, not from `app_main`** — or the first boot of a fresh node fails in the one window where
the user is watching. Dropping the microphone path (voice is halted) helps here rather than in flash.

**The real cost is the framework, not the space.** esp-matter is ESP-IDF; the existing firmware is
Arduino. That is the work.

## How the existing code is reused

Measured Arduino-API coupling per module, because it decides what has to be rewritten:

| module | Arduino API uses | disposition |
|---|---|---|
| `ORBITNODE_v0.1.ino` | 49 | glue — rewritten as IDF `app_main` |
| `api.h` | 26 | the HTTP surface — rewritten on `esp_http_server` |
| `audio.h` | 12 | **dropped** — voice is halted, and it frees the RAM Matter wants |
| `effects.h` | 6 | reused |
| `state.h` | 4 | reused |
| `ui.h` | 3 | reused |
| `realtime.h` | 1 | reused |
| `persist.h`, `webpage.h` | 0 | reused |

The logic — effects, state, the realtime frame path, persistence — is nearly framework-free and comes
across intact. Only the glue is genuinely rewritten, which is the opposite of how a port like this
usually looks and the reason the estimate is 16-28 hours rather than weeks.

## What Matter exposes

Three endpoints, mapped onto what the room already has:

* **Main light** — on/off, bridged to the relay ESP8266 over its HTTP API
* **Night light** — on/off, same
* **Fan** — on/off plus speed, bridged the same way

**The relay stagger is not this firmware's to violate.** `processActionQueue` in the ESP8266's own
firmware holds a 12-deep queue and spaces mains switching by 1.5 s, measured from when an action
actually runs. Matter can therefore issue two changes back to back safely — but a Matter client that
sets three endpoints at once will see the later ones take effect seconds later, and the attribute
reporting has to reflect that rather than claiming instant success.

## Status

Toolchain and a stock `light` build are being established separately; the OTA partition question at
~1654 KB per slot on a 4 MB chip is the known open risk, deferred by the user until the port works.

---

## Progress, 2026-09-08

**The toolchain is in.** ESP-IDF v6.0.2 and esp-matter installed under `~/esp` (11 GB), `install.sh`
reporting *"All done"*. That was the multi-hour, mostly-waiting part of the estimate.

### The design got smaller, because a premise was wrong

`relay_bridge.h` asserted that the ESP8266 "exposes `GET /toggleRelay?relay=1..3`, which flips the
relay. There is no absolute endpoint", and built its hardest half on that: read state first, toggle only
if different, serialise per relay, hold a pending intent, refuse when unknown.

`NODEMCU_v1.6.ino:815` has `GET /api/setRelay?relay=1-3&on=0|1`, documented in its own comment as
setting a light **absolutely**. It is idempotent, it goes through `enqueueAction()` so the inrush
stagger still applies, and it is absolute all the way to the Arduino, which flips a relay only when its
measured optocoupler state differs. That was written from memory of the API rather than from the
firmware — the project's own "read the thing you are replacing" rule, missed on our *own* code.

All of that machinery is deleted. The bridge now keeps **no write-side state at all**.

Two smaller corrections found the same way: the state endpoint is `/api/state`, not `/api/status`
(which is clock/heap/log and carries no relay state), and `guard()` is DNS-rebinding protection only —
Host-header based, admitting IP literals — so there is no token to obtain.

### What is built and measured

| | |
|---|---|
| `relay_state_parse.c` | pure C, no ESP headers, **9 native tests passing** under `-Wall -Wextra -Werror` |
| `relay_bridge.c` | absolute writes, 5 s poller woken early by a write, unknown-not-off on every failure |
| `app_main.c` | staging entry point: bridge only, no Matter, no Wi-Fi |
| **Staging build** | **483 KB flash, 55 KB DRAM**, `idf.py build` clean for esp32c3 |

The parser is a separate, dependency-free module specifically so it can be tested on a laptop: every
way it can fail ("all three lights report off", "the fan stuck at 0") looks like an Arduino or Matter
fault on the device and is invisible in review. Its tests use the literal strings the firmware's
`snprintf` produces, including both 503 bodies and the `/api/status` body, copied rather than
remembered.

Hand-written rather than cJSON because IDF 6.0 dropped cJSON from core components, and the flash budget
does not justify ~30 KB of general parser for one flat object.

### Still open

* **OTA.** 483 KB is the bridge alone; the projected total is ~1654 KB against 1984 KB per slot. Nothing
  is settled until Matter is actually linked in. One lever is *not* available: dropping HTTPS from
  `esp_http_client` would shed mbedtls, but Matter's crypto pulls mbedtls in regardless, so that saving
  is illusory in the final image.
* The port itself: `api.h` onto `esp_http_server`, the `.ino` glue into `app_main`, the three Matter
  endpoints, and Google Home commissioning.
