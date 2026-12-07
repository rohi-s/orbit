# Ambient Bias Lighting — Setup Documentation

A record of the actual hardware, wiring, and software configuration as built. Wireless screen-color glow around a 24" wall-mounted monitor, with a standalone sound-reactive mode and physical + app control.

---

## System overview

A WS2812B LED strip wraps all four sides of the rear of a wall-mounted 24" monitor. An ESP32-C3 running WLED drives the strip. A Fedora laptop runs HyperHDR, which captures the screen and streams colors to the C3 over WiFi for bias lighting. The strip can also run standalone sound-reactive effects from an onboard microphone. Everything is mounted on a small custom PCB behind the monitor.

**Signal flow (bias lighting):**
```
Laptop screen → HyperHDR (screen capture) → WiFi/UDP → WLED on ESP32-C3 → 74HCT125 level shifter → WS2812B strip
```

---

## Hardware inventory

- **ESP32-C3 SuperMini** — main controller, socketed on female headers (removable)
- **74HCT125** — logic-level shifter (3.3V → 5V for the data line)
- **INMP441** — I²S digital microphone (onboard, for sound-reactive mode)
- **Rotary encoder** — onboard; used as a push-button
- **WS2812B LED strip** — 60 LED/m, **99 LEDs**, four-sided loop
- **5V 5A power supply**
- **1000µF electrolytic capacitor** + **0.1µF ceramic capacitor(s)** — power smoothing / noise filtering
- **330Ω resistor** — data line series resistor
- **Screw terminals** — 2-pin (power in), 3-pin (LED out: 5V/GND/Data)
- **Custom PCB** — holds the level shifter, capacitors, resistor, mic, encoder, terminals, and the C3 socket
- **Fedora laptop** (HP EliteBook 840 G5) — lid closed, driving an external monitor over HDMI

---

## LED strip layout

- **Total: 99 LEDs**, WS2812B, 60 LED/m
- **Four-sided loop** on the rear edges of the monitor, LEDs facing the wall (wall-wash glow)
- **Start point (LED 0):** on the bottom edge, ~12 LEDs from the bottom-right corner (not at a corner — the seam sits on the least-visible bottom edge)
- **Approximate per-edge counts:** top ~31, left ~18, right ~18, bottom ~32
- **Both strip ends** meet ~1cm apart at the start; both 5V and GND are jumped across that gap so power is fed to both ends
- Corners are cut-and-rejoined with short soldered jumpers (5V→5V, GND→GND, DOUT→DIN)

---

## PCB wiring

### GPIO assignments (ESP32-C3)
| Function | C3 Pin |
|---|---|
| LED data out (→ 74HCT125) | GPIO 3 |
| INMP441 SCK | GPIO 4 |
| INMP441 WS | GPIO 5 |
| INMP441 SD | GPIO 6 |
| Rotary encoder switch (button) | GPIO 7 |
| Rotary encoder A / B (wired) | GPIO 0 / GPIO 1 |

### Data path
```
C3 GPIO 3 → 74HCT125 (input) → 74HCT125 (output) → 330Ω → 3-pin terminal (Data) → strip DIN
```

### 74HCT125 level shifter
- VCC → 5V, GND → GND
- Output-enable (1OE) → GND
- 0.1µF decoupling capacitor across VCC/GND close to the chip

### Power distribution
- **PSU 5V+ / GND** enter via the 2-pin screw terminal
- **5V rail** feeds: C3 (5V pin), 74HCT125 VCC, capacitors, strip 5V
- **3.3V** (from C3's 3V3 pin) feeds: INMP441 VDD
- **Common ground** ties C3, 74HCT125, mic, encoder, capacitors, and strip together
- **1000µF + 0.1µF capacitors** across 5V/GND at the strip injection point (1000µF striped leg → GND)

### INMP441 microphone
| INMP441 | Connected to |
|---|---|
| VDD | 3V3 |
| GND | GND |
| L/R | GND (left channel) |
| SCK | GPIO 4 |
| WS | GPIO 5 |
| SD | GPIO 6 |

### LED output
- 3-pin screw terminal → strip start: 5V, GND, Data (DIN)

### Power notes
- C3 powered from the 5V pin via the PSU in normal operation
- USB used only for flashing (never USB + PSU simultaneously)

---

## Flicker resolution (what fixed it)

The strip is stable at all brightness levels. The stability came from the PCB build:
- **74HCT125 level shifter** — provides a clean 5V data signal (the main fix; 3.3V-direct was marginal)
- **1000µF + 0.1µF capacitors** at the injection point — smooth inrush and filter high-frequency mains noise (e.g. from a laptop charger on the same board)
- **Both strip ends fed** at the 1cm join — even power delivery
- **Solid soldered joints** on the PCB — no intermittent contacts

---

## WLED configuration (on the ESP32-C3)

- **Version:** WLED 16.0.1 (with AudioReactive usermod available)
- **LED count:** 99
- **LED type:** WS281x
- **Color order:** GRB (verified — red displays as red)
- **Data GPIO:** 3
- **mA/LED:** 55
- **Automatic brightness limiter:** ON, **Maximum PSU current: 4500 mA**
- **Network:** static IP / DHCP reservation at **192.168.1.30**
- **Realtime UDP:** enabled (allows HyperHDR to take over the strip)
- **OTA:** password set

### Button (rotary encoder switch)
- **Buttons → #0 GPIO: 7, type Pushbutton**
- Single press → on/off
- Long press → cycles color / brightness
- (Uses WLED's built-in button handling)

### AudioReactive (sound-reactive mode)
- **Type:** Generic I2S
- **Pin I2S SD:** 6
- **Pin I2S WS:** 5
- **Pin I2S SCK:** 4
- **Pin I2S MCLK:** unused
- Enabled when standalone sound effects are wanted; select an audio effect (e.g. GEQ, Gravcenter) in the WLED effects list

---

## HyperHDR configuration (on the Fedora laptop)

- **Version:** HyperHDR v22.0.0 beta2, installed from the Fedora RPM
- **Runs as a user application** in the graphical session (not as a system daemon — required for Wayland screen capture)
- **Web UI:** http://localhost:8090 (or http://192.168.1.101:8090)

### Screen capture
- **System Screen Capture** enabled (PipeWire / Portal grabber)
- Screen-share permission granted to the session
- USB / webcam capture disabled

### LED device
- **Controller type:** WLED
- **Target IP:** 192.168.1.30
- **RGB byte order:** RGB
- **Refresh time:** 20 ms
- **Maximum retries:** 60

---

## Fedora / PC side

- **OS:** Fedora 44, Wayland (GNOME)
- **HyperHDR launch:** run in the user session — either `hyperhdr` from a terminal, a detached process (`nohup hyperhdr &`), or a **systemd user service** (`systemctl --user`) so it runs in-session without a visible terminal
- **LedFx:** installed via pipx under Python 3.12 (optional; primary bias/sound setup uses HyperHDR + WLED)

---

## Network / addresses

| Device | Address | Purpose |
|---|---|---|
| ESP32-C3 (WLED) | 192.168.1.30 | LED controller |
| Laptop (HyperHDR) | 192.168.1.101 | Screen capture + web UI :8090 |

---

## Operating modes

The strip is driven by one source at a time; sources override each other via WLED's realtime priority.

1. **Bias lighting** — HyperHDR running, capturing the screen, streaming to WLED
2. **Standalone sound mode** — WLED AudioReactive effect + INMP441 mic (no PC needed)
3. **Static / idle glow** — WLED's own effect/color when nothing is streaming
4. **Manual control** — via the encoder button, WLED web UI, or WLED mobile app

When HyperHDR stops streaming, WLED reverts to its own state after the realtime timeout.

---

## Control methods

- **Physical:** rotary encoder button (on/off, etc.) on the PCB
- **WLED web UI:** http://192.168.1.30 — brightness, color, effects, presets
- **WLED mobile app** (Android/iOS): full control, auto-discovers the device
- **HyperHDR web UI:** http://192.168.1.101:8090 — bias lighting control (also usable from a phone browser)
