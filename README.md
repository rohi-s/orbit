# Orbit

Phone ↔ laptop integration for GNOME on Wayland, plus the ESP-based home automation it grew out of.

Orbit started because GSConnect could not do the things I actually wanted — mirroring either
direction, the phone as a webcam, a clipboard with history, a document scanner that treats the
phone as nothing but a camera — and because the relays, fan and lights in my room were already on
an ESP8266 with an HTTP API that nothing else knew how to talk to. It is one daemon that owns both
halves: the phone link and the hardware.

> **This is built for one specific machine.** It is published as a real project and as a backup,
> not as something you can install and expect to work. See
> [Requirements and limits](#requirements-and-limits) before you try — they are unusually strict,
> and most of them are not incidental.

---

## What it does

Everything in this list has been exercised against real hardware. The project keeps a rule that
nothing is called working on the strength of a code read alone; `docs/STATUS.md` is the honest
ledger and distinguishes "verified on the device" from "verified only from logs".

**Link** — pairing over TLS with a pinned certificate, reconnect in about 3 s, USB tether preferred
automatically over Wi-Fi, survives Android killing the companion service.

**Everyday** — clipboard both ways with history and pinning, including images; file transfer both
ways with resume; phone notifications as real GNOME notifications with dismissal syncing both ways;
media metadata and transport control; OTP extraction; SMS list/read/send; find-my-device in both
directions; a Super+V clipboard picker that pastes into the focused window.

**Screen and camera** — mirroring in both directions, the phone as a webcam via a v4l2 loopback,
and a document scanner where the phone is only the lens and the laptop does the processing.

**Hardware** — relays, fan, dimmer and fairy lights on an ESP8266 with IR, NTP alarms and
Wake-on-LAN; a WLED strip driven as ambient lighting from a PipeWire screen capture.

**Automation** — a D-Bus interface and a loopback-only HTTP API, so the phone, the Shell extension
and scripts all drive the same code path.

## How it works

```
  Android app  ──TLS──┐
                      ├──►  orbitd (Rust)  ──D-Bus──►  GNOME Shell extension (UI only)
  Browser ext  ───────┘        │
                               ├──HTTP──►  ESP8266  ──SoftwareSerial──►  Arduino (relays, fan, IR)
                               ├──UDP───►  WLED strip
                               └──SSH───►  hub box (wake word, room sensors)
```

The daemon does all the real work. The Shell extension is deliberately UI-only and holds no state
of its own — it asks the daemon over D-Bus and draws the answer. That split exists because GNOME
extensions are hard to test and are re-imported only on logout, so anything that can live outside
one, does. The single exception is clipboard capture, which needs `Meta.Selection` and can only run
inside the Shell.

Plugins register with the daemon and declare what they need; a capability manifest records what is
available on this machine and why anything is degraded, which is what `orbitctl status` prints.

## Requirements and limits

Built against, and only tested on:

| | |
|---|---|
| OS | Fedora 44, GNOME Shell 50 on Wayland |
| Phone | Android 13+ (developed against Android 17, SDK 37) |
| Hardware | ESP8266 NodeMCU + Arduino for the relays; WLED strip; Intel integrated graphics for VA-API |
| Build | Rust (stable), Android SDK/Gradle, GNOME Shell extension tooling |

Known limits, none of which are oversights:

- **Automatic phone→laptop clipboard is impossible without the app focused.** Android 10+ forbids
  background clipboard reads. One tap sends it; nothing can remove that tap.
- **DRM video is black when mirroring.** Widevine doing its job.
- **Discovery across mutually-unroutable subnets does not work** and cannot be made to.
- **A VoIP call cannot be answered from the laptop** — those apps do not register self-managed
  connections with Telecom. Their own notification buttons do work and are forwarded.
- Changing the Shell extension's JavaScript requires a **logout**, not a disable/enable.

## Running it

```bash
# daemon
cd daemon && cargo build --release && ./target/release/orbitd

# what is working, and why anything is not
./target/release/orbitctl status

# GNOME Shell extension
extension/check.sh && extension/install.sh   # then log out and back in

# Android app
cd android && ./gradlew assembleDebug
```

Firmware sketches need a `secrets.h` before they will compile — copy `secrets.h.example` next to
each sketch and fill it in. The build fails loudly if it is missing, which is deliberate: a silent
fallback to a default password is exactly the hole that check closes.

Host-specific addresses come from the environment, with neutral defaults. Copy
`tools/local.env.example` to `tools/local.env` and set `ORBIT_HUB`, `ORBIT_ESP` and `ORBIT_WLED`
for your own network. That file is gitignored.

## Layout

```
daemon/       Rust. orbitd (all the real work) + orbitctl (CLI). ~590 tests.
extension/    GNOME Shell extension — UI only, D-Bus client.
android/      Kotlin companion app, and a workout app sharing its components.
browser/      WebExtension: player volume, seek, tab share, handoff position.
hub/          Services for an always-on box: wake word, room sensors.
firmware/     ESP8266 + Arduino home automation; ESP32 node; VC-02 voice module.
legacy/       The RoomControl app Orbit grew out of.
tools/        Diagnostics and harnesses — start with tools/orbit-doctor.
docs/         STATUS (what works), BACKLOG, GOTCHAS, CHANGELOG, architecture.
tests/        Integration fixtures.
```

`docs/` is worth reading before changing anything. `GOTCHAS.md` in particular records traps that
were each paid for once — several reasonable-looking ideas are in there as measured dead ends.

## Licence

MIT — see [LICENSE](LICENSE).
