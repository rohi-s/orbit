# Orbit — what works, what doesn't

Single answer to "where is this project?", written 2026-08-24. Supersedes `TASKS.md` and the
backward-looking half of `analysis.md`, both now in `docs/archive/`. They disagreed with each other and
with the code, which is the reason this file exists.

**Everything outstanding lives in `BACKLOG.md`.** This file is only about the present.

**The rule this file keeps:** nothing is listed as working unless it has been exercised against the real
hardware, and anything verified only from logs says so. Several things below were believed working for
weeks on the strength of a code read.

---

## Working, and verified on the real devices

### Link and transport
Pairing over TLS with a pinned certificate; reconnect in about 3 s; USB tether preferred automatically over
Wi-Fi when present; survives the phone's service being killed, which Android does routinely. Discovery
across mutually-unroutable subnets does **not** work and cannot be made to — see `BACKLOG.md` #51.

### Everyday
Clipboard both directions (phone→laptop needs the app open — an Android 10+ platform rule, not a gap);
clipboard history with pinning, and passwords/OTPs/API keys deliberately excluded; clipboard **images**
both ways, verified byte-for-byte; file transfer both ways with resume; phone notifications as real GNOME
notifications, with dismissal syncing both ways; notification sorting that demotes but never hides; media
metadata and transport control; OTP extraction; SMS list/read/send; photo streaming; sticky notes (as
notifications, by design); find-my-device both directions; run-commands from the phone by id.

**Super+V clipboard picker** — new. Opens at the pointer, arrow/digit navigation, and picking an entry
both sets the clipboard *and* pastes into the focused window (Ctrl+Shift+V for terminals). Dismissal on
Escape, outside-click and selection all work; a bug that left the popup visible for ever was fixed
2026-08-24. Extension JS changes need a logout to take effect.

### Audio
**The laptop already works as the phone's Bluetooth audio device**, for music *and* calls, and this is
easy to miss because it took no Orbit code at all — a WirePlumber drop-in
(`51-orbit-bluetooth-headset.conf`) added the hands-free roles (`hfp_hf`/`hsp_hs`, mSBC wideband) that were
absent, and the phone now presents as `audio-gateway` with the laptop as receiver. Verified by reading the
stream state back rather than by ear.

This is the reason call audio on the laptop is possible at all: it is the **phone's own** routing, so it
never runs into Android's block on third-party call-audio capture. The remote *route-switching* control that
used to exist was removed at the user's request on 2026-08-21 and should not be rebuilt.

**Call control from the laptop** (`plugin/call.rs`, `OrbitCallControl.kt`, reworked 2026-09-07). Answer,
reject, hang up and **silence the ringer**, from the desktop notification the phone's own call raises. Each
one asks the companion app first, which performs it with its own `TelecomManager`/`AudioManager` — **no
cable** — and falls back to the key events over ADB when the app cannot. The ringer's un-mute is the
*phone's* job, deliberately: a laptop that sleeps mid-ring must not be able to leave a phone silent. On a
ring the laptop's own volume slides to a floor and answering pauses its media, which has worked since
2026-08-27.

*Verified against the real phone:* all three round trips refused correctly with the phone's own reason and
sent no key event; `call status` names the missing grant and the command for it. *Needs a real call:* the
mute itself, the restore, and `endCall()` on a connected call. **`ANSWER_PHONE_CALLS` is not yet granted** —
`adb shell pm grant dev.orbit.companion android.permission.ANSWER_PHONE_CALLS`. Do Not Disturb access needs
nothing: the notification-listener grant already carries it (GOTCHAS).

**Muting the source end** (`BACKLOG.md` #62, 2026-08-31). Whichever machine is the source of a forwarded
stream can be silenced from the surface that started the forwarding, level untouched, and the two
directions are the same session-protocol op (`daemon/src/protocol/mute.rs`) pointed either way.

* *Mute this laptop* — `SetMasterMute`, the speaker glyph on the Deck's volume row, `orbitctl dm mute`,
  and the speaker glyph on the phone app's laptop-volume row. **Verified**, including from the phone.
* *Mute the phone* — `SetPhoneMute`, `orbitctl media mute on|off`, and the speaker glyph on the popup's
  media card (phone cards only; a laptop card is one MPRIS player and a player has no mute bit). The
  laptop's half is verified against the real phone: the op reaches the connected device and the daemon
  logs it. **The phone's half is not verified** — it needs the 2026-08-31 APK, which was built but not
  installed because `adb` had no device and the cable was not attached.

**Muting is deliberately not part of routing, and must not become so.** The capture taps the sink's
*monitor*, so muting one end leaves the other playing. That is why these are two switches rather than one,
and why nothing mutes anything automatically — both ends audible is a legitimate thing to want.

### Screen, camera, input
Phone as webcam (works, with five known defects — `BACKLOG.md` #39); laptop screen on the phone; phone
screen on the laptop; phone as a second monitor; laptop control from the phone (off by default).

Mirroring picks its monitor **live** as of 2026-08-24. Before that the connector list was a boot-time
snapshot, so unplugging a display broke laptop→phone mirroring with `Unknown monitor` until the daemon was
restarted — measured over three hours while the network side worked perfectly.

### Home and automation
Relays, fan, dimmer and IR through the daemon, with the firmware's 1.5 s inrush stagger enforced on both
sides; absolute relay control (idempotent, and self-corrects after someone uses the wall switch); room
profiles driving lights and fan together; wake-on-LAN; proximity lock (off by default); voice control
(ten commands, ~1.5–2 s each, no LLM in the loop and deliberately so); the automation HTTP API and D-Bus
surface; `orbitctl`.

### Lighting
**Orbit Node firmware is flashed and running** on the ESP32-C3 — `0.16.0-orbit`, 30 effects, 13 palettes,
three Orbit-specific effects at slots 100–102. It replaced WLED, which is why **HyperHDR is out of the
picture entirely**: it existed to integrate with WLED, it never started on this install anyway, and it is
now disabled with nothing depending on it.

Live: sound-reactive lighting in three modes (`perimeter`, `edge`, and **`spectrum`** — the whole strip
dim with a bright region riding the spectral centroid, bass at the bottom and treble along the top, stereo
split kept); notifications arrive as a **ripple along the top edge** composited over the picture rather
than blanking all 99 LEDs; **screen-following bias light** (new —
picks the active connector correctly with the lid shut, 4.6 fps idle / 30.7 fps animating, since a
screencast only emits on damage; **letterbox and pillarbox bars are detected and excluded**, so the top
and bottom LEDs read the picture rather than the black around it — HyperHDR's own detector, which
HyperHDR itself ships disabled); a phone-facing source selector (`off` / `static` / two music modes /
screen) with per-source availability and reasons; notification flash composited into ambient frames; a
**sparkle dissolve** on every power change, from the encoder button *or* any software command, because they
all funnel through one `setPower()`.

**Keyboard light (#63)** — the 32 LEDs along the bottom of the monitor are held at a warm floor whatever
else the strip is doing, so screen following on a dark page can no longer take the light off the keyboard.
An override on one region rather than a mode: applied in `send_frame` after calibration, so every source
carries it without knowing it exists, and only ever *raises* a pixel, so a bright page keeps its own bottom
edge. When nothing else is streaming a keeper holds the strip at 1.4 Hz (measured: 7 frames in 5 s idle,
and 20.2 fps with screen mode running, i.e. nothing added). Switching it on switches the strip on and
floors the master brightness at 64/255, because the node scales realtime frames by both — verified against
an `on: false` strip. Off by default, `~/.config/orbit/keylight.json`, a switch and two sliders in
Barycentre, `orbitctl light keylight`, and two absolute GNOME shortcut actions. **The physical edge is
awaiting the user's confirmation** — the index range is triple-pinned against the hand count in code, but
"which run is nearest the desk" is a fact only eyes can check.

### Voice control
Speaks back through Piper (~7x real time), ducking other audio; a Barycentre toggle answers into the room
instead of a connected headset. Answers questions as well as taking orders — which lights are on (from
*measured* relay state), the fan, what is playing, the strip, the time. After a successful command it
keeps listening ~6 s with no wake word, up to four turns, and gives up on 2.5 s of quiet. An ambiguous
light resolves to the main one and the reply says so; on-versus-off is never guessed. A capped FIFO
history of 200 transcripts (no audio) is kept for tuning and shown in Barycentre.

### Voice control — recognition
Three tiers, cheapest first: a Vosk phrase grammar for exact commands (~100 ms), the anchor matcher for
familiar wordings (~50 ms), and a local 3B model for natural sentences (~2 s), reached only when the
first two refuse. *"it's too dark here, can you turn on the lights?"* switches on the main light;
*"what's the weather tomorrow"* is correctly declined. `orbitctl trace` shows the whole pipeline live;
`orbitctl match "<phrase>"` is a dry run that touches no hardware. Relay commands are absolute, never
toggles. User's verdict 2026-08-30: *"nice and decent accurate."*

### Wake word
Built 2026-08-30 and **off by default**. `voice/wake.rs` plus `tools/orbit-wake.py` (openWakeWord on
onnxruntime); `orbitctl wake on | off | mute | unmute | words …`. Runs on the laptop, not the node — that
core cannot carry a model as well as 99 LEDs, and PROJECT_PLAN §9a.1 pre-authorised the move. Media is
ignored by voice-activity detection rather than loudness, measured: silent on 6 s of chords, fires at 0.83
on the wake word over music at half voice level, silent when the music is as loud as the voice. The strip
breathes on its top edge while a capture is live. A hard mute kills the capture process outright.
**Unverified acoustically** — this laptop's microphone is muted at the system level, and the listener now
reports that rather than claiming to listen.

### Bluetooth: the phone's sound out of this laptop
Hands-free over BlueZ, verified against the real phone on 2026-08-29 (connect 9.4 s, profile
`audio-gateway`). **Calls included** — the routing is the phone's own, which is the only way that can
work, since Android forbids third-party call-audio capture. Status, connect and disconnect from
`orbitctl btaudio`, Barycentre and a popup tile; every failure names its own cause, including the case
where BlueZ says connected but the audio card is in its `off` profile.

### Barycentre — the laptop control page
`http://127.0.0.1:1799/ui`, loopback-only and token-gated. Six sections, all verified against the real
devices on 2026-08-27: status with the three device lights; the room (relays, fan, scenes, profiles); the
strip (source selector, brightness, a continuous colour picker, saved looks); **Schedules** over the
ESP8266's own ten EEPROM slots, written and read back from the device; **which apps reach this desktop**,
the notification exclude list, which applies live without a restart; and **this desktop**, the extension's
own GSettings keys — which take effect in the popup immediately, unlike changed extension JS.

An explicitly requested colour takes the strip away from screen-following first and reports that it did
(`switched_from`); a *timed* colour does not, because a flash restores itself. Both arms measured.

**Keyboard shortcuts** are on the page too, and they are GNOME's own: Barycentre writes into
`custom-keybindings`, so they appear in Settings → Keyboard and fire whether or not orbitd is running.
21 actions, all absolute. Verified not to disturb the three unrelated shortcuts this laptop already had.
Nobody has pressed one yet — the GSettings write and the command line are verified, the key press is not.

### Phone app
Home, Media, Trackpad and Lights tabs. Lights has working light control, strip mode (source selector) and
strip panel (colour, animation, palette, brightness, speed, intensity). AC and Schedules are placeholders.

---


### Voice latency, 2026-08-30

Measured on real voice, not inferred. From the last word spoken to the action:

* **Known commands: ~400-600 ms.** Streaming recognition has the transcript 34 ms after the last byte of
  audio; the capture ends ~240 ms after the partial stops changing, once it already forms a complete
  command. No WAV is written on this path.
* **Novel sentences (the 3B model): ~2-4 s.** 3.96 s for "do you happen to know how much charge my phone
  has left", 1.78 s for "any idea what song this is". This is the honest floor for a 3B model on a 15 W
  2017 CPU; the fast path exists to avoid reaching it for anything already known.
* **Whisper fallback: ~1.9 s**, used only when the streamed transcript does not match a command
  confidently. Its cost is fixed regardless of how short the audio is.

Verified changed on hardware: capture now ends with `reason="speaker stopped"` (3.9 s, 2.4 s, 4.5 s)
where every capture previously ran to the 6.0 s cap. Pronoun resolution verified live:
`resolved a pronoun from="pause it" to="pause the music"`.

**Not yet seen by a person:** the `reason="command complete"` path — ending on a complete command rather
than on silence — and whether the streamed fast path picks up ordinary phrasings often enough in the
room, or falls through to Whisper most of the time. Both need someone to speak to it.

### Voice accuracy, 2026-08-31

**The accuracy drop after streaming was mostly a bug, not the model.** `match_intent` reported score
1.0 for a tie it had resolved by *preference*, because the tie path returned `synthesise()`'s hardcoded
1.0 over the real 0.67. That cleared `STREAM_TRUST_SCORE = 0.9`, so a guess about which light fired a
mains relay with no Whisper check — and it happened: Vosk heard "in you turn on the night nightly" for
"can you turn on the night light" and the **main ceiling light** came on, logged as `score="1.00"`.
Fixed by carrying the real score; that one phrase now resolves to `relay.night.on` at a genuine 1.0
thanks to a "nightly" anchor. Of 21 real journal transcripts, 15 still score 1.0 and stay on the fast
path, and the 6 that now honestly report 0.67 are exactly the degraded ones. `STREAM_TRUST_SCORE` left
at 0.9 — it was never the wrong number, it was being fed fabricated inputs.

**Microphone, measured** (`orbitctl mic record`, new): the INMP441 across the room delivers at 1.7% of
full scale, peak 3.4%, noise floor 0.45%, **nothing clipped**, needing **14-17x** digital gain. Two
captures agreed to 0.1 dB. Under-driven rather than overdriven, so gain at the microphone would be
strictly better than anything the daemon can do afterwards.

**A bigger streaming model was measured and rejected**: `vosk-model-en-us-0.22-lgraph` decodes at 3.03x
realtime against the small model's 0.64x — 4.7x the cost — for no improvement on real room audio. Memory
was fine (465 MB peak); speed was disqualifying.

**Not verified, and needs the user to speak:** every level figure above was taken from a room with music
playing and nobody talking, so the 11 dB SNR is music-against-room, not speech-against-room — the gain
figure is the solid one. Whether the anchor changes and the honest score actually raise the hit rate on
real spoken commands is untested; the only real-voice recording available was the wake word alone. The
new `info!` line ("asking Whisper") now records every fast-path decline, so a day of ordinary use will
produce the hit-rate figure that `STREAM_TRUST_SCORE` should be tuned against.

## Broken or unverified right now

| What | State |
|---|---|
| **Notes never reach the laptop** | A regression. The sync engine has tombstones, merge and tests; the phone-side push is the suspect. `BACKLOG.md` #30. |
| **Lights unusable with the laptop off** | Everything routes through the daemon. Architecturally deliberate, practically wrong. #37 |
| **Keyboard covers the UI** | Media search and Trackpad both. One cause. #7 |
| **Media sources reorder themselves** | Under your thumb, as playback changes. #9 |
| **Album art missing on the small card** | Works on the large card, so it is a wiring gap. #10 |
| **Laptop notifications dismiss when tapped** | Should open the capsule's popup. #11 |
| **Screen-bias colour is washed out** | Compared with HyperHDR. Prime suspect: the flat mean per LED region. #23 |
| **Sparkle and screen-following never seen** | Both verified only from logs and frame counters. Nobody has looked at the strip. |
| Phone-as-webcam | Five catalogued defects; parked by the user. #39 |
| Stream health reporting | Structurally blind to a pipeline that emits nothing. #40 |
| `screenguard` test | Flaky — all four tests read and write the real config file, so they race each other and a running daemon. Pre-existing. |

### Accepted limitations — not bugs, will not be fixed

DRM video is black when mirroring (Widevine doing its job). Automatic phone→laptop clipboard is impossible
without the app focused (Android 13). Rich *content* cannot be pasted into laptop apps — Mutter will not let
a background client own the selection. A VoIP call (WhatsApp, Signal, Meet) cannot be answered or ended from
the laptop, because those apps do not register self-managed connections with Telecom — the app's own
notification buttons do work and are already forwarded, and the *ringer* can still be silenced.

**"Answering and hanging up calls needs ADB" was here until 2026-09-07 and was wrong.** It came from
generalising `phone_control`'s note about input injection, which really does need a signature permission.
`TelecomManager.acceptRingingCall()`/`endCall()` need only the runtime permission `ANSWER_PHONE_CALLS`. See
GOTCHAS.

---

## The node has a face — 2026-09-25

A 0.96" SSD1306 on the C3 that drives the strip. Animated eyes always on screen; Orbit's replies
scroll once along a 12 px band at the bottom while the eyes look down at them; eyes widen when the
wake word lands and blink once when the exchange ends. Sleepy 23:00-07:00 by NTP, or after ten
minutes of nothing, and the wake word overrides both.

```
firmware   1,337,756 bytes   68% of min_spiffs, 625 KB free, RAM 20%
wiring     VCC->3V3  GND->GND  SDA->GPIO 2  SCL->GPIO 10
control    GET /api/face?listen=1|0&say=<text>&mood=...&test=1
```

**Flashed and verified over USB; OTA now works on the new partition** — two 1920 KB app slots, so a
failed OTA writes to the spare and leaves the running image untouched. Demonstrated: an OTA died
mid-transfer and the node carried on at the same uptime and boot count. The old "never retry OTA to
this board" warning is retired.

**Not yet seen working:** the panel is wired but SDA was on GPIO 8, which the C3 SuperMini uses for
its onboard LED — the bus dies under sustained traffic. Firmware now expects SDA on **GPIO 2**;
moving that one wire and resetting is all that remains. `/api/face` reports the first address that
answers on the whole bus, so a silent panel can be told from an absent one.

## The voice companion listens and answers — 2026-09-24, renamed 2026-09-25

**The wake word is "Hey Orbit".** `hey_orbit` at threshold 0.95, verified: `wake score 0.997 -> "Yes?"
-> "How are you?" -> "I am just a digital assistant, functioning well."`

It misses roughly one try in four (76% recall on 17 held-out takes) at 0.71 false accepts/hour, which
is the same noise level as the `hey_jarvis` it replaced. Deployed on that basis deliberately. Misses
correlate with rushed delivery. Revert: `orbit-wake.service.bak-jarvis`.


`orbit-wake` on the hub, verified on hardware in one exchange:

```
wake 0.88 -> "Hanji?"
"can you turn on the main light?"   2.56 s  -> main light on -> {"ok":true} -> "Light on"
"what time is it?"                  1.36 s  -> "It's 8:59 in the morning"   (follow-up, no wake word)
```

Control and conversation both work, and the second turn needed no wake word.

**The speech gate adapts to the room, and has to.** The post-filter floor on this microphone measured
1303, then 90, then 10 inside a single hour. Every fixed threshold tried against it failed within
minutes, in both directions — a gate under the floor opens captures on noise, a gate over the speech
level never hears the user, and the transcript is empty either way. The gate is now
`max(3 x floor, 60)` against a floor measured continuously; `/health` publishes `noise_floor` and
`speech_thr`. Capture gain is **28**, chosen by scoring the wake word mixed into real room noise
rather than by SNR. See `GOTCHAS.md`.

## The hub runs a daemon of its own — 2026-09-20

`orbitd` is a systemd **user** service on `orbit-hub` (linger enabled, `WantedBy=default.target`),
built natively there. Verified: the ESP relay node answers through it
(`relays (measured) 1:on 2:off 3:on`, `stagger 15 ds`, `queue 0`), the strip answers
(`wled-direct=true`, full effect/palette/brightness snapshot), and the two daemons discovered each
other within seconds — `orbitctl peers` on the hub lists the laptop under its own device id.

25 plugins register on a host with no graphical session; 8 are Ready, and the 10 limitations all
carry reasons. That is the intended shape of a headless install, not a degradation. `HUB.md` has the
unit and the details.

**What this buys:** the room is addressable by the real daemon from a machine that is never asleep,
rather than by `room.py` reimplementing a slice of it.

---

## Hardware and firmware state

| Device | Running | Notes |
|---|---|---|
| ESP8266 (relays, fan, IR) | `NODEMCU_v1.6` | Flashed OTA today. Adds the AVR bridge — TCP-to-serial on port 3333, armed over HTTP. Byte flow proven both directions. |
| Arduino Pro Mini | **v1.5** | `ARDUINO_v1.6` is compiled and waiting for **one USB flash**. It carries the optocoupler fix *and* a bootloader-entry command, and installing the second makes it the last USB flash ever needed. |
| ESP32-C3 (strip) | `ORBITNODE_v0.1` + sparkle | Flashed. OTA works but is a link lottery — 16.7% packet loss measured; one flash succeeded, seven failed, then one succeeded. |

**The relay measurement has a firmware defect**, mitigated in the daemon but not cured: `optoStates[]` is a
"seen a mains pulse in the last 100 ms" detector sampled only every 50 ms, so any loop stall makes *every*
live relay read false at once. Measured at 3% of readings idle and 20% under polling load. The daemon now
requires an uncommanded "off" to be confirmed by a second read; `ARDUINO_v1.6` fixes it properly by
sampling every loop pass.

---

## Where each phase stands

| Phase | State |
|---|---|
| 0 — De-risk | Complete. |
| 1 — Protocol, capability system, transport | Complete. `cargo test --release`: **335 passed, 0 failed**. |
| 2 — The look | Phone tabs built and iterated. **The GNOME popup has still never had a visual pass** — the one thing this phase was for. `roomcontrol` not merged. |
| 3 — Everyday features | Complete except rich-content paste (blocked by Wayland) and the notes regression. Browser extension built; permanent install needs an AMO account. |
| 4 — Automation | Complete and hardware-verified. |
| 5 — Screen, camera, remote control | Complete; webcam has parked defects. |
| 6 — Node, sound, voice | **Substantially done**, contrary to older docs: Orbit Node flashed, screen-following live, two audio modes, voice working minus the wake word. |
| 7+ — Long tail | Mostly untouched. See `BACKLOG.md` §3–4. |

---

## Decisions worth knowing

These shape behaviour and are not bugs.

* **Nothing pretends to know what it hasn't measured.** A figure that could not be measured shows blank
  rather than plausible. Gaps in a table are the honest answer.
* **Every feature that cannot work explains why, in words.** `orbitctl limitations`.
* **Two features are off until switched on**: laptop control from the phone, and proximity lock. Both can
  interrupt you if they misfire.
* **The automation API needs a token even on loopback**, because any web page you have open is also on your
  machine.
* **The laptop is the ESP's only authenticated gate.** The ESP8266 has no authentication whatsoever, so the
  API is deliberately unreachable from the network.
* **Notification sorting demotes, never hides.** A classifier that swallows the one message you needed has
  broken trust invisibly.
* **Voice refuses rather than guesses, and refuses harder for anything physical.** A relay is wired to
  mains; getting "pause" wrong costs nothing, getting a relay wrong does not.
* **Never two relays in the same millisecond.** The firmware's own comment calls it a real brownout risk.
* **We are not KDE Connect compatible, on purpose.** Matching it would have forced a weaker way of
  describing what each device can do.
