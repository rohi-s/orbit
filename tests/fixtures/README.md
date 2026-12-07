# Fixtures captured from the real hardware

Recorded on 2026-08-19 while on the home network, so that lighting and home-automation work can
continue away from the strip and the boards. Everything here came off live devices, not from
documentation or guesswork.

Replay them with `tools/hyperhdr-stub.py` and `tools/esp-stub.py`.

## HyperHDR

| file | what it holds |
| --- | --- |
| `hyperhdr-serverinfo.json` | Full `serverinfo`: the real **99-LED perimeter layout** (each LED's `hmin/hmax/vmin/vmax`), 54 effects, 8 components, live priorities. This is what makes the stub's geometry real — a left/right split reads back off the stub exactly as it does off the strip. |
| `hyperhdr-ledstream.json` | 8 consecutive frames of genuine `ledcolors` output under the screen grabber, so the stub's idle state looks like the real idle state. |
| `hyperhdr-config.json` | The settings database (`~/.config/HyperHDR/db/hyperhdr.db`), minus its `auth` table. |
| `hyperhdr-sysinfo.json` | Version and platform. |

Notable settings, because they explain behaviour that would otherwise look mysterious:

* `device`: `type: wled`, `host: 192.168.1.30`, `colorOrder: rgb`, `refreshTime: 20` — HyperHDR
  drives the strip over the **network at roughly 50 Hz**, it does not own an LED pin. This is the
  mechanism behind the measured finding that streaming to WLED costs ping (see `docs/GOTCHAS.md`).
* `smoothing`: `HybridRgbInterpolator`, `time_ms: 150`, `updateFrequency: 50`, `stiffness: 150`,
  `damping: 26` — the strip is smoothed inside HyperHDR, on top of the smoothing Orbit's audio
  engine already applies. Worth knowing before adding a third layer.
* `color`: `gamma: 1.5` plus per-channel calibration.
* `ledConfig.classic`: `bottom: 32`, `left: 18`, `hdepth: 15` — the perimeter geometry.

**Not captured:** the exact UDP wire format HyperHDR sends to WLED. `getconfig` over the JSON socket
returns `No Authorization`, HyperHDR's outbound socket uses `sendto` on an ephemeral port so `ss`
cannot show its destination, and `tcpdump` needs a password this environment cannot supply. Only
matters if HyperHDR is ever replaced; `type: wled` plus WLED's own documentation is enough to
re-derive it.

## WLED (the ESP32-C3 on the desk)

| file | what it holds |
| --- | --- |
| `wled-info.json` | WLED **16.0.1 on ESP32-C3**, 99 LEDs, `udpport: 21324`, and the AudioReactive usermod reporting **`Audio Source: I2S digital`** — the INMP441 on the PCB — with `Sound Processing: suspended` and `UDP Sound Sync: off`. |
| `wled-state.json` | Live state: on, `bri: 255`, no preset, segment 0 at `fx 0` / `pal 0`. |
| `wled-eff.json`, `wled-pal.json` | The effect and palette name lists, which are version-specific. |
| `wled-all.json` | `/json` — info, state, effects and palettes together. |

This board is the "Orbit Node ESP32-C3" of the roadmap: the hardware already exists and runs WLED.
Custom firmware would be *replacing* WLED on it, not adding a new device.

## ESP8266 home automation

| file | what it holds |
| --- | --- |
| `esp-state.json` | `{"src":"measured","relays":[1,0,1],"fan":2,"fan_src":"intended","age_ms":3739}` |
| `esp-status.json` | Uptime, heap, RSSI, boot count, stagger setting, and the rolling event log. |
| `esp-getAlarms.json` | All 12 schedule slots. |

`esp-state.json` is the interesting one: `src: "measured"` proves the **Arduino TX → NodeMCU D1 link
is working**, with relay state read from the optocouplers rather than assumed, 3.7 s fresh. `fan_src`
stays `"intended"` because the fan has no optocoupler — the firmware is honest about which parts of
its own report are observed and which are remembered.

Only read-only endpoints were touched. The relay, fan, dimmer and AC endpoints are physical and
share a supply with a documented inrush risk, so they are never swept or loop-tested.
