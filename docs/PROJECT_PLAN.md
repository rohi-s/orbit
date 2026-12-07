# PROJECT PLAN — Phone/Laptop Integration System

**Working name:** TBD (referred to here as "the system")
**Plan date:** 2026-08-13
**Grounded in:** `RECON.md` (2026-08-13) — every constraint below was measured on the actual
hardware, not assumed. Read `RECON.md` first; this document does not repeat its evidence.

**Target hardware, for the record:**
- Laptop: HP EliteBook 840 G5, Fedora 44, GNOME 50.4, Wayland, i5-8350U, UHD 620, 15.8 GiB RAM
- Displays: **eDP-1 (internal) + HDMI-1 Samsung LF24T35 1920×1080@60** — dual-monitor,
  discovered in Phase 0; RECON.md never enumerated monitors. Affects §5.4 (which monitor
  hosts the indicator) and mirroring (`RecordMonitor` needs a connector name).
- Phone: Samsung Galaxy A03 (SM-A035F), Android 13 / API 33, Unisoc T606, 2.49 GiB RAM
- Home automation: ESP8266 `192.168.1.20`, ESP32-C3 + WLED `192.168.1.30`, HyperHDR on laptop

> **Phase 0 status (2026-08-14):** executed; see `PHASE0_RESULTS.md`. Items below marked
> ✅ VERIFIED were proven on this machine during Phase 0; ❌ CORRECTED means Phase 0
> disproved what this document originally asserted.

---

## 0. How to read this document

This is a **living plan**, not a specification. It is organised so that:

- §1 records **decisions already made** and why. Revisit these only with new evidence.
- §2–§5 define the **four foundations**. These are load-bearing; build them before features.
- §6 is the **feature register** — the full scope, tiered by feasibility on current hardware.
- §7 is the **phase plan**. Each phase ends at something usable daily.
- §8–§10 cover prerequisites, risks, and open questions.

Where the recon proved something impossible, it is marked ⛔ and should not be revisited.
Where the recon found a constraint that a hardware change would lift, it is marked 🔓 and
the trigger condition is stated explicitly.

---

## 1. Architecture decisions

### 1.1 Decided: fat daemon + thin Shell extension

**Decision:** A standalone system daemon does all real work. A GNOME Shell extension provides
UI only, communicating with the daemon over D-Bus.

**Rationale from recon:** GSConnect runs entirely inside the `gjs` process that is GNOME
Shell. A plugin fault takes down the desktop. Beyond that, the machine runs
`blur-my-shell`, `just-perfection`, and `desktop-cube` — three extensions that patch the
same Shell internals a fat extension would need. Keeping our Shell surface minimal is the
only way to coexist.

**Documented exception:** `Meta.Selection` — the only reliable Wayland clipboard API — exists
*only* inside the Shell process. The extension therefore owns clipboard capture and forwards
to the daemon over D-Bus. This is a deliberate violation of "UI only", recorded here so it
is not mistaken for drift.

### 1.2 Decided: Rust for the daemon

**Rationale from recon:** `pipewire-devel`, `dbus-devel`, `systemd-devel`, and `openssl-devel`
are already installed, and `rustc`/`cargo` 1.95 are present. By contrast, a GTK4/C or
Vala daemon needs `gtk4-devel`, `libadwaita-devel`, and `meson`, none of which were installed.

❌ **CORRECTED in Phase 0 — the "zero new packages" claim was wrong in one specific way.**
`tokio` + `zbus` 5 + `serde` build cleanly and the spike talks to Mutter over D-Bus (it read
back `ScreenCast Version=4`, `RemoteDesktop Version=1`, `SupportedDeviceTypes=7`). But
**`pipewire-rs` 0.8 from crates.io does not compile against this machine's PipeWire 1.6.8**:

```
error[E0609]: no field `data` on type `spa_pod_builder`
  --> libspa-0.8.0/src/pod/builder.rs:38   (available field is: `_address`)
```

`libspa-sys`' bindgen output for PipeWire 1.6 headers makes `spa_pod_builder` opaque, so the
0.8 wrapper cannot compile. **Fix, verified working:** use the upstream git crate, which is
at 0.10.0 and builds and initialises fine here:

```toml
pipewire = { git = "https://gitlab.freedesktop.org/pipewire/pipewire-rs.git" }
```

### 1.2a Decided: GStreamer owns the media pipeline, not raw pipewire-rs

Originally framed as a fallback to the git-pin problem above. Promoted to a **decision** —
it is simply the better choice, and it removes the git dependency entirely.

**All required VA-API elements verified present on this machine** (GStreamer 1.28.6):

| Element | Role | Status |
|---|---|---|
| `pipewiresrc` | capture from Mutter's ScreenCast stream | ✅ proven in §1.5 |
| `vapostproc` | GPU scale + colour convert (1920×1080 → 720×1600) | ✅ |
| **`vah264lpenc`** | **low-power VA-API H.264 encode** — the `EncSliceLP` entrypoint RECON found | ✅ |
| `vah264dec` | H.264 decode (return path) | ✅ |
| `vah265enc` / `vah265dec` | optional HEVC | ✅ |
| `vah264enc`, `vajpegenc`, `vavp8enc`, `vavp9dec`, `vacompositor` | available if needed | ✅ |

No AV1 elements, consistent with §1.7 — reconfirms H.264 as the only mandatory codec.

**Why this wins:**
- `gstreamer-rs` is **on crates.io and stable** → the reproducibility problem in §1.2 disappears
- One framework spans capture → scale → encode → decode, instead of hand-rolling SPA/PipeWire
  buffer handling plus a separate VA-API binding
- `gstreamer1-devel` and `libva-devel` are already installed (§8.2)

**Open question to settle early in Phase 1:** does anything still need raw `pipewire-rs`? If
audio routing and stream introspection can also go through GStreamer or plain D-Bus/`pw-cli`,
drop the crate and the git pin with it. The spike in `daemon-skeleton/` keeps the git dependency
for now purely to document that it *can* work; it is not a commitment.

Memory safety also matters more than usual here: this daemon will hold TLS sockets, decode
untrusted video, and be the authentication boundary in front of an ESP8266 that has no auth
of its own (§5.3).

### 1.3 ❌ REVERSED 2026-08-14: no KDE Connect wire compatibility

**Original decision below. Reversed on your call:** we are replacing KDE Connect
outright, so building compatibility we intend to discard is not worth the effort, and
things not working mid-development is acceptable.

**What the compatibility probe was worth keeping for.** Before dropping it, one probe
ran against the real Android app and validated the *design*, which we keep:

1. UDP announce of an identity packet → 2. receiver opens TCP back to the announcer's
   port → 3. plaintext identity exchange → 4. **TLS, with roles inverted** (the UDP
   announcer becomes the TLS *server*) → 5. newline-delimited JSON packets.

That shape is sound and now proven to work over USB, so Orbit uses it. What we drop is
their *validation quirks*, learned the hard way and no longer our problem:

- `deviceId` must match `[a-zA-Z0-9_-]{32,38}`; a 16-char id is rejected with only
  `W/KDE/LanLinkProvider: Invalid identity packet received.` to show for it
- `protocolVersion` must be 8; 7 is rejected
- Per-IP UDP rate limiting: *"Discarding second UDP packet from the same ip received
  too quickly"*

Also captured for reference: the Galaxy A03's real KDE Connect identity is
`3d2bf169_3de8_4594_84a0_5428cdb2c010`, advertising 27 incoming and ~20 outgoing
capabilities (mpris, sms, mousepad, digitizer, presenter, systemvolume, sftp,
contacts, notifications). Useful as a checklist of what a mature implementation
exposes — see §6's feature register.

⭐ **The big win from reversing this: Orbit does not need port 1716, so the GSConnect
conflict disappears entirely.** Orbit uses its own ports:

| Purpose | Port |
|---|---|
| Device protocol (UDP discovery + TCP/TLS) | **5290** |
| Automation HTTP API | **1799** |

Consequences:
- **§8.3's "disable GSConnect" is downgraded from a daily necessity to a dev-only
  convenience.** GSConnect can keep running throughout development, and only needs
  disabling if you want it gone for its own sake (Phase 2's exit criteria).
- `tools/gsconnect-toggle.sh` stays useful but is no longer on the critical path.
- Both halves must now be built before either can be tested end to end, which is the
  real cost of this reversal. The Android app therefore moves earlier.

---

### 1.3-original (superseded) — wire-compatible during development, diverge after

Speak the KDE Connect protocol well enough to interoperate, so that:
- The daemon can be tested against the official Android app before our app exists
- Our Android app can be tested against GSConnect before our daemon is finished

**Operational consequence (from recon §7.3):** GSConnect holds `UDP 1716`. Both cannot run.
A toggle script is a **Phase 0 deliverable**, not an afterthought — it will be run dozens of
times per day. ✅ Delivered: `tools/gsconnect-toggle.sh`.

❌ **CORRECTED in Phase 0 — GSConnect does not run inside gnome-shell.** RECON §7.3 read the
`ss` output as "gjs = gnome-shell" and this document inherited that. It is actually a
**separate D-Bus-activated systemd user service**:

```
org.gnome.Shell.Extensions.GSConnect.service   (systemd --user, pid ≠ gnome-shell)
/usr/bin/gjs -m ~/.local/share/gnome-shell/extensions/gsconnect@…/service/daemon.js
```

**`gnome-extensions disable` does NOT release UDP 1716** — verified: after disabling the
extension the port was still held. Because the service is D-Bus activatable it also restarts
on demand. The working sequence, now implemented in the toggle script, is:

```
gnome-extensions disable gsconnect@andyholmes.github.io
systemctl --user stop  org.gnome.Shell.Extensions.GSConnect.service
systemctl --user mask  org.gnome.Shell.Extensions.GSConnect.service   # stop D-Bus reactivation
```

Verified end-to-end: after `off`, a real `bind()` on UDP 1716 succeeds; after `on`,
GSConnect re-binds. Had this not been found in Phase 0 it would have produced a baffling
"address already in use" during Phase 1 pairing work.

Custom capabilities go in new packet types under a distinct namespace so compatibility
degrades gracefully rather than breaking.

### 1.4 Decided: desktop is source of truth, phone mutates remotely

Profiles, settings, clipboard history, and notification rules live authoritatively on the
laptop. The phone reads state and sends mutation requests; the daemon applies them and
broadcasts the new state to all connected clients.

This avoids conflict resolution entirely and suits the hardware asymmetry — the laptop has
storage, a real clock, and 15.8 GiB of RAM; the phone has 90 MB free and an aggressive
low-memory killer.

### 1.5 Decided: Mutter virtual monitor, not evdi

`evdi` is not packaged for Fedora 44 at all, and building it out-of-tree against kernel 7.1
would hit the same Secure Boot signing problem as v4l2loopback plus permanent breakage on
kernel bumps.

`org.gnome.Mutter.ScreenCast` is live at Version 4 with `RecordVirtual`, and
`MetaVirtualMonitor` is present in `libmutter-18`. This is in-tree, unsigned-module-free,
and maintenance-free. **The riskiest item on the original list turned out to be a
non-problem.**

✅ **VERIFIED end-to-end in Phase 0.** A virtual monitor was created, streamed, and torn
down. During streaming Mutter reported a third monitor:

```
Meta-0 (MetaVendor "Virtual remote monitor") 1920x1080
```

and after `Session.Stop` the layout returned to the original two monitors. Frames were
pulled with `gst-launch-1.0 pipewiresrc path=<node> ! video/x-raw,… ! fakesink`.

**Two non-obvious rules learned, both load-bearing for Phase 5:**

1. **The consumer chooses the virtual monitor's resolution** via the caps it negotiates.
   Verified working: 1280×720, **720×1600 (the phone's exact native panel)**, 1600×720.
   3840×2160 failed to negotiate. So phone-as-second-monitor can create a monitor that
   matches the phone pixel-for-pixel — no scaling, no letterboxing.
2. **Never put `framerate` in the caps.** The stream advertises `framerate = 0/1` (variable)
   with the real cap carried in `maxFramerate`. Requesting `framerate=30/1` fails with
   `not-negotiated (-4)`. This cost two failed attempts to discover and would have looked
   like "RecordVirtual is broken".

Observed throughput was 25 fps on a 1920×1080 virtual monitor, but this is **not** a
performance ceiling: a screencast only emits frames on damage, and the test desktop was
static. Real throughput must be measured against moving content in Phase 5.

Harness: `tools/` (spike scripts retained in the session scratchpad).

### 1.6 Decided: `org.gnome.Mutter.RemoteDesktop` for input injection, not uinput

`/dev/uinput` is `0600 root:root` with no udev rule and an empty `input` group. Granting
access is a permanent security loosening. `RemoteDesktop` reports
`SupportedDeviceTypes = 7` (keyboard | pointer | touchscreen), needs no root, and injects
into the compositor so coordinates map correctly to logical monitors — including the virtual
monitor created for mirroring. It is better than uinput on every axis here.

✅ **The 2 `uinput` references are resolved: `keyd`.** A key-remapping daemon
(`/usr/local/bin/keyd`, pid 790, `keyd.service`, enabled, installed outside RPM) holds two
write fds on `/dev/uinput` and publishes two virtual devices:

```
keyd virtual keyboard   (/devices/virtual/input/input23)
keyd virtual pointer    (/devices/virtual/input/input24)
```

**This matters beyond curiosity.** `keyd` grabs the physical keyboards and re-emits events
through its own virtual keyboard, so during any input-injection testing there is already a
remapping layer between hardware and the compositor. If injected or captured input ever
looks wrong, check `/etc/keyd/default.conf` before suspecting our code. It also confirms
uinput is *usable* on this machine by a root daemon — the barrier is purely the `0600
root:root` permission, exactly as §1.6 assumed. `RemoteDesktop` remains the right choice.

### 1.7 Decided: H.264 is the only mandatory codec

Cross-referencing both devices: H.264 is the only codec with hardware encode *and* decode on
both sides. The laptop additionally has `VAEntrypointEncSliceLP` (low-power VDEnc) for H.264,
which is the right choice for laptop→phone. AV1 and VP9 are unusable. HEVC works both ways
but is an option, not a default.

For laptop→phone, downscale 1920×1080 → 720×1600 with VA-API `VideoProc` on the GPU before
encoding.

### 1.8 Decided: HyperHDR is the ambient-lighting integration point, never WLED directly

WLED's HTTP JSON API is effectively unavailable while HyperHDR streams to it — the socket accepts
and the application never responds. This is already documented in the existing `WledApi.kt` with
the `lor` live-override workaround.

**Confirmed by controlled A/B on the real device, 18 Aug 2026.** Streaming: 0/15 HTTP requests
succeeded, 83% ping loss. Not streaming: 14/15 succeeded, 0% loss. Nothing else changed between
the two.

Two things follow, and both matter:

* The stated reason for this decision is correct. 50 realtime packets/sec starves the ESP32-C3's
  web server.
* Even if it did respond, a direct write would be pointless: with `lor = 0` the realtime stream
  decides what the strip shows, so the write would be stored and invisible. Either way, the way to
  change the lights is through HyperHDR.

HyperHDR has `localApiAuth:false`, so `127.0.0.1:19444` needs no credentials. Its priority
system lets us inject a colour above the screen grabber for a notification flash and then
release it, with no state to restore and no fight over the device.

✅ **VERIFIED in Phase 0** — client delivered at `tools/hyperhdr.py`, `selftest` passes:

| Step | Observed |
|---|---|
| baseline | `prio=245 SYSTEMGRABBER owner=PIPEWIRE_SYSTEM:auto` visible |
| inject colour at prio 100 | `prio=100 COLOR` visible; grabber `visible=false` but **`active=true`** |
| clear prio 100 | grabber visible again, automatically |

The grabber staying `active` through the override is the important detail: it is *demoted*,
not stopped, so there is genuinely **nothing to save and nothing to restore**. Confirms the
decision. `duration` (ms) is also supported for self-expiring injections, which is the
cleanest primitive for a notification flash — fire and forget, no timer in our daemon.

⚠️ **New finding with Phase 5 implications:** the grabber's owner is `PIPEWIRE_SYSTEM:auto`
— HyperHDR is **already consuming a PipeWire screencast of the desktop**, continuously, at
20 fps. Our mirroring and virtual-monitor features will be a *second* screencast consumer on
the same UHD 620. Budget for that in the performance matrix (§4), and expect HyperHDR to be
a meaningful baseline load rather than idle.

### 1.9 Decided: fold `roomcontrol@rohit.local` into the new extension

Two extensions polling an ESP8266 with 37 KB free heap is wasteful. The existing extension
is also the best available precedent for what we are about to write — async `libsoup` without
blocking the Shell, GSettings prefs, graceful offline handling, correct `disable()` teardown.
Read it before writing the new one. Re-point its direct WLED POSTs through HyperHDR.

### 1.10 Decided: developer mode stays on, but nothing ships depending on it

The phone has 7 dev-mode-sensitive financial apps (Kotak 811, SBI YONO, SBI MF, Paytm,
Zerodha Kite, Airtel, Google Authenticator). Developer mode will be toggled off whenever
banking access is needed, and that will happen at unpredictable times.

**Therefore:** ADB and Shizuku are a **development convenience and an optional enhancement
tier**, never a dependency. Every feature must have a defined behaviour when privileged
access is absent. See §3 — this is what the capability system is for.

⚠️ Shizuku artifacts already exist at `/data/local/tmp/shizuku*` from 2024-09-27. When
validating the unprivileged path, test after clearing these or on a clean profile, so we
don't accidentally rely on a previously granted privilege.

---

## 2. Foundation 1 — Transport layer

The single most consequential recon finding. Do not design any streaming feature before
reading this.

### 2.1 Measured reality

| Path | Throughput | Latency | Verdict |
|---|---|---|---|
| Wi-Fi (2.4 GHz ch 2, 802.11n, −66 dBm) | **13 Mbps Tx** | avg **237 ms**, max 1004 ms, 3.3% loss | Control only |
| USB (via adb, USB 2.0 480M) | **~152 Mbps** | USB-2 class | Bulk + latency-sensitive |
| ✅ **USB tethering, laptop→phone** | **157.6 Mbps** (300 MB verified) | **0.63–0.77 ms**, 0% loss | **Bulk plane confirmed** |
| ✅ **USB tethering, phone→laptop** | **~248 Mbps** steady (124 cold) | same link | **The mirroring direction — fastest** |
| Laptop ethernet | 100 Mb/s (NIC is gigabit — cable or switch) | — | Fix the cable |
| Laptop Wi-Fi (5 GHz, 802.11ac 2×2) | 866.7 Mbps PHY negotiated | — | Laptop half is fast |
| Phone Wi-Fi (802.11n **1×1**) | 72 Mbps HT20 / 150 HT40 PHY max | — | The wireless ceiling |

✅ **§8.1 item 2 RESOLVED — the two-plane split is confirmed with enormous margin.**
Interface `enp0s20f0u2` (laptop `192.168.15.225`, phone `192.168.15.77`), appearing at route
metric 101 so ethernet correctly remains the default route. Every threshold in §2.2 clears
by 20–65×; latency is **~307× better than Wi-Fi** with zero packet loss. Virtual input,
mirroring and webcam are all viable over USB. Phase 5 has a real transport.

✅ **Both directions now measured.** Phone→laptop is the *faster* one at ~248 Mbps, and it is
the direction phone-screen mirroring depends on — roughly 31× what 720×1600 H.264 needs. The
earlier failure was my harness (`/dev/zero` as a pipeline source on the phone yields nothing;
a real file works), not the transport.

⚠️ **Two operational constraints the design must absorb:**

1. **USB tethering does not persist.** Android resets it on every cable break or reboot. §2.4's
   "detect the interface and promote the bulk plane automatically" therefore requires a *manual
   phone toggle every time you plug in*. Options: deep-link to the tethering panel when a cable
   is present but no interface appears, or fall back to USB accessory mode (AOA), which can
   auto-negotiate on connect but is slower and more code. **Decide this in Phase 1** — it is a
   visible UX wart, not an implementation detail.
2. **Subnet isolation breaks discovery.** Observed live on a corporate network: phone on
   `192.168.1.5` (one SSID), laptop on `192.168.0.41` (another), mutually unreachable, 100%
   packet loss. UDP broadcast discovery is useless there. The control plane needs explicit
   pairing-by-address as a first-class fallback, not an afterthought. USB sidesteps it entirely.

🔓 **5 GHz, corrected with evidence.** The phone's radio *does* support 5 GHz — its own scan
returned APs at 5745/5805/5240/5220/5200 MHz, which a 2.4 GHz-only radio cannot do. But it is
**802.11n, single stream**: max PHY 72 Mbps (HT20) / 150 Mbps (HT40). The laptop negotiated
866.7 Mbps (802.11ac, 80 MHz, 2 streams), so the laptop half is not the limit. A 5 GHz AP at
home should still give ~60–90 Mbps TCP — about 10× the mirroring requirement — so **it is worth
buying**; the home ceiling was 2.4 GHz congestion (13 Mbps, 29 retries), not a hard radio limit.
Latency on a good 5 GHz link remains unmeasured and is what would actually decide it.

⚠️ **Do not trust SSID names as evidence of band.** `uso_sg_5GHz` broadcasts on both 2.4 and
5 GHz; the phone associated on 2437 MHz because that BSSID was stronger (−49 vs −65 dBm). The
link probe (§2.3) must read the actual negotiated frequency and rate, never the SSID.

The Wi-Fi link *can* do 2.1 ms, so the radio is fine. The 237 ms average is Android Wi-Fi
power-save plus a congested 2.4 GHz channel with 29 Tx retries against 15 successes.

### 2.2 Two planes, explicitly separated

**Control plane** — small, bursty, latency-tolerant. Runs over Wi-Fi/LAN, KDE Connect
compatible, UDP discovery + TLS TCP.
Carries: discovery, pairing, clipboard, notifications, media metadata and transport commands,
battery, automation calls, profile changes, file transfer.

**Bulk plane** — high bandwidth or latency-critical. Requires USB tethering (or a future
better Wi-Fi link).
Carries: screen mirroring both directions, webcam frames, virtual input, scanner frames,
phone-as-second-monitor.

### 2.3 Link quality probing, not hardcoded assumptions

Do **not** hardcode "mirroring requires USB". Implement a continuous link quality probe
(bandwidth estimate, RTT, jitter, loss) and let each feature declare a minimum. Features
whose requirements aren't met show as **unavailable with the reason stated**, not as
available-but-broken.

**Refinement from Phase 0 — one "link is good" boolean is wrong.** Video and input fail on
different axes and must have separate thresholds:

| Feature class | Bound by | Tolerant of | Threshold |
|---|---|---|---|
| Mirroring / webcam | **bandwidth** | buffering, so jitter matters less | ≥ 8 Mbps sustained |
| Virtual input | **jitter** | nothing — buffering *is* the problem | p99 RTT < 50 ms |

This distinction has teeth here: a 5 GHz 802.11n 1×1 link at 60–90 Mbps TCP would comfortably
pass mirroring and **might still fail input**. A single boolean would enable input over a link
that is fine for video and awful for typing. Encode them as independent per-feature
requirements.

⚠️ **The probe must read the negotiated frequency and rate, never the SSID.** Observed live:
`uso_sg_5GHz` broadcasts on both bands and the phone associated at **2437 MHz** because that
BSSID was stronger. An SSID containing "5GHz" is not evidence of anything.

**Phone-side mitigation worth implementing regardless: `WifiManager.WIFI_MODE_FULL_LOW_LATENCY`.**
RECON attributed the 237 ms Wi-Fi latency to congestion *plus* Android power-save. There is an
API aimed squarely at the second half: a `WifiLock` in low-latency mode (API 29+, so available
on this API 33 device) asks the driver to disable power save and minimise latency while the app
is foregrounded. It will not approach USB's 0.7 ms, but it is plausibly the difference between
237 ms and something usable, and it costs almost nothing to add. **Measure with and without it**
— that delta is a real number the plan currently lacks.

🔓 **Trigger condition:** a 5 GHz router on the desk changes this automatically. When the
probe measures sufficient bandwidth and jitter, Wi-Fi mirroring enables itself with no code
change. This is the entire reason for building the probe rather than a hardcoded rule.

### 2.4 USB tethering, not ADB

USB tethering (RNDIS/NCM) is user-enabled in Settings, needs no ADB, and presents as an
ordinary network interface. The daemon should detect a new interface appearing, identify it
as the phone, and promote the bulk plane to it automatically.

✅ **Measured** — see §2.1. 157.6 Mbps down, ~248 Mbps up, 0.63–0.77 ms, 0% loss.

### 2.4a The tethering-persistence problem, and its real fix

Android resets USB tethering on **every** cable break or reboot. Naively, that means a manual
toggle every single plug-in — the worst UX wart Phase 0 found. Phase 0 investigated the fix
properly and there is a good one:

**Probed on this device:**

| Mechanism | Verdict |
|---|---|
| `cmd tethering` shell command | ❌ "No shell command implementation" |
| `cmd connectivity` | ❌ only `airplane-mode` |
| `svc usb setFunctions rndis` | ⚠️ flips the **USB gadget only**. Android's tethering service would leave `usb0` in `AvailableState`, not `TetheredState` — no NAT/DHCP. Not sufficient on its own. |
| `svc usb setScreenUnlockedFunctions rndis` | ⚠️ Unconfirmed — `settings get global usb_screen_unlocked_functions` read back `null`, and issuing it **reset the USB gadget and dropped ADB mid-call**. Needs a careful retest. |
| **`TetheringManager.startTethering(TETHERING_USB, …)`** | ✅ **The correct API.** Gated on `android.permission.TETHER_PRIVILEGED` (`signature\|privileged`). |

⭐ **The decisive fact: `com.android.shell` already holds `TETHER_PRIVILEGED: granted=true`**
(and `MANAGE_USB: granted=true`). Shizuku runs with shell's identity, so **a Shizuku-backed
app can start USB tethering programmatically — cable in, tethering up, zero taps.**

This is exactly the capability tier §1.10 and §3 exist for, and it resolves the wart cleanly:

| Privilege available | Behaviour |
|---|---|
| Shizuku running | **Automatic.** Cable detected → `startTethering(TETHERING_USB)` → bulk plane promotes. No user action. |
| No Shizuku (shipping default) | **One tap.** Detect a cable with no tether interface, then deep-link to the tethering panel. Samsung also exposes a USB-tethering **Quick Settings tile** — confirm and document it in onboarding, since it is one tap from the shade rather than four levels into Settings. |

Note this does **not** violate §1.10 — nothing *depends* on Shizuku; it is a pure enhancement,
and the unprivileged path is a supported first-class flow.

⚠️ **Hard-won gotcha: changing USB functions destroys the link you are changing.** Issuing
`svc usb setScreenUnlockedFunctions` reset the USB gadget, which dropped both ADB and the
tether interface for several seconds. The daemon must therefore never reconfigure USB modes
mid-session while relying on that same link — sequence it as "request change → expect
disconnect → wait for re-enumeration → re-handshake", not as an in-band operation.

**Fallback if tethering proves unworkable:** USB accessory mode (AOA) with a per-device consent
dialog that can be ticked permanently. It *does* auto-negotiate on connect, which is its one
real advantage. Worth measuring rather than assuming: if AOA lands above ~30 Mbps it may be the
better shipping default, because zero-tap beats fast-but-manual for something done daily. Still
no ADB required either way.

---

## 3. Foundation 2 — Capability system

This exists to solve two problems at once: graceful degradation when developer mode is off,
and features that are written now but only light up on better hardware later.

### 3.1 Capability manifest

On connect, each device publishes a manifest of what it actually has. Not a version number —
a capability set, probed at runtime:

**Phone-side capabilities to probe:**
- Sensors present (`gyroscope`, `magnetometer`, `proximity`, `accelerometer`, wake-capable
  one-shots)
- Display: resolution, refresh rate modes, panel type (LCD/OLED), HDR support
- Codecs: encode and decode lists with max resolution and block-rate budget
- Camera: hardware level (`LIMITED` vs `FULL`), manual control availability, RAW
- Permissions actually granted (not just declared)
- Privileged access: ADB reachable, Shizuku running
- RAM class and free storage
- Transport: USB tethering active, link quality

**Laptop-side capabilities to probe:**
- Kernel modules loadable (v4l2loopback signature trust state)
- VA-API codec matrix
- Mutter ScreenCast / RemoteDesktop versions
- A2DP sink availability
- Local LLM present and its measured token rate

### 3.2 Features declare requirements

Every feature declares what it needs. The UI then shows one of three states:

1. **Available** — requirements met, works now.
2. **Unavailable, with reason** — "Requires a gyroscope. This device does not have one."
   Greyed, not hidden. The user learns *why*, and it becomes a documented capability of the
   software rather than a mystery.
3. **Degraded** — works with a named limitation. "Clipboard sync requires a manual push on
   this device (Android 10+ restriction). Automatic sync needs ADB access."

### 3.3 Features written now, live later 🔓

Per your request, these get implemented behind capability gates and activate on a future
device with no code change:

| Feature | Gate | Currently |
|---|---|---|
| Air-mouse / phone-as-pointer | `sensor.gyroscope` | ⛔ absent — no gyro, no magnetometer |
| Compass / heading features | `sensor.magnetometer` | ⛔ absent |
| Always-on ambient display | `display.panel == OLED` | LCD — charging-only mode instead |
| 120 Hz animation tier | `display.refreshRate > 60` | 60 Hz single mode |
| Manual camera control in scanner | `camera.level >= FULL` or `MANUAL_SENSOR` | `LIMITED` — AE/AWB lock path instead |
| AV1 streaming | codec matrix on both ends | ⛔ neither encodes AV1 |
| Wi-Fi mirroring | link probe threshold | 13 Mbps / 237 ms — USB only |
| Automatic clipboard capture | `READ_LOGS` via ADB/Shizuku | manual push tile |

The cost of doing this is a capability check at each call site. The cost of *not* doing it is
rewriting these features when the phone is replaced.

### 3.4 Design consequences of the 2.49 GiB phone

With 90 MB free and 703 MB available, **the foreground service will be killed. Treat that as
the normal case, not an error path.**

- Persist all state; hold nothing unsaved in memory
- Restart cleanly and re-establish sessions idempotently
- Prefer the wake-capable sensor one-shots (`significant_motion`, `tilt_detector`,
  `stationary_detect`) over polling — the sensor hub wakes the app instead
- No single foreground service holds every capability; split by FGS type
- Expect thermal throttling on the Unisoc T606 during sustained encode (already 34.4 °C
  while merely idle-charging)

---

## 4. Foundation 3 — Performance matrix

Your idea, and it earns its own foundation because it must be instrumented from day one
rather than measured later.

### 4.1 What every toggle reports

Each feature, when enabled, reports measured cost:

**Phone:** mA drain, wakelock time held, RAM resident, background CPU %, thermal
contribution
**Laptop:** CPU %, RAM resident, GPU/VA-API utilisation, whether it inhibits suspend
**Network:** idle keepalive bytes/hour vs active throughput

### 4.2 How it is measured

Not vendor estimates — real numbers from this hardware:

- Phone: `BatteryStats` deltas attributable to our UID, `/proc/self/status`,
  `dumpsys thermalservice`
- Laptop: cgroup accounting for the daemon's systemd user unit (`systemd` 259 is present, so
  per-unit resource accounting is available for free), `/proc`, PipeWire node stats
- Baseline capture with the feature off, delta with it on, over a rolling window

### 4.3 The budget view

A summary at the top of settings: *"Current configuration: ~4%/day phone battery, 0.3%
laptop CPU, 12 MB/hour network."* Toggling a feature moves the number live.

This directly serves the 2.49 GiB phone problem — it makes the tradeoff visible instead of
mysterious, and it lets you find the one feature that is actually costing you battery rather
than guessing.

### 4.4 Requirement on the plugin framework

Every plugin registers its instrumentation hooks at construction. A plugin that cannot report
its cost is a bug. This is why it is a foundation and not a feature — retrofitting
instrumentation across 40 plugins is not realistic.

---

## 5. Foundation 4 — Profiles, automation API, component library

### 5.1 Profiles engine

Every feature registers its toggleable capabilities with the profile system at load time.
Profiles are named sets of feature states, switchable from either device.

Initial profiles: **Work**, **Movie**, **Away**, **Guest**, **Presentation**.

Interlocks the recon specifically flagged:
- **Proximity lock must consult MPRIS playback state and screensaver inhibitors before
  firing.** Additionally, the `caffeine@patapon.info` extension is installed and manages idle
  inhibition. Two things fighting over the idle inhibitor produces confusing behaviour —
  detect Caffeine and coordinate, or take ownership explicitly.
- Focus sync sets `RINGER_MODE_VIBRATE`, never silent. Needs Notification Policy Access
  (user-grantable, not yet verified on this device).

### 5.2 Automation API

Two surfaces, same underlying command set:
- **D-Bus** on the session bus — for the Shell extension, GNOME, and local scripts
- **Local HTTP** — for the ESP8266, Home Assistant, Tasker, `curl`, and anything else

Every feature is callable and every state is readable. Publish phone battery, charging state,
presence, and profile as readable properties so external systems can subscribe.

**Listen above port 1024.** The `FedoraWorkstation` firewalld zone allows 1025–65535 inbound
for both TCP and UDP but blocks ≤1024. Ports 1714–1764 are therefore already open with no
firewall changes needed.

### 5.3 The daemon is the authentication boundary

The ESP8266 has **no authentication of any kind**. `guard()` checks only the `Host` header
for DNS-rebinding; any host on the LAN can `curl /toggleRelay?relay=1`. OTA password is
`admin`. All state changes are `GET`, so they are CSRF-able and prefetchable.

**Do not add auth to the ESP8266** — TLS or per-request HMAC on an ESP8266 with 37 KB free
heap will be slow and fragile. Instead the daemon becomes the only authenticated entry point,
doing auth, rate limiting, and action validation, then speaking plain HTTP to `.111` on the
trusted segment.

**Hard constraint from the firmware comments:** never fire relay actions simultaneously.
*"Several relays latching on the same millisecond is a real inrush/brownout risk on a shared
supply."* Respect the existing `staggerDs` (default 1.5 s). Mirror the 27-action `runAction`
vocabulary rather than inventing a parallel one.

**Poll gently.** The ESP has 37 KB free heap and a single-threaded `loop()`. The existing
extension and Android app already poll it. Make the daemon the *single* client that
everything else queries, rather than a third poller.

### 5.4 Component library

Reusable animated components, written once and surfaced in five places: top-bar indicator,
Quick Settings panel, full app window, notifications, desktop layer.

**Constraints from recon:**
- Target GNOME Shell 50 — extension must declare `shell-version: ["50"]`
- **Cap all animations at 60 fps.** The phone panel has exactly one mode, 60 Hz. The
  `mDefaultPeakRefreshRate: 120.0` in dumpsys is a framework default, not a capability.
- **No OLED assumptions.** LCD, sRGB only, 500 nits, no HDR. Dark themes save no power. No
  always-on display.
- Custom CSS must survive arbitrary user themes (`user-theme` extension is enabled) — do not
  assume default colours.
- `just-perfection` can hide or move panel elements wholesale. Check its settings *first*
  when debugging any "my indicator doesn't appear" issue.
- `blur-my-shell` patches panel actors and inserts blur effects. Expect z-order and
  blur-inclusion problems with custom panel and desktop-layer widgets. This is the most
  likely source of visual bugs.
- `desktop-cube` reparents workspace actors — desktop-layer widgets will likely be mangled
  during transitions.
- GPU budget is shared: `compiz-windows-effect` and `magic-lamp` do per-frame window
  deformation on the same UHD 620 that will be encoding video.

**Build a clean-profile test script** that records enabled extensions, disables all but ours,
and restores afterwards. This will be needed constantly.

The Dynamic Island top-bar indicator is the signature component and the first thing to build,
because it sets the visual language for everything else.

---

## 6. Feature register

### Tier A — green, build on current hardware

| Feature | Notes |
|---|---|
| Automation API + ESP/HyperHDR integration | Best-understood surface. Strong candidate to build first. |
| Clipboard history + sync | `Meta.Selection` is complete — all 3 selections, arbitrary MIME types, change notification without polling. **Must disable Clipboard Indicator** (selection race). |
| Notification sync | Listener access proven on this device (KDE Connect's is enabled). |
| Notification categorisation | Train-first: collect + label, demote only, never hide. |
| Media metadata + transport control | Via `MediaSessionManager`. Universal, no audio capture. |
| Media handoff | Via metadata + URL/timestamp. ⛔ **Not** via audio capture. |
| Browser extension (player volume, seek, tab share, handoff position) | Independent track, built in parallel 2026-08-22. Player volume, seek, per-tab players and handoff position done; **tab share not started**. `browser/`. |
| Battery monitor + charge alerts | |
| Run commands / phone-as-Stream-Deck | |
| Profiles engine | |
| Proximity lock | Wake-capable proximity sensor exists. Coordinate with Caffeine. |
| Focus mode sync (vibrate) | Needs Notification Policy Access — user-grantable, unverified. |
| SMS + OTP autofill | READ_SMS/SEND_SMS proven grantable on this device. |
| Answer call + speakerphone from laptop | `ANSWER_PHONE_CALLS` is user-grantable. ⛔ Call audio to laptop mic/speakers is blocked by Android. |
| Wake-on-LAN + power control | Already working via ESP `/wakeSystem`. |
| Find my laptop | |
| File transfer with queue, progress, resume | |
| Photo stream with per-bucket selection | Watch `MediaStore` via `ContentObserver`. |
| Screenshot sync + annotation handoff | |
| Sticky notes + todo board | |
| Trust profiles + audit log | |
| Wi-Fi credential sharing | |
| Ephemeral browser fallback share | One-time token, local interface only, expires on completion. |
| Universal search from laptop | |
| Voice memo → laptop transcription | |
| Alarm/wake sync | |
| Performance matrix | Foundation, listed here for completeness. |

### Tier B — green with a stated caveat

| Feature | Caveat |
|---|---|
| Phone-as-webcam | 🟡 Blocked on MOK key enrollment (§8 item 1), then green. Packaging is already perfect — prebuilt `kmod-v4l2loopback` for all 3 kernels. Also check DroidCam's own module for `/dev/video*` ownership conflict. |
| Document scanner | 🟡 Camera is `LIMITED` — no manual ISO/exposure/WB/focus, no RAW. Build on **AE/AWB lock** + AF regions + torch + max-res JPEG burst. Laptop-side processing was already the plan, so this constrains capture control only. Offline queue flushes when laptop returns, as specified. |
| A2DP sink (phone audio → laptop → headset) | 🟡 `Audio Sink (0000110b)` is registered and all codecs are available. Unverified end-to-end (§8 item 4). ~200 ms latency: good for music, wrong for video. |
| Virtual input | 🟡 Use `RemoteDesktop`, not uinput. **USB only** — 237 ms Wi-Fi latency is far past the ~50 ms where input feels attached to your hand. |
| Phone-as-second-monitor | 🟡 Mutter `RecordVirtual` exists; needs smoke test (§8 item 3). USB transport only. |
| Screen mirroring, both directions | 🟡 **USB only.** Codecs are fine on both ends; the network is not. Phone screen at 720×1600 = 4,500 blocks → ~54 fps encode headroom. `FLAG_SECURE` content (banking, DRM) renders black — expect and handle it. |
| Quick toggles | 🟡 Most work. ⛔ Silent Bluetooth enable needs privileged access (Android 13 removed it). |
| Compute offloading (OCR, transcode, upscale) | 🟡 Tesseract libraries present but **CLI not installed**; English langpack only. Positioned as an add-on, per your call. |
| Local LLM automation composer | 🔴 Weakest feature. CPU-only on a 2017 15 W chip: 3–4B Q4 at ~5–10 tok/s. **Async only** — submit, spinner, reviewable result. Never conversational or streaming. Design for a swappable remote model; keep local as the offline path. Your propose-then-approve interaction design is what makes this viable. |

### Tier C — capability-gated, dormant until hardware changes 🔓

Implemented behind gates per §3.3. Air-mouse, compass features, always-on ambient display,
120 Hz tier, manual camera control, AV1, automatic clipboard capture, Wi-Fi mirroring.

### Tier D — cut from scope ⛔

| Cut | Reason |
|---|---|
| Any gyroscope or magnetometer feature | No gyro, no magnetometer. Sensor service reports "9-axis fusion disabled". Confirmed, not inferred. |
| Call audio routed to laptop mic/speakers | Android blocks third-party call audio capture. |
| Audio-capture-based media handoff | Per-app opt-out; the apps people care about opt out. |
| evdi / DisplayLink path | Not packaged for Fedora, tracks churning DRM internals, same signing problem. |
| Unified messaging hub | Your call — overkill for your usage. Notification-thread view retained instead. |
| Phone-as-graphics-tablet, QR→clipboard, AirDrop radar, Monet theming, Nothing OS theme | Your call. |

---

## 7. Phase plan

Each phase ends at something you would actually use daily. Do not proceed to the next phase
until the current one is in daily use — that is the test of whether the foundation is real.

### Phase 0 — De-risk and unblock (days) — **EXECUTED 2026-08-14**

No product code. Settle the unknowns that would invalidate design decisions.
Full report: `PHASE0_RESULTS.md`.

| # | Item | Status |
|---|---|---|
| 1 | Enroll the akmods MOK key, `modprobe v4l2loopback`, confirm | ✅ **Done via Secure Boot disable** (MOK unreachable — broken Down key). Module loads, proven end to end, pinned to `/dev/video9` |
| 2 | **Measure USB tethering throughput and latency** | ✅ **Done, both directions.** 157.6 Mbps down / ~248 Mbps up, 0.63–0.77 ms, 0% loss |
| 3 | Smoke-test Mutter `RecordVirtual` end to end | ✅ Done — works, incl. 720×1600 |
| 4 | Free phone storage (1.3 GB) | 🔴 Still yours — now ~1.1 GB |
| 5 | Install the missing toolchain (§8.2) | ✅ Done — 48 pkgs + Temurin 21 + Gradle 8.9 |
| 6 | Write the GSConnect toggle script | ✅ `tools/gsconnect-toggle.sh` — and it found a real bug in §1.3 |
| 7 | Swap the ethernet cable — 100 Mb/s → 1 Gb/s | 🔴 Physical, yours |
| 8 | Prototype the HyperHDR JSON client | ✅ `tools/hyperhdr.py`, `selftest` passes |
| 9 | Write the clean-profile extension test script | ✅ `tools/clean-profile.sh`, verified restore-exact |

**Exit criteria:** every item in §8 either resolved or consciously deferred.
✅ **MET.** Both blockers that gated architecture — v4l2loopback (item 1) and USB tethering
throughput (item 2) — are resolved with measurements, not inferences. What remains open
(phone storage, ethernet cable, phone permission toggles, A2DP end-to-end, sustained encoder
throughput) is either physical, needs a phone tap, or is gated on Phase 5 rather than Phase 1.

**Phase 1 may begin.** The transport design has its numbers: a two-plane split with USB as the
bulk plane, ~248 Mbps in the mirroring direction at sub-millisecond RTT.

### Phase 1 — Spine

**1.0 — Do this first: benchmark the phone's sustained encoder.** With tethering measured,
this is the **only remaining unknown that could still derail Phase 5**, and it is cheap to
answer now. The vendor XML claims 245,760 blocks/s (≈54 fps at 720×1600), but that is a vendor
number on a Unisoc T606 that was already **34.4 °C while merely idle-charging**. Run a
MediaCodec capture for 5+ minutes at 720×1600 and 1080p while watching
`dumpsys thermalservice`, and record the fps curve over time, not just peak. If it holds,
mirroring is safe to design. If it collapses after two minutes, Phase 5's targets change and
it is far better to know before writing a streaming stack. Do not defer this to Phase 5.

Then: protocol core, capability system, transport abstraction with link probing (§2.3, with
**separate video and input thresholds**), plugin framework with instrumentation hooks, D-Bus
surface, systemd user unit.

Also settle in Phase 1:
- **Is raw `pipewire-rs` needed at all**, or does GStreamer cover it (§1.2a)? If the latter, drop
  the git pin.
- **The tethering automation tier** (§2.4a) — Shizuku-automatic vs one-tap deep-link.
- **`WIFI_MODE_FULL_LOW_LATENCY` delta** (§2.3) — measure Wi-Fi latency with and without it.
- **keyd asymmetry** (§9) — replicate the remap or document it.

Ships with two trivial plugins (ping, battery) to prove the framework end to end.

**Exit criteria:** daemon pairs with the official KDE Connect Android app, reports battery in
the top bar, and the performance matrix shows real numbers for both plugins.

#### Phase 1 progress — started 2026-08-14

| Deliverable | Status |
|---|---|
| Repo layout + `.gitignore` + `README.md` | ✅ monorepo, firmware as sibling. No git init yet — first commit is yours. |
| Naming fixed across all four components | ✅ see §10 |
| **Capability system (§3)** | ✅ **working and probing real hardware.** `daemon/src/capability/` |
| D-Bus surface | ✅ `dev.orbit.Daemon` / `dev.orbit.Daemon1` — `Capabilities`, `Limitations`, `Ping`, `Version`, `VirtualCameraDevice` |
| systemd user unit | ✅ `orbit-daemon.service`, enabled + running, **deliberately not D-Bus activated** (Phase 0 lesson: GSConnect's activation made "is it off?" unanswerable) |
| Resource accounting for §4 | ✅ verified live — `MemoryCurrent`, `MemoryPeak`, `CPUUsageNSec`, `TasksCurrent` |
| `orbitctl` CLI | ✅ `status`, `caps`, `limitations`, `ping`, `introspect` |
| `pipewire-rs` dropped per §1.2a | ✅ daemon builds with **zero git dependencies** |
| **Transport abstraction + link probe** | ✅ **working**, with §2.3's split video/input thresholds. `daemon/src/transport/` |
| **Phase 1.0 phone encoder benchmark** | ✅ **done — the encoder sustains.** See below. `tools/bench-phone-encoder.sh` |
| **Plugin framework + instrumentation hooks** | ✅ `cost()` is a *required* trait method — §4.4's "a plugin that cannot report its cost is a bug" enforced by the type system |
| **ping + battery plugins** | ✅ both registered and probed; battery reads real sysfs data |
| ~~KDE Connect wire compatibility~~ | ❌ **dropped** — see §1.3 reversal |
| **Orbit device protocol (TLS + discovery)** | ✅ **working**, self-test passes. `daemon/src/protocol/` |
| Android companion app | ⬜ **next — and now the critical path** |

#### ✅ Orbit protocol core — verified end to end

Own protocol on **port 5290**, keeping the validated handshake shape but none of KDE
Connect's quirks. Loopback self-test output:

```
connected to peer   addr=127.0.0.1:5290   fingerprint=d6:fe:66:…
TLS established     addr=127.0.0.1:56396  fingerprint=d6:fe:66:…
peer identified     device=rohi-s  plugins=2
discovered peer     addr=192.168.1.101    (ethernet)
discovered peer     addr=192.168.15.5     (USB tether)
```

What is proven: certificate generation and persistence, **mutual** TLS, the role
inversion, newline-JSON framing, identity + capability-manifest exchange, and UDP
discovery across *all* live interfaces.

Design choices worth keeping in mind:
- **The identity packet carries the whole capability manifest**, not capability
  strings. KDE Connect's flat `kdeconnect.mpris`-style list cannot express panel type,
  codec max resolutions, sensor inventory or camera hardware level — all of which §3.1
  needs.
- **Trust on first pair, then pin.** No CA exists; the peer's SHA-256 fingerprint is
  confirmed by the user once and required to match thereafter. The permissive verifiers
  in `protocol/tls.rs` are *only* for the pairing window — that is the design, not a
  shortcut.
- **Discovery does not auto-connect.** Seeing an announcement records the peer;
  connecting is explicit, so a device on a hostile network cannot pull us into a
  handshake by shouting.
- **Broadcast targets come from the live interface list**, because the USB interface is
  renamed unpredictably between sessions and a segmented network may only be reachable
  on one subnet.
- `set_nodelay(true)` on every socket — virtual input is jitter-bound (§2.3), so Nagle
  must never be allowed to coalesce it.

⚠️ **rustls gotcha, same family as the zbus one.** `rustls` 0.23 panics at the *first
handshake* with "Could not automatically determine the process-level CryptoProvider" if
more than one provider is enabled. `tokio-rustls`'s default features pull in `aws-lc-rs`
alongside our `ring`. Two fixes applied together: `default-features = false` on
`tokio-rustls`, and an explicit `rustls::crypto::ring::default_provider().install_default()`
at startup so a future dependency cannot silently reintroduce the ambiguity. Note the
panic surfaces far from its cause — in a spawned task at handshake time, not at startup.

`orbitctl` now also has `identity`, `announce`, `peers`, `selftest`.

---

### 1.11 Decided 2026-08-14: breaking existing tools during development is acceptable

Your call, and it materially simplifies things. Orbit may break GSConnect, WLED,
HyperHDR or anything else while it is being built; features can stay broken until
development completes.

Consequences already taken:
- **GSConnect no longer needs toggling at all** — Orbit uses port 5290 (§1.3), so the
  conflict is gone rather than merely managed.
- **HyperHDR is no longer a permanent dependency.** §1.8 said to go through it because
  WLED's HTTP API starves under its pixel stream. That reasoning still holds *while*
  HyperHDR is in the path, but Phase 7 can now replace WLED outright with Orbit Node
  firmware and accept ambient lighting being broken in between, rather than preserving
  a working HyperHDR path throughout.
- Feature availability during development is expected to be patchy; the capability
  system (§3) already reports this honestly, so a broken feature reads as
  "unavailable, with reason" rather than as a mystery.

🚧 **One limit retained, and it is not a software concern.** The ESP8266 relay, fan,
dimmer and AC endpoints stay off-limits for loop testing: the firmware comments document
a genuine inrush/brownout risk from relays latching simultaneously on a shared supply
(§5.3). Breaking software is cheap; a brownout on shared mains hardware is not. Read
`/api/status` freely; do not hammer the actuators.

#### ✅ Phase 1.0 result — the phone's encoder sustains 30 fps

The last unknown that could have derailed Phase 5. Measured via
`screenrecord --output-format=h264` streamed over USB (the real MediaCodec path, no
phone storage used), with a known high-motion 720×1600 clip playing fullscreen —
a static screen emits almost no frames, since capture is damage-driven.

```
TOTAL_FRAMES=5476   ELAPSED=180.9s   AVG_FPS=30.27

t=  0s- 9s  fps=29.2      t= 60s- 69s  fps=30.1     t=120s-129s  fps=29.8
t= 30s-39s  fps=29.8      t= 90s- 99s  fps=33.7     t=170s-179s  fps=30.2
```

**Flat across the entire run — no thermal decay.** Battery rose 36.9 → 37.6 °C
(+0.7 °C over 3 minutes); SoC zones afterwards read 42.9–45.0 °C, *no higher than the
pre-run idle baseline*; CPU DVFS oscillated 614–1612 MHz with no sustained downclock.

**Conclusion: mirroring at 720×1600@30 is safe to design against.** The Unisoc T606
thermal worry in RISK "Thermal throttling during sustained encode" is **not borne out
at this load** — downgrade it from "Medium, likely" to "Low, measured" for 30 fps
720×1600, while leaving it open for higher loads.

⚠️ **Three caveats, stated so nobody over-reads this:**
1. `screenrecord` hard-caps at **180 s**, not the 5 minutes this plan asked for. Longer
   runs need consecutive recordings or a MediaCodec test app.
2. The encoder settled at **~4 Mbps despite 8 Mbps being requested**, so it was *not*
   saturated. This is a sustained-moderate-load result, not a worst case.
3. **30 fps was the source clip's rate**, and capture is damage-driven, so headroom
   *above* 30 fps is untested. The panel is 60 Hz, so 60 is the ceiling that matters.

Also fixed a measurement bug worth knowing: the first `mValue` in
`dumpsys thermalservice` is `ank5-thmzone`, which reads a **constant 42.941** on this
device. The first run therefore reported a perfectly flat "SoC temperature" that meant
nothing. The tool now samples `cputop0`, `gpu-thmzone` and the max across all zones by
name. If a future run shows a suspiciously constant temperature, suspect the sensor
choice before believing the result.

#### Plugin framework — verified

```
OK  battery-laptop     Laptop battery       ready
OK  ping               Ping                 ready
```

`orbitctl snapshot` returns real data (laptop battery 84%, **health 88.9%** — 1955 mWh
of 2200 design), and `orbitctl cost` aggregates the performance matrix with phone-side
fields explicitly `null` rather than guessed, per §4.2.

**Link probe verified against three simultaneous real paths** (ethernet + USB tethering + Wi-Fi,
all routed at once):

```
UsbTethering  enp0s20f0u2  peer 192.168.15.77  rtt 0.54ms  jitter 0.14ms  loss   0.0%
Ethernet      enp0s31f6    peer 192.168.1.1    rtt 0.39ms  jitter 0.03ms  loss   0.0%
Wifi          wlp1s0       peer 192.168.1.1    rtt      —  jitter      —  loss 100.0%
```

Two things this surfaced:

- **The home Wi-Fi is at 100% loss to its own gateway** while associated. That matches RECON's
  `iwlwifi: missed beacons exceeds threshold` observation. The probe reports it as unmeasurable
  rather than "slow", which is the distinction the reason strings depend on.
- **The USB interface name changed again** (`enp0s20f0u1` → `enp0s20f0u2` within one session).
  `discover()` therefore re-reads `ip route` every probe and never caches the name. Anything that
  caches it will break silently.

#### ⚠️ Phase 1 gotcha worth remembering: zbus must use the tokio reactor

`zbus = "5"` with default features pulls in `async-process`/`async-signal`, which installs **its
own SIGCHLD handler**. That competes with tokio's process reaper: a child spawned via
`tokio::process` exits, the wrong handler consumes the signal, and `.output().await` **never
completes**. Every probe that shells out (`vainfo`, `gst-inspect-1.0`, `ping`, `v4l2-ctl`) hung
forever, while the identical command ran fine standalone — and the D-Bus call just timed out with
no error to point at the cause.

Fix, now in `Cargo.toml`:

```toml
zbus = { version = "5", default-features = false, features = ["tokio"] }
```

Verify with `cargo tree | grep async-process` — it must return nothing. This will bite again the
moment anyone adds a crate that defaults to `async-io`.

**What the capability probe reports on this machine right now:**

```
orbitd 0.1.0  on rohi-s
  session     wayland          screencast  v4
  lockdown    None             input mask  7  (keyboard|pointer|touchscreen)
  monitors    ["eDP-1"]        h264        decode+encode+lowpower
  webcam      /dev/video9      hyperhdr    reachable=false

limitations (2):
  - ambient lighting: HyperHDR not reachable on 127.0.0.1:19444
  - clipboard: Shell extension not connected (Meta.Selection needs it)
```

Both limitations are **correct and useful**, which is the point of §3.2: HyperHDR genuinely is
not running (no autostart — see §10 q8), and the clipboard bridge genuinely needs the Shell
extension that Phase 2 builds. The probe also correctly picked up that `HDMI-1` is absent now
that the laptop is away from the external monitor, proving it reads live state rather than a
cached assumption.

### Phase 2 — The look

Component library and the Dynamic Island top-bar indicator. Charger-connected animation,
connection state, battery ring. Quick Settings integration. Fold in `roomcontrol`.

This is deliberately early. It is what you see a hundred times a day, it sets the visual
language, and it is the reason the project exists rather than using GSConnect.

**Exit criteria:** GSConnect disabled permanently. The indicator is your daily driver for
battery and connection state.

### Phase 3 — Daily drivers

Clipboard history + sync (and disable Clipboard Indicator). Notification sync with the
threaded view. File transfer with queue and progress. Media metadata and transport control.
Browser extension for real player volume and seek — **built 2026-08-22 in `browser/`**, and it
turned out to be per-*tab* players and per-tab volume, which MPRIS cannot express at all. See
`browser/README.md`.

**Exit criteria:** you no longer miss anything GSConnect did.

### Phase 4 — Automation

Full automation API over D-Bus and HTTP. ESP8266 integration with the daemon as auth
boundary. HyperHDR priority-based effects. Profiles engine with the Movie/Work interlocks.
Proximity lock. Focus sync. Alarm/wake sync tied to the ESP.

**Added: overlay networking for the subnet-isolation case (§2.1).** Observed live on a corporate
network — phone and laptop on different subnets, mutually unreachable, 100% packet loss. The
plan's stated fallback of "explicit pairing by address" **does not help there: there is no route
at all**, so no address works. USB sidesteps it when a cable is present, but "phone on cellular,
laptop on a café network" is the same topology with no cable available, and nothing currently
covers it.

Tailscale's free tier handles this at no cost; Headscale self-hosts if a third party is
unwelcome. Its interface carries no broadcast, so discovery over it needs explicit peer
addressing — which is the same mechanism the control plane already needs as a fallback, so the
two compose cleanly rather than adding a second code path. Promoted from "consider later" to a
Phase 4 deliverable.

**Exit criteria:** a profile switch dims the room lights, sets HyperHDR, and changes phone
ringer mode in one action.

### Phase 5 — Streaming

USB tethering transport promotion. Phone→laptop mirroring. Webcam mode via v4l2loopback.
Virtual input over `RemoteDesktop`. Then laptop→phone mirroring and phone-as-second-monitor
via `RecordVirtual`.

**Exit criteria:** scrcpy and DroidCam uninstalled.

### Phase 6 — Long tail

Document scanner. Photo stream. A2DP sink. Sticky notes and todo. SMS and OTP. Answer-call.
Compute offloading. Universal search. Voice memo transcription. LLM automation composer last,
since it is the weakest and most likely to be cut.

### Phase 7 — Orbit Node: lighting (new, from `ORBIT.md` §6.4)

ESP32-C3 firmware replacing WLED, plus the daemon-side ambient engine.

Order matters here, because each step de-risks the next:
1. **Node protocol + LED output only.** Get pixels moving under Orbit's own protocol before adding
   sensors. This is the step that retires the WLED/HyperHDR starvation problem (§1.8).
2. **Daemon-side ambient engine** — screen-region-aware mapping, smoothing, colour science.
   Reuses the screencast the daemon already runs; do not add a second capture.
3. **Source-mode FFT** from PipeWire, split L/R to the screen-edge strips, ~60 fps, a few dozen
   bytes per frame. Cheap, and far more accurate than a mic listening to speakers.
4. **Notification lighting** composited over the ambient layer, and beat-synced indicator
   animation sharing the same beat clock.
5. **Retire HyperHDR** only once the Node surpasses it. Until then it stays, and every GPU
   measurement must be taken with it running (it is a permanent 20 fps screencast consumer).

**Exit criteria:** ambient lighting reacts to screen content with no WLED in the path, and the
HTTP-starvation failure mode is gone.

### Phase 8 — Orbit Node: sensing, control and voice (new)

1. **Rotary encoder** + context-aware function + the on-screen dial overlay (Shell extension,
   reusing the Phase 2 component library). LED fallback when the laptop is asleep.
2. **Room-mode mic** — on-node energy/FFT for self-contained audio-reactive lighting, plus
   transient (clap) detection, which is cheap and works with everything else off.
3. **Ambient noise level** published as an automation input.
4. **Voice, last** — node-side wake word + rolling pre-roll buffer, audio streamed only during an
   utterance, `faster-whisper base int8` resident in the daemon, **direct intent matching rather
   than the LLM** (§9a.2), reply via `espeak-ng`.

**Exit criteria:** the knob changes function with profile and draws its overlay; a spoken command
from ~1.5 m executes in under ~3 s.

⚠️ Watch the single-core budget on the C3 throughout (§9a.1). If on-node DSP and wake word
together overrun, move the wake word to the laptop and have the node stream on a
transient/threshold trigger instead — worse for privacy framing, but honest about the hardware.

---

## 8. Prerequisites and unresolved unknowns

### 8.1 Must resolve before the phase they gate

Status as of Phase 0 (2026-08-14). Detail and evidence in `PHASE0_RESULTS.md`.

| # | Unknown | Gates | Status |
|---|---|---|---|
| 1 | Does v4l2loopback actually load? | Webcam (Phase 5) | ✅ **RESOLVED — loads, and proven end to end.** MOK enrollment was impossible (broken Down key, no external keyboard works in UEFI pre-boot, no touchpad in MokManager, this shim ignores `End`/`Home`), so **Secure Boot was disabled in BIOS**. `lockdown: [none]`, module auto-loads at boot, `systemd-modules-load` no longer fails. Wrote frames in via `v4l2sink` and read them back via `v4l2src` at 640×480 and 1280×720. **Pinned to `/dev/video9`** (`video_nr=9`) so it stops hijacking `/dev/video0`. Safe to disable SB here: no LUKS, no TPM unseal, no dual-boot. |
| 2 | USB tethering throughput/latency | **All of Phase 5, and the transport design in Phase 1** | 🔴 **STILL OPEN — the top blocker.** Needs a phone tap (Settings → Connections → Mobile Hotspot and Tethering → USB tethering). Harness written and ready: `tools/measure-tethering.sh` (one command, auto-detects the interface, compares against RECON §7.5 baselines). |
| 3 | Mutter `RecordVirtual` end to end | Second-monitor (Phase 5) | ✅ **RESOLVED — works.** Virtual monitor created (`Meta-0`, MetaVendor), streamed, torn down cleanly. Consumer picks the resolution incl. **720×1600**. Must not specify `framerate` in caps. See §1.5. |
| 4 | A2DP sink in practice | A2DP feature (Phase 6) | 🔴 Still open — needs the phone paired over Bluetooth (a phone tap). Adapter already advertises `Audio Sink (0000110b)` and all codecs are present. |
| 5 | Notification Policy Access grantable? | Focus sync (Phase 4) | 🔴 Still open — phone tap. ADB went `unauthorized` mid-session. |
| 6 | Usage stats access grantable? | Screen time dashboard | 🔴 Still open — phone tap. |
| 7 | Accessibility service grantable? | Some input paths | 🔴 Still open — phone tap. ⚠️ **Android 13 Restricted Settings**: a sideloaded APK is blocked from notification-listener and accessibility toggles until App info → ⋮ → Allow restricted settings. No ADB needed, but confusing. **Build a first-run onboarding flow with screenshots.** KDE Connect's listener is enabled here, so the path works. |
| 8 | Real sustained phone encoder throughput | Mirroring quality targets | 🔴 Still open — needs a MediaCodec test app, and gated on item 2 anyway. |
| 9 | Why did the camera get "disabled by policy"? | Scanner + webcam reliability | 🔴 Still open, unexplained. Knox Guard (`com.samsung.android.kgclient`) holds `disable-camera`, currently false. Watch for recurrence. |
| 10 | Why is `wlp1s0` unavailable? | Laptop-as-AP as a fix for the Wi-Fi ceiling | ✅ **RESOLVED — `rfkill` soft block.** `phy0: Wireless LAN — Soft blocked: yes, Hard blocked: no`. The card is an **Intel Wireless 8265/8275, dual-band AC** — 5 GHz capable. `dmesg` shows it previously associated to `<home-ssid>`, suffered `missed beacons exceeds threshold`, then deauthenticated "by local choice", i.e. it was turned off deliberately. Reversible with `rfkill unblock wifi`. **This makes §2.3's 🔓 trigger a live option** — see the note below. |
| 11 | What holds the 2 `uinput` references? | Nothing critical, but worth knowing | ✅ **RESOLVED — `keyd`** (pid 790, two write fds, publishes `keyd virtual keyboard` + `keyd virtual pointer`). See §1.6. |
| 12 | **NEW** — can pipewire-rs build here? | Phase 1 daemon | ✅ Resolved: crates.io 0.8 **cannot**, git 0.10 **can**. See §1.2. |
| 13 | **NEW** — does the phone support 5 GHz? | Whether §2.3's 🔓 trigger is reachable | ✅ **RESOLVED — yes.** User-confirmed the phone can connect to 5 GHz networks; `<home-ssid>` simply has no 5 GHz radio. So both halves of the link are 5 GHz-capable and the trigger is genuinely reachable. |
| 2 | USB tethering throughput/latency | Phase 5 + Phase 1 transport | ✅ **RESOLVED** — 157.6 Mbps, 0.771 ms, 0% loss. See §2.1. |

**🔓 Re-assessment of the 5 GHz trigger (§2.3) — it is a live option, not a dead end.**
Both halves are capable: the laptop has an Intel 8265 dual-band AC card (merely `rfkill`
soft-blocked, one command to restore) and the phone can join 5 GHz networks. The only
missing piece is a 5 GHz AP — `<home-ssid>` is 2.4 GHz-only, which is the entire cause of the
13 Mbps / 237 ms ceiling.

This is **not** urgent: USB tethering already clears every threshold by 20–65×, so nothing
is blocked on it. It is a comfort upgrade (mirroring without a cable), correctly deferred.
The important consequence is architectural, and it is the reason §2.3 specifies a *probe*
rather than a hardcoded rule: when a 5 GHz AP eventually appears, the link probe measures
the better link and Wi-Fi mirroring enables itself with **no code change**. Keep it that way.

### 8.2 Toolchain — ✅ INSTALLED in Phase 0

All installed 2026-08-14. `dnf` transaction: 48 packages, ~370 MB.

```
java-25-openjdk-devel  gtk4-devel  libadwaita-devel  meson  cmake  clang
gstreamer1-devel  gstreamer1-plugins-base-devel  libva-devel  libevdev-devel
libportal-devel  libportal-gtk4-devel  tesseract  iperf3  v4l-utils
```

Verified afterwards: `pkg-config` now resolves `gtk4 4.22.4`, `libadwaita-1 1.9.3`,
`gstreamer-1.0 1.28.6`, `libva 1.23.0`, `libevdev 1.13.6`, `libportal 0.10.0`; and
`javac / meson / cmake / clang / tesseract / iperf3 / v4l2-ctl` are all on `PATH`.

❌ **CORRECTION — Fedora 44 ships only JDK 25.** `java-17-openjdk-devel` and
`java-21-openjdk-devel` do not exist in any enabled repo. The project targets AGP 8.5.2 /
Kotlin 2.0.20 / `jvmTarget 17`, which **JDK 25 cannot build**. Also, the `gradle` package
available from `terra` is **9.7.0**, far too new for AGP 8.5.2.

**Resolved as follows (both outside dnf, both user-local):**

| Need | Installed | Location |
|---|---|---|
| JDK for the Android build | **Temurin 21.0.12+8** | `~/.local/jdk/jdk-21.0.12+8` |
| Gradle matching AGP 8.5.2 | **8.9** (also the version already in `.gradle/8.9`) | `~/.local/gradle/gradle-8.9` |

The Gradle **wrapper is now generated** in `android-app/` (`gradlew`,
`gradle/wrapper/gradle-wrapper.{jar,properties}` → `gradle-8.9-bin.zip`), so future builds
need only the wrapper plus a JDK 21.

✅ **Android app builds.** A genuine `clean assembleDebug` (24 tasks executed, not cached)
produced `app/build/outputs/apk/debug/app-debug.apk`, 18.7 MB. Build command:

```bash
cd android-app
JAVA_HOME=~/.local/jdk/jdk-21.0.12+8 \
ANDROID_HOME=~/android-sdk ANDROID_SDK_ROOT=~/android-sdk \
./gradlew assembleDebug
```

Android SDK still has only `android-34` + `build-tools 34.0.0`. That is sufficient for the
current app (`compileSdk`/`targetSdk` 34) but **targeting 35+ will need new platform and
build-tools**, and per §5.6/§8.1 item 7 the FGS-type tightening in API 34/35 is a reason to
move up. `ANDROID_HOME`/`ANDROID_SDK_ROOT` remain unset in the shell profile — set them or
keep passing them per-invocation.

✅ **Rust daemon core builds** — see §1.2 for the pipewire-rs correction. Spike in
`daemon-skeleton/`, runs and reads live Mutter properties.

**Already present and sufficient:** rustc/cargo 1.95, `pipewire-devel`, `dbus-devel`,
`systemd-devel`, `openssl-devel`, gcc 16.1.1, ninja, pkg-config, gjs 1.88.1, Node 22,
Python 3.14.

### 8.3 Extensions to disable

| Extension | When | Why |
|---|---|---|
| `gsconnect@andyholmes.github.io` | During every wire-compat test; permanently after Phase 2 | Holds UDP 1716. ⚠️ **Disabling the extension is not enough** — also stop+mask `org.gnome.Shell.Extensions.GSConnect.service`. Use `tools/gsconnect-toggle.sh` (§1.3). |
| `clipboard-indicator@tudmotu.com` | When clipboard history goes live (Phase 3) | Selection race, feedback loops |
| `vertical-workspaces@G-dH.github.com` | Keep disabled | Severe conflict if re-enabled |

`tools/clean-profile.sh enter|exit` disables everything except a keep-list and restores the
exact saved set (verified byte-identical). `tools/clean-profile.sh list` prints the current
enabled set annotated with each extension's conflict risk.

---

## 9. Risk register

| Risk | Severity | Mitigation |
|---|---|---|
| **Wi-Fi ceiling makes half the ambitious features USB-only** | High, confirmed | Transport abstraction with link probing (§2.3). 🔓 **Downgraded in Phase 0:** the laptop's radio is fine (Intel 8265 dual-band AC, merely `rfkill` soft-blocked), but the *phone's* radio is the binding constraint and is probably 2.4 GHz-only. Settle §8.1 item 13 **before** buying a router. |
| **`pipewire-rs` 0.8 does not build against PipeWire 1.6.8** | Medium, confirmed | Pin the git crate (0.10.0). Record the commit for reproducibility. Fallback: `gstreamer-rs` + `pipewiresrc`, already proven here. (§1.2) |
| **HyperHDR is already a full-time screencast consumer** | Medium, new | Its grabber runs `PIPEWIRE_SYSTEM:auto` at 20 fps continuously. Our mirroring adds a second consumer on the same UHD 620. Measure both together in the performance matrix (§4); do not benchmark against an idle GPU. |
| **`keyd` remaps are bypassed by phone-as-keyboard** | Medium, new | `keyd` grabs the physical keyboards and re-emits through its own virtual devices; `RemoteDesktop` injects **directly into Mutter**, downstream of that. So a key typed from the phone behaves differently from the same key on the laptop. This machine's `/etc/keyd/default.conf` remaps the entire arrow cluster (`rightcontrol = down`, `slash = up`, `compose = left`, …) because the physical arrow keys are damaged — so the divergence is guaranteed, not hypothetical. **Decide deliberately**: replicate keyd's map in the daemon, or document the asymmetry. Do not discover it as a bug. |
| **Re-enabling Secure Boot silently breaks phone-as-webcam** | Medium, latent | Secure Boot is now **off**, which is the only reason `v4l2loopback` loads. If it is ever re-enabled in BIOS — by a firmware update, a repair, or curiosity — the module stops loading and the webcam feature fails with **no obvious cause**. The akmods key is still at `/etc/pki/akmods/certs/public_key.der`, so the fix is MOK enrollment — but that requires a working **Down arrow key at the pre-boot screen**, which this laptop does not have (`keyd` is a Linux daemon and does not exist yet at that point). Capability probe should surface `lockdown` state explicitly so the daemon can *say* why the webcam is unavailable. |
| GRUB and MOK Manager have no working Down key | Low, physical | Same root cause: `keyd` runs after boot. Any pre-boot menu navigation is one-directional (Up works, Down does not). Relevant if a kernel ever needs selecting in an emergency. |
| **Phone RAM/storage kills the service routinely** | High, confirmed | Design for being killed (§3.4). Free storage now. |
| ~~Thermal throttling during sustained encode~~ | **Low, measured** | ✅ **Downgraded in Phase 1.0.** 180 s at 720×1600@30 showed *zero* fps decay and +0.7 °C battery. Still open for loads above 30 fps or above ~4 Mbps, which were not reached. |
| Shell extension conflicts (`blur-my-shell`, `just-perfection`, `desktop-cube`) | Medium | Thin extension. Clean-profile test script. Check `just-perfection` first on any invisible-widget bug. |
| Laptop already swapping (10.5 GiB used, 2.1 GiB zram in use) | Medium | Budget daemon memory explicitly. The LLM and video encode cannot both be resident. |
| Knox Guard holds `disable-camera` and something exercised camera policy today | Medium, unexplained | Watch for recurrence. Do not build the scanner as the only camera path. |
| Banking apps break with dev mode on | Medium, known | Nothing ships depending on ADB (§1.10). Toggle off when needed. |
| Android 13 Restricted Settings confuses first-run | Medium | Explicit onboarding flow with screenshots |
| `FLAG_SECURE` content renders black in mirroring | Low, expected | Detect and show a placeholder rather than a black rectangle |
| Mutter private interfaces change between GNOME releases | Low-Medium | `ScreenCast` is Version 4, `RemoteDesktop` Version 1 — pin and check at runtime |
| DroidCam's own module fights v4l2loopback for `/dev/video*` | Low | Remove DroidCam once webcam mode works |
| ESP8266 relay inrush from concurrent actions | Low but physical | Respect `staggerDs`. Never fire relays concurrently from the API. |

---

## 9a. Scope expansion — `ORBIT.md` (2026-08-14)

`ORBIT.md` adds a fifth component and three new capability areas that this plan did not cover.
Recorded here with the feasibility work already done, so the two documents do not diverge.

### 9a.1 New component: Orbit Node (ESP32-C3)

Custom firmware replacing WLED, driving addressable strips, an INMP441-class I2S microphone and
a rotary encoder, speaking one protocol to the daemon. The motivation is sound and matches a
Phase 0 measurement: **WLED's HTTP API stops responding entirely while HyperHDR streams to it**
(observed live — TCP 80 accepts, zero bytes for 15 s). One protocol carrying both control and
pixels removes that starvation permanently.

⚠️ **Costs to go in with eyes open**, none of them blocking:
- Replacing WLED loses its mature effects engine, web UI, and OTA update path. That is real work
  to re-earn, not a free swap.
- The ESP32-C3 is a **single 160 MHz RISC-V core** already driving LEDs (RMT), Wi-Fi, I2S capture,
  and encoder interrupts. Adding FFT *and* wake-word detection to that core is the tightest budget
  in the project. Scope the on-node DSP deliberately; §3's "the laptop does the work" applies here
  as much as to the phone.
- Verify peripheral/pin availability on the Super Mini before committing to the pinout — RMT + I2S
  + encoder interrupts on a C3 is close to the limit.

### 9a.2 Voice pipeline — measured, and one design change needed

Benchmarked on this laptop with a 4.67 s synthetic utterance ("Orbit, turn on the room lights and
set the ambient mode to movie"):

| Engine | Model | Load | Inference | Real-time factor |
|---|---|---|---|---|
| openai-whisper (PyTorch fp32) | `small` | 15.0 s | 10.87 s | 2.33× — unusable |
| **faster-whisper (CTranslate2 int8)** | **`base`** | 18.7 s | **3.74 s** | **0.80× — faster than realtime** |
| faster-whisper (CTranslate2 int8) | `small` | 48.5 s | 10.03 s | 2.15× |

**Decisions this forces:**

1. **Use `faster-whisper` `base` with `int8` and `beam_size=1`.** It is the only configuration that
   beats realtime on this CPU. `openai-whisper` is already installed but is 3× slower for the same
   model class — do not use it. Both `small.pt` and `medium.pt` are cached locally (1.9 GB); neither
   is fast enough for interactive use.
2. **Keep the model resident in the daemon.** Cold load is 18.7 s, which would dominate every
   interaction. Budget ~150 MB permanent RSS for `base` int8 and record it in the performance
   matrix (§4) — this is a standing cost, not a per-use one.
3. ❗ **Take the LLM out of the voice path.** `ORBIT.md` §6.4 routes transcribed text to the LLM,
   then replies via TTS. With CPU-only inference at ~5–10 tok/s (RISK 8), that adds 10–20 s on top
   of transcription, making a voice command a 15–25 s round trip. Instead:
   - **Voice commands → direct intent matching** (keyword/grammar against the automation
     vocabulary). Transcribe → match → act. ~2–3 s end to end, which is usable.
   - **LLM → the automation composer only** (§6.3), where it is already async and reviewable.
   This preserves `ORBIT.md`'s own "two tools, two jobs" principle and extends it: VC-02 for
   instant fixed commands, Whisper + intent matching for spoken commands, LLM for authoring
   automations offline. Nothing interactive waits on the LLM.
4. **Accuracy note:** `base` mis-heard the wake word ("Orbit" → "it") and "movie" → "move". The
   wake word does not matter — per `ORBIT.md` the **node** detects it and Whisper only ever sees
   the command after it fires. But command-word confusion does matter, which is a second argument
   for constrained intent matching over free-text interpretation.
5. **TTS is already available**: `espeak-ng` 1.52 and `spd-say` are installed. Robotic but instant
   and free. `piper` is not packaged for Fedora 44 — it would need a manual install if better
   quality is wanted.

### 9a.3 New transport candidate confirmed: laptop-as-AP

`iw list` reports the Intel 8265 supports **`AP` and `AP/VLAN`** interface modes, and the radio
is currently unblocked and associated at 5 GHz (866.7 Mbps, 802.11ac 80 MHz 2×2). So
laptop-as-AP is **capable, not merely hoped for** — and it needs no router purchase.

This is now the most promising untested transport, because it fixes the actual bottleneck: the
phone's 802.11n 1×1 radio would associate to a *clean, uncontended 5 GHz AP one metre away*
rather than a congested 2.4 GHz channel. Worth testing before buying anything. Caveat: concurrent
AP + station on one radio is limited on iwlwifi, but the laptop is normally on ethernet at the
desk, so AP-only operation is acceptable there.

### 9a.4 A2DP sink — ready, pending one phone action

Roles verified correct: the phone advertises `Audio Source (0000110a)`, the laptop adapter
advertises `Audio Sink (0000110b)`, and the two are paired and trusted. Not yet *connected*, and
no `bluez_card.*` appears in PipeWire until it is. **Needs the phone to connect over Bluetooth and
play audio** — then §8.1 item 4 closes.

Worth noting why this matters beyond "laptop as speaker": per `ORBIT.md` §6.4, once phone audio
arrives via A2DP the laptop sees it as an ordinary PipeWire stream and can run the same FFT and
beat detection it runs on its own output. Phone-audio-reactive lighting therefore costs nothing
extra — it falls out of source mode for free.

### 9a.5 Everything else in ORBIT.md

Absorbed without objection: cross-device drop zone, presence-based return automation,
battery-aware degradation, per-content-type ambient, notification lighting composited over
ambient, beat-synced desktop animation, transient (clap) detection, ambient-noise-as-signal,
source-mode FFT on the laptop, context-aware encoder with on-screen dial overlay, LED fallback
when the laptop sleeps, and the interface catalogue in §6.5. None of these conflict with a
measured constraint.

The audio DSP work (FFT at ~60 fps from PipeWire, split L/R, beat detection) is cheap on this
CPU and belongs in the daemon, consistent with §3.

---

## 10. Open questions

### ✅ Resolved 2026-08-14

1. **Name — `Orbit`.** All derived identifiers are fixed and load-bearing; four components bind
   to them, so treat them as API:

   | Thing | Value |
   |---|---|
   | D-Bus name / path / interface | `dev.orbit.Daemon` / `/dev/orbit/Daemon` / `dev.orbit.Daemon1` |
   | systemd user unit | `orbit-daemon.service` |
   | Binaries | `orbitd`, `orbitctl` |
   | GNOME extension | `orbit@rohit.local` |
   | Android app id | `dev.orbit.companion` |
   | HTTP automation API | `127.0.0.1:1799` (>1024 per §5.2; just above KDE Connect's 1714–1764 so the two never collide) |

6 + 7. **Repo layout — monorepo, firmware as a sibling.** Done; see `README.md`. `.gitignore`
   written (the ~1.3 GB of `daemon/target/` was the motivation). Existing ESP sketches moved to
   `firmware/{nodemcu,arduino,vc02}/`, docs to `docs/`, the old Android app parked in
   `legacy/roomcontrol-android/` pending question 3. **No git repo initialised yet** — deliberately
   left to you, since the first commit is yours to shape.

### Still open

2. **Android app framework.** Kotlin + Jetpack Compose is the obvious default given the
   existing `com.rohit.roomcontrol` is Kotlin and already uses Compose, but confirm.
3. ~~**Does `com.rohit.roomcontrol` merge into the new phone app?**~~ **Decided 2026-08-21: yes.**
   The user confirmed it outright — "its a definite yes btw" — so this is no longer a question and the
   copy in `legacy/` is a source to merge from rather than something parked pending a decision. The same
   argument that settled `roomcontrol@rohit.local` merging into the extension applies here, and it is now
   settled the same way. Not yet done; see `docs/WORK_IN_PROGRESS.md`.
4. **Should the daemon own scheduling** rather than the ESP8266's 10 EEPROM slots? The daemon
   has a real clock and no EEPROM wear, and the ESP becomes a pure actuator. Worth deciding
   before building the automation API.
5. **Protocol divergence point.** At what phase do we stop caring about KDE Connect
   compatibility?
8. **Should Orbit start HyperHDR?** It has no autostart entry and no systemd unit — it was being
   run by hand, so it did not survive the Phase 0 reboots and ambient lighting now reads
   unavailable. Either add a user unit for it, or have Orbit launch it on demand, or accept that
   the capability comes and goes. Currently the daemon just reports it honestly.

---

## Appendix — key addresses and identifiers

| Thing | Value |
|---|---|
| Laptop | `192.168.1.101`, MAC `de:ad:be:ef:00:09`, `enp0s31f6` |
| Phone (Wi-Fi) | `192.168.1.100`, device `R9ZT500GT7L` |
| ESP8266 NodeMCU | `192.168.1.20:80`, static, mDNS `_http._tcp` |
| ESP32-C3 WLED | `192.168.1.30` — **do not address directly** |
| HyperHDR JSON API | `127.0.0.1:19444` — no auth (`localApiAuth:false`) |
| HyperHDR HTTP/WS | `127.0.0.1:8090` (HTTPS 8092) |
| HyperHDR flatbuffers | `127.0.0.1:19400` — raw frame input |
| KDE Connect ports | 1714–1764 TCP+UDP, already open in firewalld |
| Occupied | UDP 1716 (GSConnect), TCP 19444/19400/8090/8092 (HyperHDR) |
| Android SDK | `/home/rohi-s/android-sdk` |
| ESP action vocabulary | 27 actions, ID 0 = WoL, 1–3 on, 5–7 off, 4/8/9 dim, 10–14 fan, 15–26 AC |
