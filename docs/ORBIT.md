# ORBIT — Project Description

**What it is:** a phone-to-laptop integration system that replaces KDE Connect / GSConnect,
extended into a desk-wide ambient computing environment — screen-reactive lighting, audio
visualisation, a physical control knob, and voice interaction, all coordinated by one daemon.

**Date:** 2026-08-14
**Companion documents:** `RECON.md` (measured hardware survey), `PROJECT_PLAN.md`
(architecture decisions, phases, risks), `PHASE0_RESULTS.md` (de-risking results).

This document describes *what Orbit is and does*. It does not repeat the phase plan, the
architectural rationale, or the risk register — those live in `PROJECT_PLAN.md`.

---

## 1. The idea in one paragraph

KDE Connect proved that a phone and a laptop can behave like one system. Its protocol is
good; its interface is an afterthought and its feature set stopped growing years ago. Orbit
rebuilds that idea from the transport layer up, with a proper animated interface, features
neither KDE Connect nor GSConnect has (screen mirroring in both directions, phone-as-webcam,
clipboard history, a document scanner where the phone is only a camera), and — because the
same daemon is already watching screen content, media state, notifications and presence — it
extends outward into the room: LED strips that react to what is on screen, audio
visualisation split across the display edges, a rotary knob whose function changes with
context, and a voice assistant that answers through the laptop speakers.

The unifying principle is that **the laptop does the thinking and everything else is a
sensor, an actuator, or a surface.**

---

## 2. The five components

| Component | Language / stack | Role |
|---|---|---|
| **Daemon** | Rust — tokio, zbus, GStreamer | All real work. Protocol, transports, plugins, media pipeline, automation API, audio DSP, the authority for all state. Runs as a systemd user unit. |
| **Shell extension** | GJS / GNOME Shell 50 | UI only. Dynamic-Island top-bar indicator, Quick Settings, notifications, desktop widgets, the encoder overlay dial. Talks to the daemon over D-Bus. One deliberate exception: it owns clipboard capture, because `Meta.Selection` exists only inside the Shell process. |
| **Android app** | Kotlin, Jetpack Compose | Phone-side counterpart. Sensors, notifications, camera, screen capture, media sessions, SMS, calls. Designed to be killed and restarted at any moment. |
| **Browser extension** | WebExtension (Firefox + Chromium) | Real in-player media control, per-tab metadata, exact playback position for handoff, send-tab both directions. |
| **Orbit Node firmware** | C++ / ESP-IDF or Arduino, ESP32-C3 | Custom firmware replacing WLED. Drives the LED strips, reads the I2S microphone and the rotary encoder, speaks one unified protocol to the daemon. |

The existing **ESP8266** (room lights, fan, dimmer, AC via IR, WoL, schedules) remains as-is
and becomes an actuator behind the daemon's automation API. The daemon is the only
authenticated entry point in front of it.

---

## 3. Design principles

These are the rules that decide arguments.

**The laptop does the work.** The phone has 2.49 GiB of RAM with ~90 MB free and an
aggressive low-memory killer. The ESP32-C3 is a single 160 MHz RISC-V core also driving LEDs
and holding Wi-Fi. Neither should compute anything the laptop could compute instead. Phones
capture and display; nodes sense and actuate; the laptop decides.

**Being killed is the normal case, not an error.** The Android foreground service will be
reaped. Persist everything, restart cleanly, re-establish sessions idempotently, never hold
unsaved state in memory.

**Capability-gated, never hardcoded.** Every device publishes what it actually has, probed at
runtime. Features declare requirements and are shown as available, unavailable-with-reason,
or degraded-with-named-limitation. Features whose hardware does not exist yet are written now
and light up when it appears — no rewrite.

**Nothing ships depending on privileged access.** ADB and Shizuku are a development
convenience and an optional enhancement tier. Developer mode gets switched off for banking
apps at unpredictable times, so every feature must have a defined unprivileged behaviour.

**Measure, do not assume.** Every toggle reports its real cost in battery, RAM, CPU and
network, measured on this hardware. Transport decisions come from probes, not from rules.

**Derived data leaves the node; raw audio does not.** The microphone emits band energies,
levels and event flags. Raw audio crosses the network only during an active, explicitly
triggered utterance, and never otherwise.

---

## 4. Hardware context

| Device | Detail |
|---|---|
| Laptop | HP EliteBook 840 G5 — Fedora 44, GNOME 50.4, Wayland, i5-8350U, Intel UHD 620, 15.8 GiB RAM. Ethernet at 100 Mb/s (cable-limited). Intel 8265 dual-band AC Wi-Fi, currently `rfkill` soft-blocked. Two displays: eDP-1 plus HDMI-1. |
| Phone | Samsung Galaxy A03 — Android 13 / API 33, Unisoc T606, 2.49 GiB RAM, 720×1600 60 Hz LCD, no gyroscope, no magnetometer, hardware H.264/HEVC encode and decode, `LIMITED`-level camera. |
| Orbit Node | ESP32-C3 Super Mini — addressable LED strips, INMP441-class I2S microphone, rotary encoder with push button. |
| Room controller | ESP8266 NodeMCU at `192.168.1.20` — relays, fan, dimmer, IR for AC, WoL, EEPROM schedules, VC-02 voice module. |

**Measured transports:**

| Path | Throughput | Latency | Use |
|---|---|---|---|
| Wi-Fi 2.4 GHz (current AP) | 13 Mbps | 237 ms avg, 3.3% loss | Control plane only |
| USB tethering | ~158 Mbps ↓ / ~248 Mbps ↑ | **0.77 ms**, 0% loss | Bulk plane — proven |
| Laptop-as-AP (5 GHz) | untested | untested | Candidate — radio is capable, only soft-blocked |
| Wi-Fi Direct | untested | untested | Candidate — both ends support it |

---

## 5. Transport model

Two planes, separated because they have completely different requirements.

**Control plane** — small, bursty, latency-tolerant. Runs over whatever network is available.
Carries discovery, pairing, clipboard, notifications, media metadata and transport commands,
battery, automation calls, profile changes, file transfer, LED and encoder events.

**Bulk plane** — high bandwidth or latency-critical. Carries screen mirroring both
directions, webcam frames, virtual input, scanner frames, phone-as-second-monitor, and voice
audio during an utterance.

**A continuous link-quality probe** measures bandwidth, RTT, jitter and loss on every
available path. Each feature declares its own minimum, and **video and input have different
thresholds** — mirroring is bandwidth-bound and buffer-tolerant, virtual input is
jitter-bound and buffer-intolerant. A link can be good enough for one and not the other.

Features whose requirements are unmet appear as unavailable **with the reason stated**, never
as available-but-broken.

**Transport options, in order of proven quality:**

1. **USB tethering** — fastest and lowest latency by a wide margin, and it sidesteps subnet
   isolation entirely. Wart: Android resets it on every cable break, so it needs a re-tap
   each time. Mitigations under evaluation: a Quick Settings tile, a deep link triggered on
   cable detection, `svc usb setFunctions rndis` via Shizuku for full automation, or USB
   accessory mode (AOA), which auto-negotiates on connect at lower throughput.
2. **Laptop-as-AP** — the laptop's 8265 card runs a 5 GHz access point; the phone joins it.
   Private, fast, no router purchase. Internet shared through ethernet via NetworkManager.
3. **Wi-Fi Direct** — peer-to-peer link while the phone stays on its normal network for
   internet. Both ends support it; Linux support is fiddly and concurrency depends on the
   chipset.
4. **Ordinary LAN Wi-Fi** — control plane only at current quality. A 5 GHz AP would likely
   make it viable for mirroring, though probably still not for virtual input, because Android
   Wi-Fi power-save dominates the latency. `WifiManager.WIFI_MODE_FULL_LOW_LATENCY` is the
   specific mitigation to test.
5. **Off-network reach** — Tailscale or self-hosted Headscale, for the case where the two
   devices are on genuinely unroutable networks (observed live: phone and laptop on different
   corporate subnets with 100% loss between them). Explicit peer addressing, since no
   broadcast discovery survives that topology.

The ESP nodes are **not** a data path. An ESP8266 manages 1–4 Mbps and an ESP32-C3 well under
20 — both slower than the Wi-Fi they would be bridging. They are sensors and actuators.

---

## 6. Feature catalogue

### 6.1 Core phone integration

- Notification sync with inline reply, threaded conversation view, and history retained on the laptop
- **Smart notification categorisation** — train-first: collect and label before any automation. Demote only, never hide. Promotional notifications land silently in a quiet section. No false negatives by design; unknown senders are never auto-demoted.
- Clipboard history and sync — all selection types, images and rich content, fuzzy search, pinning, type detection, auto-purge of password-manager entries
- File transfer with queue, progress, and resume
- **Cross-device file drop zone** — a folder that syncs both directions automatically, rather than explicit send actions
- Media metadata and transport control, with per-player volume via the browser extension
- **Media handoff** — resume a video on the laptop at the exact timestamp it was paused on the phone, and vice versa
- Battery monitor and charge alerts
- SMS, and **OTP autofill** straight into the laptop clipboard
- Answer, reject and hang up a call from a laptop notification. **Speakerphone and audio routing were
  removed on 2026-08-21**, after the user tried them: "the control to revert the call to speaker or phone
  or laptop doesn't work well, we can drop it. the native phone control are fine, no additionals are
  required." The phone's own in-call controls do this job better than a remote button can, so Orbit no
  longer offers it. Call *audio* can still reach the laptop, but by the laptop being a Bluetooth hands-free
  unit — which is the phone's own routing, not Orbit's. Note answer/reject/hang up need the USB cable,
  because injecting those key events needs a privilege no Android app may hold.
- Ring my phone, find my laptop
- Wake-on-LAN and remote power control, via the existing ESP8266 path
- Universal search across phone contacts, files and apps from the laptop
- Photo stream with per-folder selection — **off by default**, a toggle, since Google Photos already covers backup
- Instant screenshot sync, with an annotation view that opens on the laptop
- Voice memo captured on the phone, transcribed on the laptop
- Wi-Fi credential sharing, and an ephemeral one-time-token browser share for guest devices

### 6.2 Screen, camera and input

- **Screen mirroring, both directions** — H.264 hardware encode and decode on both ends
- **Phone as a second monitor** via Mutter's virtual monitor, matching the phone's panel pixel-for-pixel with no scaling
- **Phone as a webcam** — a real V4L2 device that Zoom, OBS, Firefox and Discord see as an ordinary camera
- **Virtual touchpad and keyboard**, injected into the compositor for correct coordinate mapping
- **Document scanner** — the phone is only a camera. It ships full-resolution frames; the laptop does perspective correction, denoise, binarisation, page ordering, OCR and PDF assembly. Frames queue locally when the laptop is offline and flush when it returns.
- Remote shutter with live laptop preview

### 6.3 Profiles, presence and automation

- **Profiles** — Work, Movie, Away, Guest, Presentation. Every feature registers its toggles with the profile system; switching a profile reconfigures the whole environment including lights, ambient mode, DND and phone ringer.
- **Proximity lock and unlock** via BLE range, with interlocks: never fires during media playback, fullscreen apps, or an active call
- **Presence-based automation on return** — fires only after a significant absence (configurable, on the order of 30–60 minutes) so it does not trigger every time you walk past the router
- **Focus mode sync** — the phone goes to vibrate, never silent
- **Battery-aware behaviour** — Orbit reduces its own polling and disables expensive features when either device drops below a threshold
- Alarm and wake sync — the phone alarm triggers the laptop, the lights, and a sunrise ramp
- **Phone as a Stream Deck** — a customisable button grid with icons and haptics driving laptop commands
- **Automation API** over D-Bus and local HTTP, exposing every feature and publishing battery, presence, charging state and profile as readable properties, so Home Assistant, shell scripts and Tasker can all drive it
- **LLM automation composer** — describe an automation in plain language, get back a reviewable list of triggers and actions, edit and deselect, then approve. The model proposes; it never executes. Async by design, since CPU-only inference on this hardware is slow.
- Trust profiles per network, with a prompt on first sight and a full audit log of transfers and commands

### 6.4 The Orbit Node — lighting, audio and control

This replaces WLED with custom firmware, which removes a real problem: WLED's HTTP API stops
responding entirely while HyperHDR streams pixels to it, so control and ambient data starve
each other. One protocol carrying both fixes that permanently.

**Ambient lighting**

- **Screen-region-aware ambient** — the laptop is already capturing the screen, so it computes exactly which pixels drive which LEDs, with its own smoothing and colour science, tuned for this strip and this room
- **Per-content-type visual language** — video, code editors, and the desktop each get different ambient treatment, including animation rather than only colour
- **Notification lighting** — colour and pattern per notification category, composited *over* the ambient layer rather than replacing it
- **Presence-driven lighting** — responds to the phone entering and leaving BLE range
- **Wake-up sunrise** — a gradual ramp over ~15 minutes, synced to the phone alarm
- **Beat-synced desktop animation** — the laptop already computes beat detection for the strips, so the Dynamic Island indicator and desktop widgets can pulse in time with it
- **Coordinated notification response** — one event drives the strip pulse, the indicator animation and the sound, with consistent colour coding

**Microphone (INMP441-class I2S)**

Two modes, built differently on purpose:

- **Room mode** — the node reads the mic, computes a modest FFT locally, and drives the strip. Self-contained; works with the laptop off.
- **Source mode** — the *laptop* captures its own output from PipeWire, computes the FFT, splits left and right, and sends only band energies at ~60 fps. A few dozen bytes per frame. This is far more accurate than a microphone listening to speakers, and it costs the node nothing. **Left and right channels drive the left and right screen-edge strips.**
- **Phone audio comes free** — when the phone plays through the laptop's A2DP sink, the laptop sees that stream natively and processes it exactly like its own output
- **Ambient noise level as an automation input** — a quiet room can trigger focus mode; a sustained noise floor can indicate a call in progress. Another presence signal alongside BLE.
- **Transient detection** — claps and snaps as a physical trigger, computed without a full FFT, working with everything else off

**Rotary encoder with push button**

- **Context-aware function.** The active profile decides what the knob does: ambient brightness in Movie, laptop volume in Work, seek when media is playing, effect selection by default.
- **Push to cycle modes, long-press to switch profiles.**
- **On-screen dial overlay.** Rotation sends events to the daemon, which draws an animated dial — rendered by the Shell extension using the same component library as the Dynamic Island. It shows mode names, icons and current values, appears on the first click of movement, and dismisses after a moment of inactivity. **Position is configurable: centre of screen or corner.**
- **LED fallback** when the laptop is off or asleep — a colour per mode, a flash on selection. Same firmware, graceful degradation.

**Voice**

- The node runs **wake-word and voice-activity detection locally** — nearly free, since it is already computing energy for the audio-reactive mode
- A **rolling buffer of recent audio** is held in node RAM so the start of an utterance is not clipped, and is transmitted only once the wake word fires
- On trigger, the node streams audio to the laptop for the duration of the utterance only
- The laptop transcribes with **Whisper** (`whisper.cpp`, `base` or `small` on CPU), passes the text to the LLM, and **replies through the laptop speakers** via local TTS
- Between utterances the node emits only derived values. Raw audio never leaves it otherwise.
- Realistic range is 1–2 metres reliably, degrading beyond 3, and worse while music is playing
- The existing **VC-02 module on the ESP8266 is kept** for fast fixed commands that work with everything else off. Two tools, two jobs: VC-02 for instant known commands, Whisper plus LLM for open-ended language.

### 6.5 Interface and visual design

- **Dynamic-Island top-bar indicator** — a pill that morphs between states rather than popping: file transfer progress, incoming call, now playing, charging, clipboard synced. Expands on hover, collapses when idle.
- One **component library** built once and surfaced in five places: top bar, Quick Settings, the app window, notifications, and the desktop layer
- **Specific animated moments** — charger connected with a liquid battery fill and time-to-full; device connected with a spring curve; file transfer as a progress pill that morphs into a draggable thumbnail; incoming call with a pulsing ring synced to the ringtone; low battery escalating in urgency
- **Glass and blur materials** for notification and widget surfaces, with a solid fallback
- **HarmonyOS-style device linking** — draggable circular device nodes with magnetic snap, for setup rather than everyday use
- **Spotify-style handoff picker** for moving playback between devices
- **iOS-style Control Center grid** in the Quick Settings dropdown — tap to fire, long-press to expand
- Spring physics rather than linear easing, shared-element transitions, `prefers-reduced-motion` respected
- **Capped at 60 fps** — the phone panel has exactly one mode. No OLED assumptions: the panel is LCD, sRGB only, so dark themes save no power and there is no always-on display.

### 6.6 Observability

- **Performance matrix** — every toggle reports measured cost: phone mA drain, wakelock time, RAM, background CPU; laptop CPU, RAM, GPU, suspend inhibition; network idle versus active. A live budget summary sits at the top of settings and moves as features are toggled.
- **Network quality history** — the link probe is already running, so its results are logged. This answers when the Wi-Fi is genuinely bad and whether a router purchase is justified.
- Trust and transfer audit log

---

## 7. Explicitly out of scope

| Cut | Reason |
|---|---|
| Air-mouse, compass, 3D orientation | No gyroscope, no magnetometer. Confirmed, not inferred. |
| Call audio routed to laptop mic and speakers | Android blocks third-party call audio capture |
| Audio-capture-based media handoff | Apps that matter opt out of `AudioPlaybackCapture` |
| evdi / DisplayLink | Not packaged for Fedora, tracks churning DRM internals |
| Unified messaging hub | Not the usage pattern; threaded notification view covers it |
| Phone as graphics tablet, QR-to-clipboard, AirDrop radar, Monet theming, Nothing-OS theme | Not wanted |
| Multi-device support | Single phone for now |
| Clipboard queue, interactive remote terminal, screen-time budget, DND by application focus | Not useful in practice |
| Encoder as a scrub wheel | The knob is positioned for settings, not for frequent media use |
| Ambient light sensor fusion | Would need new hardware; out of scope for now |
| ESP nodes as a network bridge | 1–20 Mbps, slower than the Wi-Fi they would bridge |

**Capability-gated, dormant until hardware changes:** always-on ambient display (needs OLED),
120 Hz animation tier, manual camera control in the scanner (needs `FULL`-level camera), AV1,
automatic clipboard capture (needs privileged access), Wi-Fi mirroring (needs a better link).

---

## 8. Integration surfaces

| Target | Path | Auth | Notes |
|---|---|---|---|
| ESP8266 relays, fan, dimmer, AC | HTTP GET to `192.168.1.20` | none available | **The daemon is the auth boundary.** Respect the 1.5 s stagger — simultaneous relay latching is a real inrush risk. Mirror the existing 27-action vocabulary. |
| ESP8266 schedules | `/api/saveAlarm` and friends | none | 10 EEPROM slots. Open question whether the daemon should own scheduling instead and leave the ESP as a pure actuator. |
| Laptop wake | ESP8266 `/wakeSystem`, or WoL to `de:ad:be:ef:00:09` | none | Confirmed working — NIC reports `Wake-on: g` |
| Orbit Node | Orbit's own protocol | ours | Replaces both the WLED HTTP API and the HyperHDR pixel path |
| HyperHDR | JSON on `127.0.0.1:19444` | none needed | Retained until the Node firmware surpasses it, then retired. Note it is a permanent 20 fps screencast consumer, so all GPU budgets must be measured with it running. |
| Phone | Orbit protocol, KDE Connect–compatible during development | ours | GSConnect holds UDP 1716 and must be masked to test |
| External automation | D-Bus and local HTTP | ours | Home Assistant, Tasker, shell scripts |

---

## 9. What makes this different

Three things, stated plainly.

**It is measured, not assumed.** Every architectural decision traces to a number taken from
this hardware. The transport split exists because Wi-Fi measured 237 ms and USB measured
0.77 ms. Features were cut because sensors are physically absent. Nothing here is a guess
about what should work.

**It degrades honestly.** Capability gating means a feature is either available, or
unavailable with the reason shown, or degraded with the limitation named. Nothing silently
half-works, and features written today activate on their own when better hardware arrives.

**The room is part of the computer.** Because one daemon already knows the screen contents,
the audio, the notifications, the media state and the phone's presence, the lighting, the
knob and the voice interface are not bolted-on integrations — they are surfaces of the same
system, sharing the same state and the same profiles.
