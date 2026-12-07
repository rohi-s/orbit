# RECON — Phone/Laptop Integration Project

**Recon date:** 2026-08-13
**Machine:** HP EliteBook 840 G5 (`rohi-s`), Fedora Linux 44 Workstation
**Phone:** Samsung Galaxy A03 (SM-A035F), Android 13
**Method:** read-only inspection only. No packages installed, no configs modified, no
modules loaded, no state changed. The one exception is that `adb devices` started the
local adb daemon (`tcp:5037`), which was implicit in the request to inventory the phone
over ADB.

Everything below was measured on *this* hardware unless explicitly labelled as inferred.
Where I could not prove something without changing state, it is called out in
[§8 Unknowns](#8-what-i-could-not-determine) with the exact command to settle it.

---

## 1. Executive summary — blockers and risks

Ordered by how much project scope they threaten.

### BLOCKER 1 — Secure Boot will reject v4l2loopback (phone-as-webcam)

This is the most important finding in the report, and it is not the failure I expected.

The package situation is perfect: `akmod-v4l2loopback-0.15.4` plus prebuilt
`kmod-v4l2loopback` for **all three** installed kernels including the running one. RPM
Fusion free/nonfree are enabled. `akmods` is installed. The module file exists and is
signed.

The problem is *who* signed it:

| Fact | Value |
|---|---|
| Secure Boot | **enabled** (`mokutil --sb-state` → `SecureBoot enabled`) |
| `bootctl status` | `✗ Enroll SecureBoot keys` |
| v4l2loopback signer | `rohi-s_1777987651_c934f013` (local akmods key) |
| Keys enrolled in MOK | **exactly 1** — `CN=fedoraca` (Fedora Secure Boot CA) |
| v4l2loopback currently loaded | **no** |

The akmods local signing key is **not enrolled in MOK**. Under Secure Boot the kernel
runs in lockdown/integrity mode and enforces module signature verification, so a module
signed by an untrusted key is rejected with `Key was rejected by service`
(`-EKEYREJECTED`). Every out-of-tree module on this machine is affected — v4l2loopback
today, and anything else you might add later.

**Inferred, not proven.** You declined the `modprobe` test, so I have not seen the actual
rejection. The chain of evidence is strong but circumstantial. Note one contrary data
point: DroidCam is installed (`/usr/local/bin/droidcam`, `/opt/droidcam-uninstall`), and
DroidCam needs a v4l2loopback-style module. If DroidCam has ever actually worked on this
machine, something about the above is wrong and worth understanding.

**Fix is cheap and one-time:**
```
sudo mokutil --import /etc/pki/akmods/certs/public_key.der   # prompts for a one-time password
sudo reboot                                                  # enroll in MOK Manager at boot
```
Then `sudo modprobe v4l2loopback` should succeed and keep succeeding across kernel
updates, because akmods rebuilds and re-signs with the now-trusted key on each new
kernel. (`/etc/pki/akmods/certs/` is mode 0750 root:akmods, so I could not read the exact
filename — verify it before running.)

**Verify first, before writing any webcam code.** It is a 10-minute check that de-risks a
whole feature.

### BLOCKER 2 — Wi-Fi cannot carry screen mirroring. USB is the only viable transport.

Measured, not theorised. This is the hard ceiling on the most ambitious features.

| Metric | Value |
|---|---|
| Phone Wi-Fi band | 2.4 GHz only — 2417 MHz (ch 2) |
| Wi-Fi standard | 4 (802.11n) |
| RSSI | −66 dBm |
| **Tx link speed** | **13 Mbps** (max supported 150) |
| Rx link speed | 52 Mbps |
| Tx retries | 29 retried vs 15 successful |
| Latency, cold | avg **2063 ms**, max 3541 ms, 10% loss |
| Latency, warm (60 pkts @ 0.1 s) | min 2.1 ms, **avg 237 ms**, max 1004 ms, 3.3% loss + duplicates |

The link *can* do 2.1 ms, so the radio and path are fine in principle. The 237 ms average
and the duplicates are Android Wi-Fi power-save plus a congested/weak 2.4 GHz channel.
You accepted this as the current reality, so treat it as a fixed constraint rather than
something to fix.

Consequences, taken seriously:

- **Screen mirroring in either direction is not viable over this Wi-Fi.** 720×1600 H.264
  at watchable quality needs 4–8 Mbps sustained with low jitter. You have ~13 Mbps
  nominal Tx, 3% loss, and second-scale latency spikes.
- **Low-latency virtual input over Wi-Fi is not viable.** 237 ms average with 1 s spikes
  is far past the ~50 ms where remote input stops feeling attached to your hand.
- Clipboard sync, notification sync, media metadata, automation calls — all fine. These
  are small, bursty, latency-tolerant payloads.

**USB is dramatically better and is available without ADB.** Measured over the existing
USB link (phone is on a **USB 2.0 480M** bus — Bus 001; the machine also has a 5000M bus,
but the A03 is a USB 2.0 device so 480M is its ceiling regardless of which port you use):

| Test | Result |
|---|---|
| `adb pull` 3.9 MB file, 3 runs | 33.5 / 35.3 / 35.4 MB/s |
| `adb exec-out` sustained 100 MB stream | 5.24 s → **~19 MB/s ≈ 152 Mbps** |

That is 12–25× the Wi-Fi Tx rate. The shipping path for this without ADB is **USB
tethering**, which the user enables in Settings — a user-grantable action requiring no ADB
or Shizuku. The phone then appears as a network interface on the laptop and you get a fast,
low-jitter IP link over the same cable that is charging it.

**Design consequence: make the transport pluggable from day one.** Discovery and control
over UDP/TCP on Wi-Fi (KDE Connect–compatible); bulk and latency-sensitive streams
(mirroring, input, webcam frames) over USB tethering when the cable is present, degrading
to "unavailable" rather than "bad" on Wi-Fi alone. Do not build mirroring assuming Wi-Fi
and hope to optimise later — the numbers say it will never work here.

I did **not** measure USB tethering throughput directly (it changes phone network state and
you declined). It is the single highest-value number still missing.

### BLOCKER 3 — Phone is severely resource-constrained, worse than "not powerful"

Your instinct to put heavy work on the laptop is correct, and the margin is thinner than
you may think.

| Metric | Value |
|---|---|
| SoC | Unisoc T606 (`ro.soc.model` reports T616), 8× ARM Cortex-A75/A55, Mali GPU |
| **RAM total** | **2,608,792 kB ≈ 2.49 GiB** (a "3 GB" device) |
| RAM free / available | **90 MB free**, 703 MB available |
| **Storage free** | **1.3 GB of 22 GB — 94% full** |
| Display | 720×1600, **60 Hz only**, LCD |
| Battery | health `2` (GOOD), level 98%, 34.4 °C, charging at 762 mA |

Two hard consequences:

1. **Your foreground service will be killed.** With 90 MB free and 703 MB available,
   Android's low-memory killer will reap background/foreground services aggressively. The
   companion app must treat being killed as the normal case: persist all state, restart
   cleanly, re-establish sessions idempotently. Never hold unsaved state in memory.
2. **1.3 GB free storage is a practical development blocker.** Dev builds, capture
   buffers, and scanner images all need room. Free space before you start.

Also note the display is **60 Hz and LCD** (`ro.sf.lcd_density`, `has_HDR_display=false`,
`has_wide_color_display=false`, max 500 nits). Don't design 120 Hz animations, don't
design for OLED blacks, and don't assume HDR anywhere.

### BLOCKER 4 — No gyroscope and no magnetometer. Confirmed.

You were right, and it is worse than just the gyro. Full sensor complement:

| Present | Absent |
|---|---|
| accelerometer (`mc3416s`, 3.12–200 Hz, wake-capable) | **gyroscope** |
| light (`tmd2712`) | **magnetometer / compass** |
| **proximity** (`tmd2712`, wake-capable) | barometer |
| step detector + step counter | rotation vector / game rotation vector |
| significant motion, tilt detector | gravity, linear acceleration |
| stationary detect, motion detect | |
| Samsung device_orientation, face up/down, SAR grip | |

`pm list features` confirms only `sensor.accelerometer`, `sensor.light`,
`sensor.proximity`, `sensor.stepcounter`, `sensor.stepdetector`. Sensor service reports
**"9-axis fusion disabled"**.

Dead on arrival: air-mouse / phone-as-pointer, compass or heading features, 3D orientation,
anything gesture-based needing rotation.

Still fine: **proximity lock works** — the proximity sensor exists and is wake-capable,
which is exactly what that feature needs. Shake/tap/flip gestures work off the 200 Hz
accelerometer. `stationary_detect` and `significant_motion` are wake-up one-shots, ideal
for cheap "user picked the phone up" triggers without polling.

### RISK 5 — Camera is `LIMITED` level: no manual ISO / exposure / WB / focus

Relevant to the document scanner. All camera devices report:

```
android.info.supportedHardwareLevel = LIMITED
android.request.availableCapabilities = [BACKWARD_COMPATIBLE, BURST_CAPTURE,
                                         CONSTRAINED_HIGH_SPEED_VIDEO]
```

`MANUAL_SENSOR`, `MANUAL_POST_PROCESSING` and `RAW` are all **absent**. So despite the
metadata advertising `sensitivityRange [50, 10000]` and
`exposureTimeRange [100000, 200000000]` ns, you **cannot** set `SENSOR_SENSITIVITY`,
`SENSOR_EXPOSURE_TIME`, `LENS_FOCUS_DISTANCE`, or `COLOR_CORRECTION_GAINS` via
`CaptureRequest`, and you cannot get RAW/DNG.

What you *do* get, and should build the scanner on: auto exposure with **AE compensation**,
**AE/AWB lock** (the important one — lock, then let the user reframe), AF regions for
tap-to-focus, torch control, and full-resolution JPEG burst.

Cameras (2 logical exposed to camera2; 5 physical characteristic blocks in dumpsys):

| Camera | Active array | ISO range |
|---|---|---|
| Back main | 4000×3000 (12 MP) | 50–10000 |
| Front | 2576×1932 (5 MP) | 50–3328 |
| Aux (macro/depth) ×2 | 1600×1200 (2 MP) | 50–3328 |

FPS ranges (partial — dumpsys truncated my capture): back exposed `[10,10] [5,15] [15,15]
[5,20] [20,20] [5,24]` of 10 total ranges; front `[5,15] [15,15] [5,20] [20,20] [5,30]
[15,30]` of 8. Back main may top out at 24 fps; unconfirmed.

Since "the laptop does all processing" was already your design, this is a constraint on
capture control, not an architectural problem. Lock AE/AWB, shoot max-res JPEG, ship to
laptop, dewarp/threshold/OCR there.

### RISK 6 — Knox Guard is an enrolled device admin, and something exercised camera policy

Worth understanding before you build on this device.

```
persist.sys.knox.device_owner = true
knox.kg.state = Completed
Enabled Device Admins (User 0):
  com.samsung.android.kgclient/.agent.KGDeviceAdminReceiver
    policies: wipe-data, reset-password, limit-password, watch-login,
              force-lock, expire-password, encrypted-storage, disable-camera
    disableCamera = false
```

Knox Guard (`kgclient`) is a carrier/retail financing lock agent. It holds **wipe-data**
and **disable-camera** powers. Right now nothing is actively restricted (`disableCamera=false`,
no global/local device-policy restrictions in `dumpsys user`).

But the camera service event log shows, today at 09:40:36:

```
REJECT device 0 client for package com.sec.android.app.camera,
  reason: 'Camera "0" disabled by policy'
```

Something did enforce a camera policy today. I cannot explain it from read-only data — it
could be Knox, Samsung's privacy camera toggle, or a Secure Folder interaction. **Flagging
it unexplained rather than guessing.** If your scanner or webcam feature intermittently
loses camera access, this is the first place to look.

### RISK 7 — Laptop is under memory pressure right now, and ethernet is at 100 Mb/s

| Metric | Value |
|---|---|
| RAM total | 15.8 GiB |
| RAM used / available | **10.5 GiB used, ~5.3 GiB available**, 654 MB free |
| zram swap | 15.5 GiB total, **2.1 GiB already in use** |
| Disk free on `/` | 87 GB of 236 GB — comfortable |
| **Ethernet link** | `enp0s31f6` @ **100 Mb/s** full duplex |

Two things:

- The machine is already swapping with Firefox, Chrome, HyperHDR, WhatsApp and others
  resident. Adding a daemon that does video encode *and* a local LLM will be tight. Budget
  memory explicitly.
- **Ethernet is negotiating 100 Mb/s, not gigabit.** The 840 G5's NIC is gigabit-capable,
  so this is almost certainly the cable or the switch port. It caps LAN transfers at
  ~11.8 MB/s. Worth a cable swap — it is free performance for every LAN feature.

Also: **laptop Wi-Fi (`wlp1s0`) is DOWN / `unavailable`.** No laptop-side hotspot or
Wi-Fi Direct is possible in the current state. If you ever want the laptop to be the AP
(a clean fix for BLOCKER 2), find out why that interface is unavailable.

### RISK 8 — Local LLM is the weakest feature on this hardware

| Metric | Value |
|---|---|
| CPU | Intel i5-8350U, 4 cores / 8 threads, 1.70 GHz base |
| SIMD | AVX2, F16C — **no AVX-512** |
| GPU | Intel UHD 620 (Kaby Lake-R) — no CUDA, no ROCm |
| RAM available | ~5.3 GiB, already swapping |
| Ollama | **not installed** |

Realistic expectation, CPU-only inference on 8 threads of a 2017 15 W mobile chip:

- 3B–4B model at Q4 (~2–2.5 GB): usable, roughly 5–10 tok/s.
- 7B–8B at Q4 (~4.5 GB): ~3–5 tok/s and it consumes most of your free RAM.

A llama.cpp Vulkan backend on the UHD 620 is technically possible but marginal on Gen9.5
and not worth the integration cost.

**Verdict: buildable, but not as an interactive assistant.** An "automation composer" that
takes a sentence and emits a rule *asynchronously* — submit, spinner, result in a few
seconds — is achievable. Anything conversational or streaming-token will feel broken.
Design the feature so a remote model can be swapped in, and keep the local model as the
private/offline path.

### Green lights — the good news

These I verified and they work here:

- **Mutter virtual monitor exists** — `RecordVirtual` and `MetaVirtualMonitor` are present
  in `libmutter-18`. **evdi is unnecessary.** See §3.
- **Meta.Selection is fully present** — reliable Wayland clipboard. See §3.
- **VA-API hardware H.264 + HEVC decode *and* encode**, including low-power H.264 encode.
  See §3.
- **firewalld already permits 1714–1764** in both TCP and UDP with no changes needed. See §7.
- **A2DP sink profile is registered** — laptop-as-Bluetooth-speaker is supported. See §3.
- **snd-aloop is available** in-tree. See §3.
- **Rich existing home-automation integration surface** — HyperHDR exposes an unauthenticated
  local JSON API, and your ESP8266 has a clean HTTP API. See §6.

---

## 2. Laptop system inventory

| Component | Value |
|---|---|
| OS | Fedora Linux 44 Workstation (stable), support ends 2027-05-19 |
| Kernel | `7.1.7-200.fc44.x86_64`, PREEMPT_DYNAMIC |
| Installed kernels | 7.1.3-201, 7.1.6-201, 7.1.7-200 |
| `kernel-devel` | present for all three (7.1.3, 7.1.6, 7.1.7) |
| `kernel-headers` | 7.1.3-200 only — **lags the running kernel** |
| Akmod-friendly? | Yes — stock Fedora kernel, `kernel-devel` matched, akmods installed |
| GNOME Shell | 50.4 |
| Mutter | 50.4 (`libmutter-18`, ABI dir `/usr/lib64/mutter-18`) |
| gnome-session | 50.1 |
| Session type | **Wayland** (`XDG_SESSION_TYPE=wayland`, seat0, active). `DISPLAY=:0` present → Xwayland available |
| PipeWire | 1.6.8 |
| WirePlumber | 0.5.14 |
| BlueZ | 5.87-3 |
| systemd | 259 (259.8-1.fc44) |
| systemd user session | **running** (`systemctl --user is-system-running` → `running`) |
| firewalld | **active + enabled**, default zone `FedoraWorkstation` |
| Secure Boot | **enabled (user mode)**, 1 MOK key (Fedora CA only) |
| CPU | Intel i5-8350U, 4C/8T, 1.70 GHz base, AVX2 (no AVX-512) |
| GPU | Intel UHD 620 (Kaby Lake-R GT2) `8086:5917`, driver `i915` |
| RAM | 15.8 GiB total; 10.5 GiB used, ~5.3 GiB available |
| Swap | zram 15.5 GiB, 2.1 GiB used |
| Disk | `/` and `/home` on `/dev/sda3`, 236 GB, **87 GB free** (64% used); `/boot` 1.3 GB free |
| Chassis | HP EliteBook 840 G5 |
| Ethernet | `enp0s31f6`, `192.168.1.101/24`, MAC `de:ad:be:ef:00:09`, **100 Mb/s** |
| Wi-Fi | `wlp1s0` — **DOWN / unavailable** |

**kdeconnect firewalld service:** the service *definition* exists
(`ports: 1714-1764/tcp, 1714-1764/udp`) but is **not** in the active zone's service list.
It does not need to be — see §7.

DRI nodes: `/dev/dri/card1` (root:video, +ACL), `/dev/dri/renderD128` (root:render,
**0666**). Render node is world-accessible, so VA-API works from an unprivileged daemon
with no group changes.

---

## 3. Critical feasibility checks

### 3.1 v4l2loopback — packaged perfectly, blocked by Secure Boot

See [BLOCKER 1](#blocker-1--secure-boot-will-reject-v4l2loopback-phone-as-webcam) for the
full analysis and fix.

| Check | Result |
|---|---|
| RPM Fusion enabled | **Yes** — free, free-updates, nonfree, nonfree-updates, nonfree-nvidia-driver, nonfree-steam |
| Other repos | `terra`, `fedora-cisco-openh264`, google-chrome, microsoft-edge, vscode, cursor, COPR phracek/PyCharm |
| `akmod-v4l2loopback` | installed, 0.15.4-1.fc44 |
| `v4l2loopback` (userspace) | installed, 0.15.4-1.fc44 |
| `kmod-v4l2loopback` prebuilt | **all 3 kernels** — 7.1.3-201, 7.1.6-201, **7.1.7-200 (running)** |
| Module file | `/lib/modules/7.1.7-200.fc44.x86_64/extra/v4l2loopback/v4l2loopback.ko.xz` |
| `vermagic` | `7.1.7-200.fc44.x86_64 SMP preempt mod_unload` — **matches running kernel** |
| Would it build against current kernel? | **Already built.** No compile needed. |
| Currently loaded | **No** |
| Signature | PKCS#7, signer `rohi-s_1777987651_c934f013` — **key not in MOK** |
| akmods | 0.6.2-14.fc44 installed, `/usr/bin/akmods` present |
| dkms | **not installed** (`dkms-v4l2loopback` is available in `terra` if you prefer it) |

**Do akmods survive kernel updates here?** Yes, mechanically — the evidence is prebuilt
`kmod-` packages for all three installed kernels, which is exactly the intended akmods
lifecycle working. Once the MOK key is enrolled, this should be maintenance-free.

`videodev` (450560, used by `videobuf2_v4l2` and `uvcvideo`) is already loaded, so
v4l2loopback's only dependency is satisfied.

### 3.2 evdi — dead end on Fedora, and you don't need it

You expected this to be the riskiest item. It is worse than risky and simultaneously
irrelevant.

| Check | Result |
|---|---|
| `modinfo evdi` | `Module evdi not found` |
| `dnf search evdi` | **No matches found** — across all 16 enabled repos including RPM Fusion and terra |
| `dnf search displaylink` | **No matches found** |
| Any COPR enabled providing it | No |

There is no packaged evdi for Fedora 44 here. Building it from source would mean an
out-of-tree DKMS module against **kernel 7.1** — and evdi historically lags new kernel
releases by months because it tracks internal DRM APIs that churn. You would also hit the
exact same Secure Boot signing problem as BLOCKER 1, plus ongoing breakage on every kernel
bump.

**Recommendation: do not pursue evdi. Use Mutter's virtual monitor instead.** It is
in-tree, needs no kernel module, no signing, and no maintenance.

### 3.3 Mutter virtual monitor / screencast — available, and this is your monitor path

This replaces evdi entirely.

**`org.gnome.Mutter.ScreenCast`** — live on the session bus:
```
interface org.gnome.Mutter.ScreenCast
  methods:  CreateSession(in a{sv} properties, out o session_path)
  properties: readonly i Version = 4
  nodes: Session, Stream
```

Symbols confirmed present in `/usr/lib64/libmutter-18.so.0`:
```
MetaVirtualMonitor
MetaVirtualMonitorNative
RecordVirtual
RecordMonitor
RecordWindow
RecordArea
```

`RecordVirtual` on the Session object is the one you want: it creates a **virtual monitor**
and gives you a PipeWire stream of it. That is phone-as-second-monitor, natively, with
Mutter managing the monitor as a real output. `RecordMonitor` / `RecordWindow` /
`RecordArea` cover mirroring an existing screen, a single window, or a region — useful for
the laptop→phone mirroring mode.

**`org.gnome.Mutter.RemoteDesktop`** — also live:
```
interface org.gnome.Mutter.RemoteDesktop
  methods:  CreateSession(out o session_path)
  properties:
    readonly u SupportedDeviceTypes = 7
    readonly i Version = 1
```

`SupportedDeviceTypes = 7` = `KEYBOARD(1) | POINTER(2) | TOUCHSCREEN(4)` — all three
input device types are supported. Paired with a ScreenCast session this gives you input
injection into the compositor with correct coordinate mapping, which is the *right* way to
do virtual input under Wayland.

Both are private Mutter interfaces (not the portal), so they need no portal dialog but are
GNOME-specific and can change between releases. That is an acceptable trade for a project
that already ships a GNOME Shell extension. Note `ScreenCast` is at `Version 4` and
`RemoteDesktop` at `Version 1` — pin and check these at runtime.

**Not smoke-tested** — creating a real virtual monitor would have rearranged your desktop,
and you declined. The interfaces and symbols are confirmed; the end-to-end flow is not.

### 3.4 VA-API — hardware H.264 and HEVC, both decode and encode

`vainfo` succeeded on Wayland. VA-API 1.23 (libva 2.23.0), driver **Intel iHD 26.1.5**
(`intel-media-driver-26.1.5`, plus `libva-intel-media-driver-26.2.4` and legacy
`libva-intel-driver`).

| Codec | Decode (`VLD`) | Encode |
|---|---|---|
| **H.264 Constrained Baseline** | ✅ | ✅ `EncSlice`, `EncSliceLP`, `FEI` |
| **H.264 Main** | ✅ | ✅ `EncSlice`, `EncSliceLP`, `FEI` |
| **H.264 High** | ✅ | ✅ `EncSlice`, `EncSliceLP`, `FEI` |
| **HEVC Main** | ✅ | ✅ `EncSlice`, `FEI` |
| **HEVC Main10** | ✅ | ✅ `EncSlice` |
| VP9 Profile 0 / 2 | ✅ | ❌ |
| VP8 | ✅ | ✅ `EncSlice` |
| MPEG-2, VC-1, JPEG | ✅ | MPEG-2 ✅, JPEG `EncPicture` |
| **AV1** | ❌ | ❌ |

Both of your asks are satisfied: **H.264 and HEVC, decode and encode, in hardware.**

The standout is **`VAEntrypointEncSliceLP`** for all three H.264 profiles — that is
low-power VDEnc, which has meaningfully lower latency and CPU cost than the full-pipeline
encoder. **Use H.264 `EncSliceLP` for laptop→phone mirroring.** Also `VAEntrypointVideoProc`
under `VAProfileNone` gives you hardware scaling and colour conversion, so you can downscale
1920×1080 → 720×1600 on the GPU before encoding rather than burning CPU.

No AV1 either direction, on either device. **H.264 is the lingua franca for this project** —
it is the only codec both sides handle in hardware for both encode and decode.

### 3.5 PipeWire A2DP sink (laptop as Bluetooth speaker) — supported

| Check | Result |
|---|---|
| `libspa-bluez5.so` | present in `/usr/lib64/spa-0.2/bluez5/` |
| Roles compiled into the SPA plugin | `a2dp_sink`, `a2dp_source`, `bap_sink`, `bap_source`, `hfp_ag`, `hfp_hf`, `hsp_ag`, `hsp_hs` |
| Codecs available | SBC, **SBC-XQ**, AAC, aptX, LDAC, LC3, LC3-SWB, Opus, FastStream, G.722, CVSD, mSBC |
| `bluez5.roles` config key | exists in the plugin; **no override anywhere on disk** → defaults apply, and `a2dp_sink` is in the default role set |
| BlueZ adapter UUIDs | **`Audio Sink (0000110b)`** ✅ and `Audio Source (0000110a)`, plus `A/V Remote Control` + `Target`, `Handsfree Audio Gateway` |
| bluetooth.service | active |
| Adapter | `de:ad:be:ef:00:0e`, powered on, not discoverable, not pairable |

**The decisive evidence is `Audio Sink (0000110b)` in the adapter's registered UUID list.**
That profile is registered by PipeWire's bluez5 monitor, which means the laptop is
advertising itself as an A2DP *sink* — it can receive audio from the phone. `AVRCP Target`
is also registered, so you get media transport controls too.

No bluez5 config files exist in `/usr/share/pipewire`, `/etc/pipewire`,
`~/.config/pipewire`, or the wireplumber conf dirs — so nothing has disabled the sink role.
`/etc/wireplumber/bluetooth.lua.d/` exists but is a legacy 0.4-style dir that 0.5.14 does
not read.

Currently `pactl list cards short` shows only the ALSA card — no Bluetooth device is
paired/connected, and the adapter is not discoverable or pairable. That is expected: the
bluez5 monitor creates PipeWire devices on demand. To actually use it you would pair the
phone and switch the profile, which is a state change I did not make.

`bluez5.enable-hw-volume` and `enable-sbc-xq` exist as tunables if you need them later.

### 3.6 snd-aloop — available, not loaded

```
filename: /lib/modules/7.1.7-200.fc44.x86_64/kernel/sound/drivers/snd-aloop.ko.xz
description: A loopback soundcard
depends: snd-timer,snd-pcm,snd
intree: Y      ← in-tree, signed by the Fedora kernel key
```

**`intree: Y` matters a great deal here.** Unlike v4l2loopback, snd-aloop ships with the
Fedora kernel and is signed by the enrolled Fedora CA, so it is **unaffected by BLOCKER 1**
and will load cleanly under Secure Boot. Not currently loaded (`lsmod` shows no `snd_aloop`).

That said, with PipeWire 1.6.8 you probably don't want it. PipeWire null sinks and loopback
modules give you the same routing entirely in userspace, with no module loading, no root,
and better integration. Reach for snd-aloop only if you need to present a real ALSA device
to something that refuses to speak PipeWire.

### 3.7 Meta.Selection (Wayland clipboard) — fully present

Confirmed in both the typelib (`/usr/lib64/mutter-18/Meta-18.typelib`) and the exported
symbols of `libmutter-18.so.0`:

| Symbol | Purpose |
|---|---|
| `meta_display_get_selection` | entry point — `global.display.get_selection()` from the extension |
| `META_SELECTION_CLIPBOARD` / `_PRIMARY` / `_DND` | all three selection types |
| `meta_selection_get_mimetypes` | enumerate available types |
| `meta_selection_set_owner` / `unset_owner` | **write** to the clipboard |
| `meta_selection_transfer_async` / `_finish` | **read**, async |
| `MetaSelectionSourceMemory` + `meta_selection_source_memory_new` | offer in-memory data |
| `meta_selection_source_read_async` / `_finish` | read from a source |
| `meta_selection_source_is_active` | ownership tracking |

This is the complete, correct API for clipboard access under Wayland from inside the Shell
process, and it covers **all three** selections plus arbitrary MIME types (so images and
rich content, not just text). It also gets you change *notification* via source ownership,
which is what a clipboard history needs — no polling.

**Architectural consequence worth noting:** this API only exists inside the GNOME Shell
process. Your "thin extension, fat daemon" split means the extension must own clipboard
capture and forward to the daemon over D-Bus. That is a legitimate exception to "UI only" —
document it as such rather than fighting it. (`wl-clipboard` from the daemon would need a
portal and is far less reliable.)

### 3.8 uinput — present and loaded, but permissions block unprivileged use

| Check | Result |
|---|---|
| Module | `/lib/modules/7.1.7-200.fc44.x86_64/kernel/drivers/input/misc/uinput.ko.xz`, `intree: Y` |
| Loaded | **Yes** — `uinput 28672 2` (two references; something is already using it) |
| Device node | `/dev/uinput` |
| **Permissions** | **`crw------- root root`, mode 0600** |
| ACL | none (`getfacl` shows only base entries) |
| udev rules mentioning uinput | **none** in `/etc/udev/rules.d` or `/usr/lib/udev/rules.d` |
| Your groups | `rohi-s`, `wheel`, `dialout`, `libvirt`, `i2c` — **not `input`** |
| `input` group members | **empty** |

The module is fine and already loaded. The blocker is access: `0600 root:root` with no ACL
and no udev rule means **an unprivileged daemon cannot open `/dev/uinput`**.

Options, in order of preference:

1. **Use `org.gnome.Mutter.RemoteDesktop` instead** (§3.3). It supports keyboard, pointer
   and touchscreen, needs no root, no udev rule, no device node — and critically it injects
   into the *compositor*, so coordinates map correctly to logical monitors and it works with
   the virtual monitor you'll create for mirroring. For this project I think this beats
   uinput on every axis including latency, since you avoid a kernel round-trip through
   libinput's device-add path.
2. A udev rule granting the `input` group (or an ACL for your seat) plus adding yourself to
   `input`. This is a state change and a small, permanent security loosening — anything
   running as you can then synthesise input system-wide.
3. Run the input component as root. Not worth it.

You asked whether uinput is "better than the fake-input protocol" — agreed that
`zwp_virtual_keyboard` / fake-input is a poor choice, but on this system the answer isn't
uinput, it's `RemoteDesktop`. Something already holds 2 references to uinput, so investigate
what (possibly DroidCam or a gamepad daemon) before adding a third consumer.

### 3.9 Local LLM — nothing installed; feasible only for small models

`ollama`, `llama-cli`, `llamafile` — **none installed**. No CUDA/ROCm hardware. See
[RISK 8](#risk-8--local-llm-is-the-weakest-feature-on-this-hardware) for the full
performance assessment and recommendation.

---

## 4. Existing software audit

### 4.1 Direct scope overlap

| Software | Version | Does well | Does badly | Verdict |
|---|---|---|---|---|
| **GSConnect** (`gsconnect@andyholmes.github.io`) | **72** | Mature KDE Connect protocol impl; solid notification/SMS/clipboard/share; deep Shell integration | All logic lives in the Shell process (a plugin bug can hang your desktop); no mirroring; no webcam; minimal UI polish; no automation API | **Replace.** This is the project's raison d'être. Also your best protocol reference — read its plugin implementations for wire format. **Must be disabled during development** (see below). |
| **KDE Connect (Android)** `org.kde.kdeconnect_tp` | installed, **running** | Proven counterpart; already granted READ_SMS, SEND_SMS, READ_CALL_LOG, READ_PHONE_STATE, READ_CONTACTS, POST_NOTIFICATIONS; registered notification listener | Same feature ceiling as above | **Keep during development** — it is your wire-compatibility test target. Its granted-permission set is also proof of what's user-grantable on this device (§5.4). |
| **scrcpy** | 4.1 (+ `scrcpy-server` 4.1) | Excellent low-latency mirroring + input; the reference implementation for Android screen capture; H.264/HEVC over adb | **Requires ADB** — disqualified from your shipping constraint; no desktop integration; separate window, no Shell UI | **Study, don't integrate.** Read how it does encoder config, frame pacing and input injection. Your no-ADB constraint means you reimplement its phone half as an app using MediaProjection. Keep it as a latency benchmark to beat. |
| **adb / android-tools** | 35.0.2-17 | Dev workflow, this recon | Not shippable | **Dev tool only.** |
| **DroidCam** | `/usr/local/bin/droidcam`, `/opt/droidcam-*` | Phone-as-webcam, works over Wi-Fi and USB | Low resolution, watermarks on free tier, ships its own kernel module (conflicts with v4l2loopback ownership of `/dev/video*`), poor UI | **Replace.** Note: possible conflict — if DroidCam's own module is present it may fight your v4l2loopback device. Also its working/non-working state is evidence for BLOCKER 1. |
| **Clipboard Indicator** (`clipboard-indicator@tudmotu.com`) | **71** | Simple, reliable clipboard history in the top bar | No sync, no images, no search UI to speak of, no categorisation | **Replace — and a direct conflict.** Two clipboard managers both owning the selection will race and can produce feedback loops. Disable it the moment your clipboard history goes live. |
| **HyperHDR** | 22.0.0~44~beta2, **running** (pid 122621) | Ambient lighting from screen capture; drives your WLED strip; exposes a full JSON API | Beta; monopolises the WLED device (see §6.3) | **Integrate, do not replace.** It already owns the laptop→WLED path and exposes the cleanest automation surface you have. See §6.3. |
| **simple-scan** | 50.0 | Solid SANE frontend, good multi-page PDF export | Only real scanners — no camera-as-scanner, no perspective correction | **Complement.** Your scanner is a different input source. Consider matching its export/PDF conventions so both feel native. |
| **Tesseract** | libs 5.5.3, `tesseract-common`, `tesseract-langpack-eng` | Good OCR engine for scanned text | **CLI binary NOT installed** (only libraries) | **Integrate** via the library (or install the CLI). Language pack: English only — add more if needed. |
| **Samsung Notes** (`com.samsung.android.app.notes`), **Adobe Scan** (`com.adobe.scan.android`) | — | Adobe Scan is the quality bar for phone document scanning — edge detection, dewarp, cleanup | Cloud-dependent, proprietary | **Benchmark against Adobe Scan.** Your advantage: laptop-side processing means you can beat it on quality without phone CPU. |
| **Moonlight** (flatpak) | 6.1.0 | Low-latency game streaming — excellent H.264/HEVC pipeline reference | Not phone integration | **Study** its jitter buffer and frame pacing. |
| **OBS** | **not installed** | — | — | Nothing to replace. Its virtual-camera feature is the same v4l2loopback path. |
| **Tailscale** | **not installed** | — | — | Consider adding for off-LAN reach — but note it can complicate broadcast discovery. |

### 4.2 GNOME extensions — installed, with conflict assessment

GNOME Shell 50.4. Your new extension must declare `shell-version: ["50"]`.

**Enabled (13):**

| Extension | Ver | Conflict risk for top-bar + desktop-layer widgets |
|---|---|---|
| `gsconnect@andyholmes.github.io` | 72 | 🔴 **CRITICAL** — replacement target, *and* it holds **UDP 1716** (see §7.3). Must disable to develop wire-compatible. |
| `clipboard-indicator@tudmotu.com` | 71 | 🔴 **CRITICAL** — competing clipboard owner. Selection races and feedback loops. |
| `just-perfection-desktop@just-perfection` | 36 | 🔴 **HIGH** — hides/moves/resizes panel elements wholesale. Can make your indicator invisible and users won't know why. Check its settings before debugging any "my icon doesn't appear" issue. |
| `blur-my-shell@aunetx` | 72 | 🟠 **MEDIUM-HIGH** — patches panel and overview actors and inserts blur effects behind them. A classic source of breakage for custom panel widgets and desktop-layer actors (wrong z-order, blur applied to your widget, or your widget excluded from blur inconsistently). |
| `desktop-cube@schneegans.github.com` | 33 | 🟠 **MEDIUM-HIGH** — reparents workspace actors for the cube effect. Desktop-layer widgets are likely to be visually mangled or left behind during transitions. |
| `dash-to-dock@micxgx.gmail.com` | 105 | 🟠 **MEDIUM** — owns dock placement and sets struts. Competes for screen edges with desktop-layer widgets. |
| `compiz-windows-effect@hermes83.github.com` | 31 | 🟡 **LOW-MEDIUM** — per-frame window deformation. Correctness risk low; **GPU cost real** on a UHD 620 that will also be encoding video. |
| `compiz-alike-magic-lamp-effect@hermes83.github.com` | 24 | 🟡 **LOW-MEDIUM** — same. |
| `caffeine@patapon.info` | 60 | 🟡 **LOW — but coordinate.** It manages idle inhibition; your **proximity lock** also wants to control idle/lock. Two things fighting over the idle inhibitor produces confusing behaviour. Integrate or detect it. |
| `display-brightness-ddcutil@...` | 59 | 🟢 None. (Useful precedent — it shells out to hardware from an extension.) |
| `user-theme@gnome-shell-extensions...` | 74 | 🟢 None, but your custom CSS must survive arbitrary user themes. Don't assume default colours. |
| `background-logo@fedorahosted.org` | (stock) | 🟢 None — though it also draws on the desktop layer; worth a look as a minimal precedent. |
| **`roomcontrol@rohit.local`** | **1** | ⭐ **Your own — merge candidate.** See §6.4. |

**Disabled (3):** `places-menu`, `window-list`, `vertical-workspaces@G-dH.github.com` (118).
🔴 **`vertical-workspaces` would be a severe conflict if re-enabled** — it restructures the
overview and panel comprehensively. Keep it disabled.

**Also installed, not enabled:** `apps-menu`, `launch-new-instance` (stock, harmless).

**Practical guidance.** The riskiest combination is `blur-my-shell` + `just-perfection` +
`desktop-cube`, because all three patch the same Shell internals your extension wants. Two
recommendations:

- Build a "clean profile" test path — a script that records which extensions are enabled,
  disables all but yours, and restores afterwards. You will need it constantly.
- Keep the extension genuinely thin (indicator + menu + D-Bus proxy, no business logic).
  The less Shell internals you touch, the less these collide with you. Your architecture
  instinct is right and this extension list is a strong argument for it.

### 4.3 Development toolchains

| Tool | Status |
|---|---|
| **rustc** | ✅ 1.95.0 (2026-04-14) |
| **cargo** | ✅ 1.95.0 |
| **Node** | ✅ v22.23.1 |
| **npm** | ✅ 10.9.8 |
| **Python** | ✅ 3.14.6 (also 3.12 at `/usr/bin/python3.12`) |
| **gcc** | ✅ 16.1.1 |
| **ninja** | ✅ 1.13.2 |
| **pkg-config** | ✅ 2.5.1 |
| **gjs** | ✅ 1.88.1 |
| **java (runtime)** | ⚠️ OpenJDK 25.0.4 — **headless JRE only** |
| **javac** | ❌ **missing** — `java-25-openjdk-devel` is not installed |
| **gradle** | ❌ missing, and **no `gradlew` wrapper** in `android-app/` |
| **meson** | ❌ missing |
| **cmake** | ❌ missing |
| **clang** | ❌ missing |
| **go** | ❌ missing |
| **vala / valac** | ❌ missing |
| **pnpm** | ❌ missing |

**Android SDK** — `/home/rohi-s/android-sdk` (from `android-app/local.properties`;
`ANDROID_HOME` and `ANDROID_SDK_ROOT` are **unset**):

| Component | Status |
|---|---|
| `platforms/` | **android-34 only** |
| `build-tools/` | **34.0.0 only** |
| `cmdline-tools/` | present (`bin`, `latest`, `lib`) |
| `platform-tools/` | present |

⚠️ **The Android app cannot be built in the current state** — no `javac`, no `gradle`, no
`gradlew`. You'll need `java-25-openjdk-devel` (or a JDK 17/21 matching your AGP), Gradle,
and probably a newer platform/build-tools than 34 if you target Android 15+.

**GTK4 / libadwaita:**

| Package | Status |
|---|---|
| `gtk4` | ✅ 4.22.4 — **runtime only** |
| `libadwaita` | ✅ 1.9.3 — **runtime only** |
| `pkg-config gtk4` | ❌ **absent** |
| `pkg-config libadwaita-1` | ❌ **absent** |
| `gtk3-devel` | ✅ 3.24.52 |
| `webkit2gtk4.1-devel` | ✅ 2.52.5 |
| `dbus-devel`, `openssl-devel`, `systemd-devel` | ✅ |
| `libpipewire-0.3` (pkg-config) | ✅ 1.6.8 (`pipewire-devel` installed) |
| `gio-2.0` | ✅ 2.88.3 |
| `libcamera` | ✅ 0.7.1 (+ `pipewire-plugin-libcamera`) |
| `gstreamer-1.0` pkg-config | ❌ absent (runtime present, incl. `pipewire-gstreamer`, `gstreamer1-plugin-gtk4`) |
| `libva` pkg-config | ❌ absent (runtime + `libva-utils` present) |
| `libevdev` pkg-config | ❌ absent |
| `libportal` pkg-config | ❌ absent (`libportal-gtk4` runtime present) |

⚠️ **No GTK4 or libadwaita dev packages** — you cannot compile a GTK4 app yet. You'd need
`gtk4-devel`, `libadwaita-devel`, and likely `gstreamer1-devel`, `libva-devel`,
`libevdev-devel`, `libportal-devel`, plus `meson`.

**Good news for a Rust daemon:** `pipewire-devel`, `dbus-devel`, `systemd-devel` and
`openssl-devel` are already present, so the `pipewire-rs` / `zbus` / `tokio` core of the
daemon should build today without installing anything. If you want a GTK4 preferences app,
that needs the dev packages above.

---

## 5. Phone inventory (ADB)

Device: `R9ZT500GT7L`, `SM-A035F` / `a03`, on USB `1-2`, transport `usb`.

### 5.1 Platform

| Property | Value |
|---|---|
| Model | Samsung SM-A035F (Galaxy A03) |
| Android | **13** (`ro.build.version.release`) |
| **API level** | **33** |
| Security patch | **2025-08-01** |
| Build | `TP1A.220624.014.A035FXXS9CYG1` |
| Manufacturer / brand | samsung |
| SoC | **Unisoc T606** (`ro.hardware.chipname=unisoc_T606`; `ro.soc.model` says **T616**) |
| SoC vendor | Spreadtrum |
| Platform | `ums9230` / `ums9230_25c10` |
| GPU | Mali (`ro.hardware.egl=mali`), Vulkan 1.x level 1 |
| CPU | 8 cores, AArch64 rev 1 |
| ABI | `arm64-v8a` (+ `armeabi-v7a`, `armeabi`) |
| **RAM total** | **2,608,792 kB ≈ 2.49 GiB** |
| RAM free / available | 90,264 kB / 703,276 kB |
| **Storage** | 22 GB total, **1.3 GB free (94% used)** |
| SELinux | **Enforcing** |
| `adb_enabled` | 1 (development only, per your note) |

Note the SoC discrepancy — `ro.hardware.chipname` says T606, `ro.soc.model` says T616.
They are near-identical (T616 has a slightly higher GPU clock). Assume T606 performance.

### 5.2 Display — LCD, 60 Hz

| Property | Value |
|---|---|
| Resolution | **720 × 1600** |
| Density | 300 dpi physical (override 280); 272.955 × 269.139 actual dpi |
| **Refresh rate** | **60.0 Hz — single mode, no alternatives** |
| **Panel type** | **LCD** |
| HDR | **none** — `has_HDR_display=false`, `mSupportedHdrTypes=[]` |
| Wide colour | **false**; `supportedColorModes=[0]` (sRGB only) |
| Max luminance | 500 nits |
| Cutout | top centre notch, 176×45 px |
| Rounded corners | radius 56 px |
| Flags | `FLAG_SECURE`, `FLAG_SUPPORTS_PROTECTED_BUFFERS` |

**LCD, confirmed.** Evidence: `ro.sf.lcd_density=300`, no OLED/AMOLED properties anywhere
in `getprop`, no HDR, sRGB-only, and the Galaxy A03 ships a PLS LCD. Design implications:
no true blacks (dark themes save no power), no always-on display, and the 60 Hz single mode
means **cap all animations at 60 fps** — there is no 90/120 Hz path. `mDefaultPeakRefreshRate:
120.0` in dumpsys is a framework default, not a panel capability; the panel has exactly one
mode.

`FLAG_SECURE` support matters for mirroring: DRM and banking-app content will render **black**
in any MediaProjection capture. Expect and handle it.

### 5.3 Sensors — no gyroscope, no magnetometer

**Confirmed: there is no gyroscope.** See
[BLOCKER 4](#blocker-4--no-gyroscope-and-no-magnetometer-confirmed) for the full table and
consequences. 17 hardware sensors, 20 entries including wake-up duplicates.

Motion sensors that **do** exist:

| Sensor | Type | Rate / mode | Wake |
|---|---|---|---|
| `accelerometer_mc3416s` | `accelerometer(1)` | 3.12–200 Hz, continuous, FIFO 100 | non-wake |
| `accelerometer_mc3416s (WAKE UP)` | `accelerometer(1)` | 3.12–200 Hz, FIFO 200 | **wake** |
| Significant Motion | `significant_motion(17)` | one-shot | **wake** |
| Motion Detect | `motion_detect(30)` | one-shot | wake + non-wake |
| Stationary Detect | `stationary_detect(29)` | one-shot | wake + non-wake |
| Tilt detector | `tilt_detector(22)` | special-trigger | **wake** |
| Step Detector / Counter | `(18)` / `(19)` | needs `ACTIVITY_RECOGNITION` | non-wake |
| Screen Orientation | `device_orientation(27)` (Samsung) | on-change | non-wake |
| Face up & down | `com.spreadtrum.face_up_down(65540)` | on-change | wake + non-wake |
| SAR Down / Up | `com.spreadtrum.grip(65560)` / `grip_sub(65636)` | on-change | **wake** |

Other: `light_tmd2712` (3.12–5 Hz), **`proximity_tmd2712` (wake-capable)** — the one
proximity lock needs.

Sensor service explicitly reports **`9-axis fusion disabled (0 clients)`** and the
geomagnetic quaternion is identity — no fused orientation is available.

The wake-up one-shots (`significant_motion`, `tilt_detector`, `stationary_detect`) are the
efficient primitives here: they let the app sleep and be woken by the SoC's sensor hub
instead of polling the accelerometer, which matters a lot on a 3 GB phone with an aggressive
LMK.

### 5.4 Hardware video codecs

From `/vendor/etc/media_codecs.xml`. **These are vendor-advertised limits, not measured
throughput** — a T606 will not sustain the headline numbers.

**Decoders:**

| Codec | Component | Max size | Max bitrate | Notes |
|---|---|---|---|---|
| **H.264** | `OMX.sprd.h264.decoder` | **1920×3840** | 50 Mbps | adaptive-playback; `.secure` variant |
| **HEVC** | `OMX.sprd.hevc.decoder` | **1920×3840** | 50 Mbps | adaptive-playback; `.secure` variant |
| VP9 | `OMX.sprd.vp9.decoder` | 1920×3840 | 40 Mbps | `.secure` variant |
| VP8 | `OMX.sprd.vpx.decoder` | 1920×1088 | 40 Mbps | |
| **AV1** | `OMX.sprd.av1.decoder` | **1280×720 only** | 120 Mbps | 1–60 fps |
| MPEG-4 / H.263 | `OMX.sprd.*` | 1920×2032 | 40 Mbps | + software fallbacks |

**Encoders — only two, both video:**

| Codec | Component | Max size | Block | Blocks/sec | Max bitrate |
|---|---|---|---|---|---|
| **H.264** | `OMX.sprd.h264.encoder` | **1920×3840** | 16×16 | 245,760 | **40 Mbps** |
| **HEVC** | `OMX.sprd.h265.encoder` | **1920×3840** | 32×32 (count ≤8160) | 244,800 | **25 Mbps** |

MPEG-4 and H.263 encoders are **commented out** in the vendor XML — unavailable.

**Framerate maths from the block budget** (H.264, 16×16 blocks, 245,760 blocks/s):

- 1920×1088 = 8,160 blocks → **~30 fps** (so 1080p30 is the realistic ceiling)
- **720×1600 (native) = 4,500 blocks → ~54 fps**

So encoding the phone's own screen at native resolution has headroom above 30 fps. Good.

**The bitrate caps are irrelevant** — 40 Mbps H.264 and 25 Mbps HEVC are both far above
what the 13 Mbps Wi-Fi link can carry. **The network is the bottleneck, not the encoder**
(BLOCKER 2).

**Codec strategy.** Cross-referencing with the laptop's VA-API table (§3.4):

| Direction | Encoder | Decoder | Verdict |
|---|---|---|---|
| Phone → laptop | phone H.264 HW | laptop VA-API H.264 HW | ✅ HW both ends |
| Laptop → phone | laptop VA-API H.264 **`EncSliceLP`** | phone H.264 HW | ✅ HW both ends, low-power encode |
| Either, HEVC | both HW | both HW | ✅ better compression, higher latency, 25 Mbps phone cap |
| Either, AV1 | ❌ neither encodes | phone 720p max | ❌ **do not use** |
| Either, VP9 | ❌ laptop cannot encode VP9 | both decode | ❌ unusable |

**Use H.264 as the default and only mandatory codec.** Offer HEVC as an option for
bandwidth-constrained links where latency matters less. For laptop→phone, downscale
1920×1080 → 720×1600 using VA-API `VideoProc` before encoding — it saves bandwidth, phone
decode power, and matches the panel exactly.

### 5.5 Camera

See [RISK 5](#risk-5--camera-is-limited-level-no-manual-iso--exposure--wb--focus) for the
capability analysis. Summary: 2 logical cameras (back `0`, front `1`) exposed to camera2,
5 physical characteristic blocks; **all `LIMITED`**; no `MANUAL_SENSOR`, no
`MANUAL_POST_PROCESSING`, no `RAW`; `BURST_CAPTURE` and `CONSTRAINED_HIGH_SPEED_VIDEO`
available; back main 4000×3000, `timestampSource REALTIME`.

Samsung camera extras present: `com.samsung.android.camera.deviceinjector=2`,
`com.samsung.android.sdk.camera.processor` (+`.effect`) — proprietary, avoid.

### 5.6 Permission model on Android 13 (API 33)

**User-grantable — no ADB, no Shizuku.** All of these are reachable from Settings or a
runtime dialog:

| Permission / access | Mechanism | Proven on this device? |
|---|---|---|
| **Notification listener** | Settings → Notifications → Special access → user toggle | ✅ **4 listeners enabled**, incl. `org.kde.kdeconnect_tp/...NotificationReceiver` |
| **READ_SMS** | runtime dialog | ✅ granted to KDE Connect (`USER_SET`) |
| **SEND_SMS** | runtime dialog | ✅ granted to KDE Connect (`USER_SET`) |
| **READ_CALL_LOG** | runtime dialog | ✅ granted to KDE Connect |
| **READ_PHONE_STATE** | runtime dialog | ✅ granted to KDE Connect |
| **READ_CONTACTS** | runtime dialog | ✅ granted to KDE Connect |
| **POST_NOTIFICATIONS** | runtime dialog (new in API 33) | ✅ granted to KDE Connect |
| **ANSWER_PHONE_CALLS** | runtime dialog | ⚠️ not currently granted to anything — but it is a standard dangerous permission, user-grantable |
| **Accessibility service** | Settings → Accessibility → user toggle | ⚠️ **none enabled** — untested here |
| **Notification policy access (DND)** | Settings → special access → user toggle | not checked |
| **Usage stats** | Settings → special access → user toggle | not checked |
| **MediaProjection** | per-session consent dialog, no manifest permission | ✅ available; nothing active |
| **CAMERA / RECORD_AUDIO** | runtime dialog | ✅ standard (both currently denied to KDE Connect) |

**Requires ADB / privileged — do not design around these:** `WRITE_SECURE_SETTINGS`,
`READ_LOGS`, `DUMP`, `PACKAGE_USAGE_STATS` as a *permission* (the Settings toggle is the
user path), `INJECT_EVENTS`, `CAPTURE_VIDEO_OUTPUT`, and any `signature`/`privileged`
permission. Input injection into *other* apps and screen capture without a consent dialog
are both firmly in this bucket — which is why scrcpy needs ADB and you cannot replicate it.

⚠️ **Android 13 "Restricted Settings" is your biggest permission hurdle.** On API 33, an
app installed from outside an app store (i.e. your sideloaded APK) is **blocked** from
enabling *notification listener* and *accessibility* access — the toggle appears greyed with
"Restricted setting". The user must go to App info → ⋮ → **Allow restricted settings**
first. This is still user-grantable with no ADB, but it is a genuinely confusing extra step
that will generate support questions. **Build a first-run onboarding flow that walks the
user through it explicitly**, with screenshots. KDE Connect's listener is enabled here, so
the path demonstrably works on this device.

**Foreground service types:** API 33 requires you to *declare* FGS types but enforcement is
light. **Android 14 (API 34) enforces them strictly** — each type has prerequisites and a
mismatch throws at `startForeground()`. Since you'll target 34+, plan for
`mediaProjection`, `camera`, `microphone`, `connectedDevice`, and `dataSync` types, each
with its own required permission and user-visible notification. Android 15 further tightens
`dataSync` timeouts. Design the service so no single FGS holds every capability.

### 5.7 AudioPlaybackCapture

| Check | Result |
|---|---|
| API availability | ✅ API 29+; this is API 33 |
| System-wide restriction | **none found** — `dumpsys audio` shows no `allowedCapturePolicy` overrides |
| MediaProjection state | idle (`dumpsys media_projection` → `null`) |

**Not restricted at the system level here — but the practical restriction is per-app and it
will bite you.** `AudioPlaybackCaptureConfiguration` can only capture apps whose usage is
`USAGE_MEDIA` or `USAGE_GAME` *and* which have not opted out via
`android:allowAudioPlaybackCapture="false"`. Most music and video streaming apps opt out
precisely to prevent this. You also need a MediaProjection session and `RECORD_AUDIO`.

**Consequence for media handoff: do not build it on audio capture.** Use
`MediaSessionManager` / `NotificationListenerService` to read media *metadata* and send
*transport commands*, exactly as KDE Connect does. That works universally, needs no audio
capture, and is what users actually want. Reserve audio capture for a "stream phone audio to
laptop speakers" extra, and expect it to silently fail on the apps people care about.

### 5.8 Installed apps

321 packages total, **46 third-party**. Full third-party list captured.

**Banking / financial apps — dev-mode sensitive (7):**

| Package | App |
|---|---|
| `com.kotak811mobilebankingapp...` | **Kotak 811** |
| `com.sbi.lotusintouch` | **SBI YONO** |
| `com.sbi.mf` | SBI Mutual Fund |
| `net.one97.paytm` | **Paytm** |
| `com.zerodha.kite3` | **Zerodha Kite** |
| `com.myairtelapp` | Airtel (payments bank) |
| `com.google.android.apps.authenticator2` | Google Authenticator |

⚠️ **Real risk.** Kotak 811, SBI YONO, Paytm and Zerodha Kite all commonly run root/
developer-mode/USB-debugging detection and may refuse to launch, or silently degrade, while
USB debugging is on. Kotak 811 used the camera today at 19:38 (from the camera service log),
so it is currently functional — but **turn USB debugging off before you need banking**, and
be aware that leaving it on during development may lock you out at an inconvenient moment.
Also `com.google.android.safetycore` and `com.google.android.verifier` are present
(Play Integrity infrastructure).

**Relevant to this project:**

| Package | Note |
|---|---|
| **`com.rohit.roomcontrol`** | ⭐ **your own app** — source in `android-app/`, APK at `RoomControl.apk` |
| **`ca.cgagnier.wlednativeandroid`** | WLED official Android app — your app deep-links to it |
| `org.kde.kdeconnect_tp` | KDE Connect — wire-compat test target |
| `com.adobe.scan.android` | scanner benchmark |
| `com.samsung.android.app.notes` | note app in scope |
| `com.anthropic.claude`, `com.openai.chatgpt`, `com.google.android.apps.bard` | LLM clients |
| `com.microsoft.office.outlook`, `com.microsoft.teams` | notification-sync categorisation targets |
| `com.whatsapp` | used the camera at 20:29 today |

⚠️ **Shizuku artifacts are already on the phone:**
```
/data/local/tmp/shizuku/            drwx---rwx  2024-09-27 19:49
/data/local/tmp/shizuku_starter     -rwx------  16448  2024-09-27 19:47
```
Shizuku has been set up on this device before. It is not running now, but **be careful that
your no-ADB/no-Shizuku testing isn't silently benefiting from a previously granted
privilege.** When validating the permission model, test on a clean profile or after clearing
these.

### 5.9 Battery

| Property | Value |
|---|---|
| **Health** | **`2` = GOOD** |
| Level | 98% |
| Status | `2` = charging, USB powered |
| Voltage | 4334 mV |
| Temperature | **34.4 °C** |
| Current now | 762 mA (charging) |
| Charge counter | 4,688,775 µAh ≈ **4689 mAh at 98%** |
| Technology | Li-ion |
| Adaptive Fast Charging | enabled |
| Calibration date | `LLB CAL: 20220502` |

**Design capacity could not be read** — `/sys/class/power_supply/battery/charge_full_design`
and `charge_full` are not readable without root, and `dumpsys batterymanager` returned
nothing useful. The Galaxy A03's rated capacity is 5000 mAh; the 4689 mAh charge counter at
98% is consistent with a battery in good condition (~4784 mAh extrapolated to 100%, ~96% of
rated). Health reports GOOD and it charges at 762 mA. No cycle count available.

**Relevant constraint:** at 34.4 °C while merely charging and idle, sustained H.264 encoding
plus Wi-Fi transmission will heat this phone quickly, and Unisoc SoCs throttle hard. Expect
mirroring sessions to degrade over minutes. Another argument for USB (which also keeps it
charged) and for putting work on the laptop.

### 5.10 USB and tethering

| Check | Result |
|---|---|
| USB bus | **Bus 001, 480M (USB 2.0 High Speed)** — `04e8:6860` Samsung, MTP mode |
| Interfaces | Imaging, Communications (`cdc_acm`), CDC Data, Vendor Specific (`usbfs`) |
| Laptop also has USB 3 | yes, Bus 002 @ 5000M — but the A03 is USB 2.0, so 480M is its ceiling |
| `android.hardware.usb.accessory` | ✅ present |
| `android.hardware.usb.host` | ✅ present |
| `android.hardware.wifi.direct` | ✅ present |
| USB tethering available | ⚠️ **not verified** (state change, declined) — near-universal on Samsung |
| Wi-Fi hotspot available | ⚠️ **not verified** — near-universal |
| **Measured USB throughput** | `adb pull` 33.5–35.4 MB/s; sustained stream **~19 MB/s ≈ 152 Mbps** |
| USB tethering throughput | ❌ **not measured** |

**Transport recommendation.** USB tethering is the answer to BLOCKER 2 and it satisfies your
no-ADB constraint, because the *user* enables it in Settings. Ranked options for a fast USB
data path without ADB:

1. **USB tethering (RNDIS/NCM)** — user enables in Settings; phone becomes a network
   interface on the laptop; you get a normal fast, low-jitter IP socket. Simplest and
   fastest. **Recommended.**
2. **USB accessory mode (AOA)** — laptop as host, app uses `UsbAccessory` with a per-device
   user consent dialog. No ADB. Fiddlier, lower throughput, more code.
3. MTP — not a general data channel. No.

---

## 6. ESP / home automation context

This folder is a mature, well-engineered home automation project. Notably, the code contains
detailed comments explaining *why* past bugs were fixed — treat these as design constraints,
not trivia.

### 6.1 Topology

```
   ┌────────────┐        ┌──────────────┐
   │  Phone app │        │ GNOME ext    │   ← roomcontrol@rohit.local (already exists)
   │ com.rohit. │        │ roomcontrol  │
   │ roomcontrol│        └──────┬───────┘
   └─────┬──────┘               │ libsoup HTTP
         │ HTTP                 │
         ▼                      ▼
   ┌─────────────────────────────────────┐        ┌──────────────────┐
   │  NodeMCU ESP8266  192.168.1.20:80  │        │ ESP32-C3 + WLED  │
   │  (bridge / brain)                   │        │  192.168.1.30   │
   │  • HTTP API      • IR receive (D7)  │        └────────▲─────────┘
   │  • NTP + alarms  • WoL sender       │                 │ realtime pixels
   │  • EEPROM state  • ArduinoOTA       │                 │ (UDP)
   └──────┬──────────────────────┬───────┘        ┌────────┴─────────┐
          │ SoftwareSerial       │ WoL magic pkt  │ HyperHDR (laptop)│
          │ D6=RX D5=TX          │ → 84:a9:3e:    │ pid 122621       │
          │ JSON lines           │   ae:33:b0     │ captures screen  │
          ▼                      ▼   (= laptop)   │ @ 20 fps         │
   ┌──────────────┐        ┌──────────┐           └──────────────────┘
   │ Arduino      │        │  LAPTOP  │
   │ relays, fan, │        │  (WoL)   │
   │ dimmer,      │        └──────────┘
   │ fairy lights │
   └──────────────┘
   ┌──────────────┐
   │ VC-02 voice  │ → command bytes (header 0x20) into NodeMCU D6
   └──────────────┘
```

Firmware generations present: `NODEMCU_v1.0` → `v1.4` (current), `ARDUINO_v1.0` → `v1.4`,
plus `VC02/` (voice module builds `vc_1.2`–`vc_1.4` and an update tool). The NodeMCU is a
**bridge**: it terminates HTTP/IR/voice/schedule inputs and emits JSON command lines over
SoftwareSerial to the Arduino, which drives the actual hardware via a shift register.

### 6.2 ESP8266 NodeMCU — `192.168.1.20` (static)

**Network config** (`NODEMCU_v1.4.ino`): static IP `192.168.1.20`, gateway `192.168.1.1`,
mask `255.255.255.0`, DNS `8.8.8.8`. mDNS advertises `_http._tcp` on port 80.
ArduinoOTA hostname `ESP8266-OTA`.

**HTTP API — all `HTTP_GET`, port 80:**

| Endpoint | Args | Purpose |
|---|---|---|
| `/` | — | web UI (`webpage.h`, 345 lines) |
| `/toggleRelay` | `relay` **1–3** | toggle a relay |
| `/changeSpeed` | `speed` **0–4** | fan speed |
| `/dim` | `mode` **0–2** | dimmer mode |
| `/ACcontrol` | `button` **0–11** | AC remote button (IR) |
| `/wakeSystem` | — | **send WoL magic packet to the laptop** |
| `/api/status` | — | JSON status (see below) |
| `/api/getAlarms` | — | JSON alarm/schedule table |
| `/api/saveAlarm` | — | create/update a schedule |
| `/api/clearAlarm` | — | delete one schedule |
| `/api/clearAlarms` | — | delete all schedules |
| `/api/setStagger` | `ds` **1–50** | deciseconds between chained actions |

All endpoints validate their argument ranges and return `400 Bad Request` on out-of-range
input. **Live response from `/api/status`:**

```json
{"t":"22:40","sync":1,"min":1360,"dow":4,"up":12915,"heap":37512,"rssi":-64,
 "ip":"192.168.1.20","stag":15,"boots":17,"rst":"Power On","q":0,
 "log":[{"t":"22:32","s":"IR","m":"Noise rejected"}, ...]}
```

Fields: `t` wall clock, `sync` NTP locked, `min` minutes-since-midnight, `dow` day of week,
`up` uptime s, `heap` free heap, `rssi`, `ip`, `stag` stagger, `boots` persistent boot
counter, `rst` reset reason, `q` action-queue depth, `log` ring buffer of recent events
tagged by source (`IR`/`WEB`/`SEC`/voice/schedule).

**`runAction(uint8_t)` — the automation vocabulary (27 actions):**

| ID | Action |
|---|---|
| **0** | **Wake-on-LAN to the laptop** |
| 1–3 | `{"ON":0/1/2}` — light channels on |
| 5–7 | `{"OFF":0/1/2}` — light channels off |
| 4, 8, 9 | `{"dim":0/1/2}` — dimmer modes |
| 10–14 | `{"fanSpeed":0..4}` |
| 15–26 | `{"ACcontrol":0..11}` — AC remote buttons (`ACTION_AC_BASE`=15) |

**This action ID space is your automation API's natural target vocabulary.** A schedule can
chain up to 4 actions (`MAX_ACTIONS`), staggered by `staggerDs` deciseconds (default 1.5 s).
The comment explains why: *"several relays latching on the same millisecond is a real
inrush/brownout risk on a shared supply."* **Respect this — never fire relay actions
simultaneously from your API.**

**Other implementation details worth knowing:**

- **Alarms/schedules in EEPROM**, magic `0xA51D`, 10 slots × 10 bytes at offset 8, plus
  stagger (offset 2) and boot counter (offset 4). The magic guards against a foreign flash
  image (e.g. WLED) being misread as live alarms.
- **NTP sync gate** — alarms are frozen until real wall-clock time exists;
  `MIN_VALID_EPOCH = 1767225600` (2026-01-01) rejects the 1970 fallback clock. NTP from
  `pool.ntp.org`, IST offset +19800 s, 15 s retry until locked then 300 s re-sync.
- **Non-blocking action queue** (12 deep) drained from `loop()` so the stagger never blocks
  OTA or the web server the way `delay()` would.
- **IR** on D7 via `IRremoteESP8266`, 12 buttons × 3 rolling codes each, 500 ms debounce.
  The rolling-code index is kept in step with the real handset by routing web and voice
  input through the same `{"ACcontrol":n}` path.
- **VC-02 voice** frames on D6, header byte `0x20`, 150 ms reassembly timeout.

**Security posture — read this before exposing anything:**

| Issue | Detail |
|---|---|
| **No authentication of any kind** | `guard()` only checks the `Host` header for DNS-rebinding. Any host on the LAN can `curl` `/toggleRelay?relay=1`. |
| Weak OTA password | `ArduinoOTA.setPassword("admin")` at line 833 |
| Hardcoded Wi-Fi credentials | plaintext SSID + PSK in source at lines 45–46 (value not reproduced here) |
| All state changes are `GET` | CSRF-able from any page you visit; also makes them cacheable/prefetchable |

`guard()` deliberately allows IP literals, single-label names and `.local` — the comment
explains a rebinding attacker needs a multi-label domain they own, so rejecting bare names
only locked out legitimate access. That reasoning is sound for rebinding but provides **no
authorization**.

**Recommendation:** put the new daemon in front of the ESP8266 as the *only* authenticated
entry point. Your D-Bus + HTTP automation API does auth, rate limiting, and action
validation, then speaks plain HTTP to `.111` on the trusted LAN segment. Do not add auth to
the ESP8266 — an ESP8266 doing TLS or HMAC per request will be slow and fragile. Also
consider switching the ESP to accept `POST` for state changes if you touch the firmware.

### 6.3 WLED + HyperHDR — and a live integration problem

**WLED — ESP32-C3 at `192.168.1.30`:**

| Check | Result |
|---|---|
| ICMP | ✅ responds (150–288 ms, high jitter) |
| TCP 80 | ✅ **accepts connections** |
| **HTTP response** | ❌ **times out — 0 bytes after 15 s** |
| `/json/info`, `/json/state`, `/json` | all hang |
| TCP 21324 / 5568 / 4048 | closed (correct — realtime protocols are UDP) |

⚠️ **WLED's HTTP JSON API is effectively unavailable while HyperHDR streams to it.** The
socket accepts but the application never responds. This is the classic ESP32 WLED failure
mode under continuous realtime pixel load: the UDP realtime path starves the async web
server.

> **CONFIRMED by controlled A/B, 18 Aug 2026.** With HyperHDR streaming: **0 of 15** HTTP requests
> succeeded and ping showed **83% packet loss**. With HyperHDR stopped, moments later and nothing
> else changed: **14 of 15** succeeded, **0% loss**. The starvation is real and severe.
>
> Wi-Fi signal was weak at the time (`rssi -76`, signal 48%), which plausibly worsens it — a
> stronger link might degrade less. But the mechanism is confirmed: 50 realtime packets/sec starves
> the ESP32-C3's web server.
>
> An earlier probe in this session got 12 of 12 responses during streaming and I briefly recorded
> this finding as refuted. That sample was unrepresentative and the conclusion was wrong — noted
> here because the mistake was overturning a measured finding without running the control first.


**Your own code already knows this.** `android-app/.../WledApi.kt` contains:

> *"Live override. While HyperHDR streams pixels, WLED ignores its own state, so…"*
> *"WLED's own `live` flag proved unreliable — it kept reporting a live source…"*

and the extension uses the `lor` (live override) key as the workaround.

**Design consequence — this is the single most important integration insight in §6: do not
talk to WLED directly. Go through HyperHDR.** HyperHDR owns the device, and fighting it for
the HTTP API will produce exactly the flaky behaviour already documented in your code.

**HyperHDR — on the laptop** (`/usr/bin/hyperhdr`, v22.0.0~44~beta2, pid 122621, running as
your user; config in `~/.config/HyperHDR/db/hyperhdr.db`, SQLite):

| Setting | Value |
|---|---|
| **LED device** | `{"type":"wled","host":"192.168.1.30","colorOrder":"rgb","refreshTime":20,"brightnessMax":true,"brightnessMaxLevel":255,"maxRetry":60,"restoreOriginalState":false}` |
| System grabber | `{"device":"auto","fps":20,"hardware":true,"monitor_nits":200,"videoMode":512}` |
| **JSON API** | **TCP `19444`** — listening ✅ |
| **Web UI / HTTP+WS API** | **TCP `8090`** (HTTPS `8092`) — listening ✅ |
| **Flatbuffers server** | **TCP `19400`**, `enable:true` — listening ✅ |
| Proto server | 19445, **disabled** |
| Raw UDP server | 5568, **disabled** |
| **MQTT** | **`enable:false`**, no host configured |
| Forwarder | disabled |
| **Auth** | `apiAuth:true`, `localAdminAuth:true`, **`localApiAuth:false`**, no IP whitelist |

⭐ **`localApiAuth:false` means local API calls need no authentication.** Your daemon can
drive HyperHDR immediately over `127.0.0.1:19444` with zero credential handling.

**Three integration surfaces, in order of usefulness:**

1. **JSON API on TCP 19444** — full control: set colour/effect at a priority, adjust
   brightness, enable/disable instances, query state. **This is how your automation API
   should control the ambient lighting.** HyperHDR's priority system means you can inject a
   colour at higher priority than the screen grabber for notifications, then release it —
   without ever touching WLED or fighting the live-override problem.
2. **Flatbuffers server on TCP 19400** (enabled) — push **raw frames** in. This is a
   genuinely exciting capability: you could stream *phone screen* frames into HyperHDR and
   drive your room lighting from the phone's content, or push arbitrary generated pixels
   (notification colour washes, media album art) as an ambient effect.
3. **HTTP + WebSocket on 8090** — same JSON API over HTTP/WS; easiest from the GNOME
   extension via libsoup, and WS gives you push state updates.

**MQTT is available but disabled with no broker.** Enabling it would let HyperHDR publish
state and accept commands over a broker — a clean bus if you later add more devices. But you
have no broker installed, and `19444` is strictly better for point-to-point control. Only
reach for MQTT if the device count grows.

### 6.4 `roomcontrol@rohit.local` — your existing extension (merge candidate)

Already installed and **enabled**: v1, 506-line `extension.js`, `prefs.js`, stylesheet,
GSettings schema. Declares `shell-version: ["45"..."50"]`.

**GSettings schema** — `org.gnome.shell.extensions.roomcontrol`:
| Key | Default |
|---|---|
| `node-host` | `192.168.1.20` |
| `wled-host` | `192.168.1.30` |

**What it does:** a top-bar indicator using `libsoup` (`Soup.Session`, 5 s timeout) that
polls `http://{node-host}/api/status` and `/api/getAlarms`, shows a status label and
schedule label, offers a WLED on/off switch, brightness slider, colour swatches, a live-
override (`lor`) toggle, and launches the ESP web UI via
`Gio.AppInfo.launch_default_for_uri`. It POSTs to `http://{wled-host}/json/state`.

⭐ **This is a working precedent for exactly the extension you're about to write** — top-bar
indicator, async HTTP without blocking the Shell, GSettings prefs, graceful offline
handling ("LED Strip (offline)"), and correct teardown (`session.abort()` in `disable()`).
Note it also had to fight `Pango.EllipsizeMode` truncating labels — a comment records that
menu items ellipsize by default and chopped *"Lights & F…"*.

**Recommendation: fold this into the new Shell extension rather than running both.** Two
extensions polling the same ESP8266 doubles load on a device with 37 KB free heap. Its
direct-to-WLED POSTs should also be re-pointed through HyperHDR per §6.3.

### 6.5 Android app — `android-app/` and `RoomControl.apk`

Kotlin + Gradle KTS, 14 `.kt` files, package `com.rohit.roomcontrol`, installed on the
phone. Includes `RoomViewModel.kt` (ESP8266 at `.111`), `WledViewModel.kt` + `WledApi.kt`
(WLED at `.112`, with `WledState`/`WledSeg`/`WledInfo` models and `WLED_SWATCHES` presets),
and `widget/RoomWidget.kt` (a home-screen widget hitting `.111`).

`AndroidManifest.xml` declares a `<queries>` entry for `ca.cgagnier.wlednativeandroid` — a
comment records that without it `getLaunchIntentForPackage()` returns null and the WLED
button silently fails (Android 11+ package visibility). A useful precedent for your new app.

⚠️ Not buildable right now — no `gradlew` wrapper, no `gradle`, no `javac` (§4.3).
`local.properties` points `sdk.dir` at `/home/rohi-s/android-sdk`.

### 6.6 How the automation API should talk to all this

Concrete recommendation based on the above:

| Target | Transport | Auth | Notes |
|---|---|---|---|
| ESP8266 relays/fan/dimmer/AC | plain HTTP GET → `192.168.1.20:80` | none available | **Daemon must be the auth boundary.** Respect the 1.5 s stagger; never fire relays concurrently. Mirror the 27-action `runAction` vocabulary. |
| ESP8266 schedules | `/api/saveAlarm`, `/api/getAlarms`, `/api/clearAlarm(s)` | none | 10 slots, 4 chained actions each. Consider whether your daemon should own scheduling instead and use the ESP only as an actuator — the daemon has a real clock and no EEPROM wear. |
| Laptop wake | ESP8266 `/wakeSystem`, or WoL direct to `de:ad:be:ef:00:09` | none | Already working per your note. The ESP already knows the laptop's MAC. |
| **Ambient lighting** | **HyperHDR JSON on `127.0.0.1:19444`** | **none needed** (`localApiAuth:false`) | **Do not talk to WLED directly** (§6.3). Use HyperHDR's priority system for transient effects. |
| Ambient raw frames | HyperHDR flatbuffers on `19400` | none | Push phone-screen or generated pixels as an ambient source. |
| Phone | your own protocol | your own | KDE Connect–compatible during development. |

The ESP8266 has **37 KB free heap** and a single-threaded `loop()`. Poll it gently — the
existing extension and Android app already poll it; adding an aggressive daemon poller on
top will hurt. Prefer event-driven updates and a slow status poll (the existing extension's
approach), and consider making the daemon the *single* client that everything else queries.

---

## 7. Network reality check

### 7.1 Laptop — on ethernet, confirmed

| Property | Value |
|---|---|
| Interface | `enp0s31f6` (Intel, PCI `0000:00:1f.6`) |
| **IPv4** | **`192.168.1.101/24`** |
| IPv6 LL | `fe80::f87b:30b2:fe5d:9c42/64` |
| MAC | `de:ad:be:ef:00:09` — **matches the ESP8266's WoL target** ✅ |
| Gateway | `192.168.1.1` (DHCP, metric 100) |
| **Link** | **100 Mb/s, full duplex, link detected** ⚠️ (see RISK 7) |
| MTU | 1500 (max 9000 — jumbo frames possible) |
| qdisc | `fq_codel` — good, active queue management helps latency |
| NetworkManager | `Wired connection 1`, connected |
| **Wi-Fi `wlp1s0`** | **DOWN / `unavailable`** ⚠️ |
| `p2p-dev-wlp1s0` | unavailable (no Wi-Fi Direct from laptop) |

**WoL:** you report it working, and the ESP8266 firmware confirms the loop — it sends a
magic packet to `de:ad:be:ef:00:09` (this exact NIC) on `192.168.1.255`. I could not read
`ethtool`'s wake-on setting (needs root), so I did not independently verify the NIC's WoL
flags.

### 7.2 firewalld — ports 1714–1764 are already open

**Nothing to change.** Active zone `FedoraWorkstation` on `enp0s31f6`:

```
services: dhcpv6-client samba ssh
ports:    1025-65535/udp  1025-65535/tcp     ← blanket high-port allow
forward:  yes
masquerade: no
rich rules: (none)
icmp-blocks: (none)
```

The `FedoraWorkstation` zone permits **all TCP and UDP ports from 1025 to 65535 inbound**.
Since KDE Connect uses **1714–1764**, it falls inside that range and is already reachable.
The `kdeconnect` firewalld service definition exists (`1714-1764/tcp`, `1714-1764/udp`) but
is not in the zone's service list and **does not need to be**.

Two caveats:
- **Ports ≤ 1024 are blocked.** Don't design any listener below 1025.
- This blanket rule is a Fedora Workstation default many consider too permissive. If you
  ever tighten it, you will then need to explicitly add the `kdeconnect` service.

### 7.3 UDP broadcast — sends fine, reception unverified, and 1716 is occupied

| Test | Result |
|---|---|
| `sendto 192.168.1.255:1765` | ✅ 11 bytes sent |
| `sendto 255.255.255.255:1765` | ✅ 11 bytes sent |
| Reception verified? | ❌ **no** — would need a listener (state change) |
| Broadcast-capable interface | ✅ `enp0s31f6` has `BROADCAST,MULTICAST,UP,LOWER_UP` |
| Subnet broadcast in use | ✅ yes — NetBIOS on `192.168.1.255:137/138`, and the ESP8266 sends WoL to `192.168.1.255` successfully |

Broadcast egress works and the ESP8266's WoL packets to `192.168.1.255` demonstrably reach
the laptop, so **subnet broadcast functions on this network in at least one direction**.
Inbound broadcast reception on a specific port is unverified but firewalld permits it (§7.2).

⚠️ **Port conflict — UDP 1716 is already bound:**
```
udp UNCONN 0 0 *:1716 users:(("gjs",pid=3925,fd=20))
```
That is **GSConnect** (running inside GNOME Shell's gjs) holding the KDE Connect discovery
port. **You cannot bind UDP 1716 while GSConnect is enabled.** For wire-compatible
development you must either disable the GSConnect extension, or run your daemon on a
different port and point the phone at it explicitly. Since testing each half against the
existing implementation is central to your plan, expect to toggle GSConnect on and off
frequently — script it.

Other notable listeners: HyperHDR on TCP 19444/19400/8090/8092 and UDP 5353/1900/47676;
`wsdd` on 3702/5357 (WSD discovery); mDNS 5353 shared by HyperHDR, WhatsApp Desktop and
systemd-resolved; something on TCP 27500.

### 7.4 Tailscale — not installed

`tailscale` / `tailscaled` binaries absent, no RPM, `tailscaled.service` inactive.

If you add it later: it gives you off-LAN reach without port forwarding, but its interface
does **not** carry subnet broadcast, so KDE Connect–style UDP discovery will not work over
it. You'd need explicit peer addressing. Worth it for "reach my laptop from anywhere",
irrelevant for same-room use.

### 7.5 Phone→laptop baseline measurements

| Metric | Value |
|---|---|
| Phone IP (Wi-Fi `wlan0`) | **`192.168.1.100/24`** — same subnet as the laptop |
| SSID / BSSID | `<home-ssid>` / `de:ad:be:ef:00:0f`, WPA2-PSK |
| Band / channel | **2417 MHz — 2.4 GHz, ch 2** |
| Standard | 4 (**802.11n**) |
| RSSI | −66 dBm |
| Tx / Rx link speed | **13 Mbps** / 52 Mbps (max supported 150/150) |
| Tx retries | 29 retried vs 15 successful |
| Cellular | `seth_lte0` `100.91.17.118/24` (CGNAT) + IPv6 |
| Latency laptop→phone, cold (20 pkts) | avg **2063 ms**, min 778, max 3541, **10% loss** |
| Latency phone→laptop, cold (20 pkts) | avg **1026 ms**, min 37, max 2736, 0% loss |
| **Latency laptop→phone, warm (60 pkts @0.1 s)** | **min 2.1 ms, avg 237 ms, max 1004 ms, 3.3% loss + 3 duplicates** |
| **USB (adb) sustained** | **~19 MB/s ≈ 152 Mbps** |
| USB (adb) burst | 33.5–35.4 MB/s |
| USB tethering | ❌ not measured |
| Throughput over Wi-Fi (iperf-style) | ❌ not measured — `iperf`/`iperf3` not installed, and a listener would be a state change |

The path is phone → AP (2.4 GHz, ch 2) → switch → laptop (ethernet, 100 Mb/s). Both are on
`192.168.1.0/24` so discovery and direct connections work; the problem is purely quality.

**Baseline for comparison, as requested:** Wi-Fi gives you **~13 Mbps nominal Tx with
237 ms average latency and 3% loss**. USB gives you **~152 Mbps with USB-2 latency**. That
is roughly **12× the bandwidth and orders of magnitude better jitter**. Measure USB
tethering to confirm, but the direction is unambiguous.

Also present: `dummy0`, `seth_lte1` (second SIM/APN). ESP round-trips are slow too —
`.111` avg 159 ms (63–322), `.112` avg 237 ms (151–288) — consistent with ESP Wi-Fi
power-save on the same congested 2.4 GHz network.

---

## 8. What I could not determine

Ordered by how much they matter. Each has the command that settles it.

| # | Unknown | Why | How to find out |
|---|---|---|---|
| 1 | **Does v4l2loopback actually load?** (BLOCKER 1) | You declined `modprobe`. Evidence is strong but circumstantial. | `sudo modprobe v4l2loopback && lsmod \| grep v4l2loopback`. If it fails: `sudo dmesg \| tail`, expect `Key was rejected by service`. Fix: `sudo mokutil --import /etc/pki/akmods/certs/<key>.der`, reboot, enroll. |
| 2 | **USB tethering throughput and latency** | Changes phone network state. This is the number that decides whether mirroring ships. | Enable USB tethering on the phone, then on the laptop `ip -br addr` to find the new interface, and measure with `iperf3` (needs install) or a `nc`/Python socket transfer. |
| 3 | **Does Mutter `RecordVirtual` work end to end?** | Creating a virtual monitor rearranges the desktop. | Small GJS or Python script: `ScreenCast.CreateSession` → `Session.RecordVirtual` → consume the PipeWire stream. Do it on a spare workspace. |
| 4 | **A2DP sink in practice** | Requires pairing the phone and switching profile. | Pair the phone, then `pactl list cards` and look for `bluez_card.*` with an `a2dp-sink` profile; `pactl set-card-profile` to select it. |
| 5 | **`/etc/pki/akmods/certs/` exact filename** | Directory is mode 0750 root:akmods; you're not in that group. | `sudo ls /etc/pki/akmods/certs/` |
| 6 | **Battery design capacity and cycle count** | `charge_full_design` / `charge_full` need root; `dumpsys batterymanager` gave nothing. | `adb shell su -c 'cat /sys/class/power_supply/battery/charge_full_design'` (needs root, which you don't have) — or Samsung Members app → Diagnostics. Health reports GOOD; rated is 5000 mAh. |
| 7 | **Why is `wlp1s0` unavailable?** | Would need `rfkill`/NetworkManager changes to test. | `rfkill list`, `nmcli radio wifi`, `dmesg \| grep -i iwl`. Matters if you ever want laptop-as-AP to fix BLOCKER 2. |
| 8 | **Why did the camera get "disabled by policy" today?** (RISK 6) | No read-only way to attribute the event. | Watch for recurrence: `adb shell dumpsys media.camera \| head -40`. Check Settings → Privacy → camera toggle, Knox/Secure Folder, and any work profile. |
| 9 | **Is inbound UDP broadcast actually received?** | Needs a listener socket. | `nc -ul 1765` on the laptop, broadcast from the phone. Or just watch GSConnect discover devices — it already proves the path. |
| 10 | **Complete camera FPS range lists** | `dumpsys media.camera` output truncated my capture (back exposes 10 ranges, I saw 6; front 8, saw 6). | Small camera2 app calling `CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES`, or `adb shell dumpsys media.camera > file` and read it whole. |
| 11 | **Real sustained phone encoder throughput** | The `media_codecs.xml` figures are vendor claims, and the T606 will throttle thermally. | Benchmark with a MediaCodec test app at 720×1600 and 1080p, measuring sustained fps over 5+ minutes while watching `dumpsys thermalservice`. |
| 12 | **Is USB tethering / Wi-Fi hotspot actually present in Settings?** | Not verified; near-universal on Samsung. | Check Settings → Connections → Mobile Hotspot and Tethering. |
| 13 | **NIC WoL flags** | `ethtool` wake fields need root. | `sudo ethtool enp0s31f6 \| grep -i wake` — expect `Wake-on: g`. You report WoL works, so this is confirmation only. |
| 14 | **Wi-Fi throughput number (not just link rate)** | No `iperf`, and a listener is a state change. | Once #2's tooling exists, run the same test over Wi-Fi for a like-for-like comparison. |

---

## 9. Recommended next steps

Cheapest, highest-information first.

1. **Settle BLOCKER 1** (10 min). Enroll the akmods MOK key and `modprobe v4l2loopback`.
   This unblocks phone-as-webcam and every future out-of-tree module.
2. **Measure USB tethering** (30 min). This decides the entire mirroring architecture. Do it
   before designing the transport layer.
3. **Smoke-test `RecordVirtual`** (1–2 h). Confirms phone-as-second-monitor without evdi.
   If this works, you have avoided the risk you were most worried about.
4. **Free up phone storage** (10 min). 1.3 GB will not survive development.
5. **Install the missing toolchain** — `java-25-openjdk-devel`, gradle, `gtk4-devel`,
   `libadwaita-devel`, `meson`, `cmake`, plus `gstreamer1-devel` / `libva-devel` /
   `libevdev-devel` / `libportal-devel` as needed. Add the Gradle wrapper to `android-app/`.
6. **Write the GSConnect toggle script.** You'll need it for every wire-compat test because
   of the UDP 1716 conflict.
7. **Swap the ethernet cable** (2 min). 100 Mb/s → 1 Gb/s is free performance.
8. **Prototype the HyperHDR JSON client** (1 h). `127.0.0.1:19444`, no auth. Fastest
   possible win for the automation API, and it validates the "go through HyperHDR, not
   WLED" decision from §6.3.

### Scope decisions this recon should drive

| Feature | Verdict on this hardware |
|---|---|
| Clipboard history + sync | ✅ **Green.** `Meta.Selection` is complete. Disable Clipboard Indicator. |
| Notification sync + categorisation | ✅ **Green.** Listener access proven on this device. |
| Automation API (D-Bus + HTTP) + ESP integration | ✅ **Green.** Best-understood, richest surface. Strong candidate to build first. |
| Media handoff | ✅ **Green** via MediaSession metadata + transport commands. ❌ **Not** via audio capture (§5.7). |
| Proximity lock | ✅ **Green.** Wake-capable proximity sensor exists. Coordinate with Caffeine. |
| Phone-as-webcam | 🟡 **Blocked on MOK enrollment**, then green. Packaging is already perfect. |
| Document scanner | 🟡 **Green with a caveat** — no manual camera control (RISK 5). Laptop-side processing was already the plan, so build on AE/AWB lock + max-res JPEG. |
| Phone-as-second-monitor | 🟡 **Promising** — Mutter `RecordVirtual` exists, evdi is a dead end. Needs the smoke test. Transport-limited to USB. |
| Screen mirroring, both directions | 🔴 **USB only.** Not viable over the current Wi-Fi (BLOCKER 2). Codecs are fine on both ends; the network is not. |
| Local-LLM automation composer | 🔴 **Weakest feature.** Small models, async UX only (RISK 8). Design for a swappable remote model. |
| Gyro / air-mouse / compass features | ⛔ **Impossible.** No gyroscope, no magnetometer (BLOCKER 4). Cut from scope now. |
