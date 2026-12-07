# Which link carries what

Orbit can reach the phone three ways, and they are not interchangeable. This is what each one actually
carries, measured on this laptop and this phone rather than assumed.

Regenerate the live figures with `orbitctl paths` and `orbitctl features`.

## The three links

| Link | Measured | Needs | Survives |
|---|---|---|---|
| **USB tethering** | 0.77 ms rtt, 0.15 ms jitter, 0% loss, 158 Mbps down / 248 Mbps up | a cable | nothing — it is the cable |
| **Wi-Fi** (same network) | 3.5 ms rtt, 0.75 ms jitter, 0% loss, ~13 Mbps usable at home | both devices on one subnet | the phone moving around the room |
| **Bluetooth** | not an IP link at all | pairing | being in the same room |

Bluetooth is listed because it carries *audio*, and it does that better than anything else here. It carries
nothing else — there is no Orbit protocol over Bluetooth.

## What each feature needs

These bounds are declared in `daemon/src/transport/mod.rs` and enforced per feature, which is why
`orbitctl features` can tell you *why* something is unavailable rather than just failing.

| Feature | Bandwidth | RTT | Jitter | Loss | Works on |
|---|---|---|---|---|---|
| control plane (clipboard, notifications, SMS, notes, links, photos metadata, commands) | — | ≤2000 ms | — | ≤20% | anything, including a bad hotel Wi-Fi |
| virtual input / trackpad | trivial | ≤50 ms | ≤10 ms | ≤1% | USB, good Wi-Fi |
| ambient audio sync | trivial | ≤80 ms | ≤20 ms | ≤2% | USB, good Wi-Fi |
| phone-as-webcam | ≥6 Mbps | ≤200 ms | ≤50 ms | ≤3% | USB comfortably, Wi-Fi at home |
| screen mirroring (either direction) | ≥8 Mbps | ≤150 ms | ≤30 ms | ≤2% | USB comfortably, Wi-Fi marginally |

The control plane is deliberately the most forgiving thing in the system: a 2-second RTT and 20% loss are
still usable for a clipboard entry or a text message. Everything that carries video is the opposite.

## What needs more than one link at once

Three features are genuinely two-transport:

1. **Mirroring the phone *and* controlling it.** The video comes over IP (USB or Wi-Fi), but injecting
   input needs **ADB**, because no ordinary Android app may hold `INJECT_EVENTS`. In practice that means a
   cable, or ADB-over-Wi-Fi enabled. Watching works without ADB; touching does not.
2. **Hearing the phone on the laptop's headset *and* controlling playback.** Audio goes over
   **Bluetooth** (A2DP), while the transport controls and metadata come over IP. Either alone gives you
   half of it: Bluetooth without Orbit is sound with no laptop-side control; Orbit without Bluetooth is
   controls with no sound.
3. **Answering calls from the laptop.** Audio over **Bluetooth** (HFP), the buttons over **ADB**. Neither
   link can do both halves.

## Best link per job

- **USB tethering** — anything with video or a deadline. Screen mirroring, webcam, the trackpad, the
  interactive mirror. It also gives ADB for free, so it is the only single connection that carries
  *everything except audio*.
- **Wi-Fi** — the day-to-day link. Clipboard, notifications, SMS, notes, files, photos, find-my-device,
  the media remote. Mirroring works but is the first thing to suffer when the network is busy.
- **Bluetooth** — audio, and only audio. Music and video sound from the phone, and call audio with the
  microphone. Use it *alongside* Wi-Fi rather than instead of it.

## Why audio is Bluetooth and not Orbit

Orbit can stream phone audio over its own link, and does — as a fallback. Bluetooth is better for three
reasons that are not close:

- **Calls.** Android excludes `USAGE_VOICE_COMMUNICATION` from app-level playback capture, so no app on the
  phone — Orbit included — can record a call. Over Bluetooth the audio never passes through an app.
- **Apps that opt out.** Playback capture is refusable per app; A2DP is not.
- **Latency.** Bluetooth adds its own; Orbit's path adds capture, encode, network and playout on top.

The fallback earns its place when the phone is not paired, or is out of Bluetooth range but still on the
network.

## Setup that persists, and setup that does not

Worth knowing which switches survive a restart, because the ones that do not look like bugs:

| Setting | Survives a daemon restart | Survives a phone reboot |
|---|---|---|
| pairing (TLS pinning) | yes | yes |
| virtual input opt-in | yes — remembered in `~/.config/orbit/input.json` | n/a |
| screen-capture passphrase and master switch | yes, both ends | yes |
| Bluetooth hands-free role | yes — `~/.config/wireplumber/wireplumber.conf.d/` | yes |
| laptop volume slider on the phone | yes — phone-side preference | yes |
| ambient lighting on/off | no — deliberate, it follows what is playing | n/a |
| **screen-capture consent** (Android's own dialog) | n/a | **no — Android requires it once per app run** |

That last row is the one to remember: Android will not let consent outlive the app's process. Orbit holds it
for as long as it lives, so the laptop can start mirroring freely — but after a phone reboot or an app kill,
the first mirror needs one tap.
