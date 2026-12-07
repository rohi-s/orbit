# PHASE 0 RESULTS

**Session date:** 2026-08-14
**Scope:** `PROJECT_PLAN.md` §7 Phase 0 and §8.1 / §8.2. No product code written.
**Companion docs:** `RECON.md` (hardware survey), `PROJECT_PLAN.md` (updated in place).

---

> ## ⭐⭐ UPDATE 3 — v4l2loopback RESOLVED (Secure Boot disabled)
>
> **Phase 0's exit criteria are now met. Both headline blockers are closed.**
>
> MOK enrollment proved impossible on this machine: the laptop's **Down arrow key is
> physically broken**, no external keyboard responded in the UEFI pre-boot environment on any
> port, MokManager's menu has no touchpad support, and this shim build does not honour
> `End`/`Home` either — so "Enroll MOK" (one item below "Continue boot") was unreachable
> across four attempts. Secure Boot was therefore **disabled in BIOS** instead.
>
> Verified before doing it, so nothing would break: **no LUKS/disk encryption at all**
> (`sda3` is plain btrfs), **no TPM-sealed unlock** (no `/etc/crypttab`), **no Windows
> dual-boot** (0 Windows boot entries). Worth stating plainly: since the disk is unencrypted,
> Secure Boot was protecting very little — a physically-present attacker could already read or
> modify the filesystem directly.
>
> Result:
>
> ```
> SecureBoot disabled
> lockdown: [none] integrity confidentiality        <- was [integrity]
> v4l2loopback 81920 0                              <- auto-loads at boot
> systemd-modules-load.service: active              <- was failing every boot
> ```
>
> **End-to-end proven, not just loaded:** wrote a `videotestsrc` pattern in via `v4l2sink` and
> read buffers back out via `v4l2src` — 30 buffers @ 640×480 (~32 fps) and 60 buffers @
> 1280×720 (~31 fps), both exit 0, device reporting the correct negotiated format. The
> phone-as-webcam pipeline works.
>
> **Two regressions found and fixed while doing it:**
>
> 1. **The loopback hijacked `/dev/video0`.** It loads early via `systemd-modules-load`, before
>    the USB webcam enumerates, so it took the conventional default device number — meaning any
>    app that blindly opens `video0` would get an empty virtual camera instead of the real
>    webcam. Fixed by pinning it: `/etc/modprobe.d/99-phoneintegration-v4l2loopback.conf` sets
>    `video_nr=9`, so the loopback is now `/dev/video9` and the real camera keeps the low
>    numbers. **Note there is no `/dev/v4l/by-id/` symlink for it** — v4l2loopback is a platform
>    device, not USB, so udev creates none. Address it by pinned number or by querying the card
>    label (`OBS Virtual Camera`), never by scanning for the first free `videoN`.
> 2. **`systemd-modules-load.service` had been failing on every boot** — half from the rejected
>    module, half from a stale DroidCam entry loading `v4l2loopback_dc`, a module that exists on
>    no installed kernel. Commented out in `/etc/modules-load.d/droidcam.conf` (backup at
>    `.bak`). The unit is now clean.
>
> ---
>
> ## ⭐⭐ UPDATE 4 — transport table complete, and the 5 GHz picture corrected
>
> **Phone→laptop measured at last** (the gap flagged in Update 2). The earlier failures were my
> harness, not the link: `/dev/zero` as a pipeline source on the phone silently produced nothing.
> A real file works. Byte-verified, 200 MB × 3 runs:
>
> | Direction | Throughput | Note |
> |---|---|---|
> | laptop→phone | **157.6 Mbps** (19.7 MB/s) | 300 MB verified |
> | **phone→laptop** | **~248 Mbps** (29.5 MB/s) steady | 124 Mbps on the first, uncached run |
> | RTT | **0.63–0.77 ms**, 0% loss | 200 pkts, two separate sessions |
>
> **Phone→laptop is the faster direction, and it is the one phone-screen mirroring needs** —
> ~31× the bandwidth required for 720×1600 H.264. USB 2.0's 480 Mbps ceiling is being used at
> ~52% efficiency, which is good. The first-run gap (124 vs 248) is page-cache cold on the
> phone reading from flash, worth remembering when benchmarking anything that streams from
> storage rather than from the encoder.
>
> **⚠️ USB tethering does not persist.** Android resets it whenever the cable is broken or the
> phone reboots — it is per-connection, not a saved setting. This directly affects §2.4's
> "detect the interface and promote the bulk plane automatically": the user must re-flip the
> toggle *every single time they plug in*. That is a significant UX wart for a shipped product.
> Mitigations to weigh in Phase 1: deep-link to the tethering settings panel when a cable is
> detected but no interface appears; or use USB accessory mode (AOA), which *can* negotiate
> automatically on connect at the cost of lower throughput and more code.
>
> **5 GHz — the phone does support it, but it is 802.11n 1×1.** Corrected with evidence:
>
> - The phone's own scan returned APs at 5745 / 5805 / 5240 / 5220 / 5200 MHz. A 2.4 GHz-only
>   radio cannot scan those channels, so the 5 GHz radio is confirmed.
> - But it was *associated* on **2437 MHz** — 2.4 GHz — because the SSID `uso_sg_5GHz`
>   broadcasts on both bands and the 2.4 GHz BSSID was much stronger (−49 vs −65 dBm). **The
>   SSID name is misleading; do not trust it as evidence of band.**
> - `Wi-Fi standard: 4` (802.11n), `Max Supported Tx Link speed: 72 Mbps` (HT20) — 150 Mbps at
>   home on HT40. Both indicate **single-stream 802.11n**. The laptop by contrast negotiated
>   **866.7 Mbps VHT-MCS 9, 80 MHz, 2 streams** (802.11ac) on 5 GHz, so the laptop half is
>   proven fast.
>
> **Net effect on the plan: a 5 GHz AP at home is worth buying.** Even capped at ~150 Mbps PHY
> (≈60–90 Mbps TCP), the phone would have ~10× the bandwidth mirroring needs. The home ceiling
> was 2.4 GHz congestion — 13 Mbps with 29 retries against 15 successes — not a hard radio
> limit. Latency remains unproven on a good link and is the thing that would actually decide it.
>
> **⚠️ New deployment scenario worth designing for: subnet isolation.** On this corporate
> network the phone (`192.168.1.5`, `uso_sg_5GHz`) and laptop (`192.168.0.41`, `USO Staff`) sit
> on **different subnets and cannot reach each other at all** — 100% packet loss. UDP broadcast
> discovery would fail completely. Guest and corporate networks routinely do this. The daemon
> needs a fallback to explicit pairing by address, and USB tethering conveniently sidesteps it
> entirely (which is another argument for the bulk plane being USB-first).
>
> ---
>
> ## ⭐ UPDATE 2 (earlier) — USB TETHERING MEASURED
>
> **The top blocker is resolved. §2.2's two-plane split is confirmed, decisively.**
>
> | Path | Throughput | RTT | Loss |
> |---|---|---|---|
> | Wi-Fi 2.4 GHz (RECON §7.5) | 13 Mbps | **237 ms** avg, 1004 ms max | 3.3% |
> | adb over USB (RECON §7.5) | ~152 Mbps | — | — |
> | **USB tethering (measured)** | **157.6 Mbps** laptop→phone | **0.771 ms** avg, 1.211 ms max | **0%** |
>
> Interface `enp0s20f0u2`, laptop `192.168.15.225`, phone `192.168.15.77` (usb0), route
> metric 101 so ethernet correctly stays the default. Throughput verified by byte count:
> exactly **314,572,800 bytes = 300 MB** arrived, in 15.23 s. Latency from 200 packets at
> 20 ms spacing: min 0.425 / avg 0.771 / max 1.211 / mdev 0.144 ms, zero loss.
>
> **Every §2.2 threshold is cleared with enormous margin:**
>
> | Requirement | Needs | USB tethering | Margin |
> |---|---|---|---|
> | Mirroring 720×1600 H.264 | ≥ 8 Mbps, jitter < 30 ms | 157.6 Mbps, mdev 0.14 ms | ~20× bw, ~200× jitter |
> | Virtual input | RTT < 50 ms | **0.771 ms** | ~65× |
> | Webcam 720p | ≥ 6 Mbps | 157.6 Mbps | ~26× |
>
> Latency is the headline: **~307× better than Wi-Fi** (0.771 ms vs 237 ms) with zero loss
> against 3.3%. Virtual input over USB will feel genuinely attached to your hand. Phase 5 is
> viable, and the bulk plane has a real transport.
>
> **Caveat — one direction unmeasured.** Only laptop→phone was measured end to end. The
> phone→laptop test kept failing (an `adb shell` pipeline quoting problem on my side, not a
> transport fault — a manual `nc` over the same link succeeded). RECON §7.5's
> `adb exec-out` figure of ~152 Mbps *was* phone→laptop and is consistent, so the link is
> almost certainly symmetric — but **phone→laptop is the direction that matters for phone
> screen mirroring**, so confirm it before Phase 5 with
> `tools/measure-tethering.sh`.
>
> Also settled: **`AudioMirroring` is `com.samsung.android.audiomirroring`** — a Samsung
> system package (uid 1000, `signature|privileged`) implementing Dual Audio / audio sharing,
> which asked for notification access because a Bluetooth device was just paired. Legitimate,
> unrelated to this project, and safe to decline.
>
> And: **the phone does support 5 GHz** (user-confirmed) — `<home-ssid>` simply has no 5 GHz
> radio. That reopens §2.3's 🔓 trigger as a real future option. See §6.3 correction.

---

## 1. ACTION REQUIRED FROM YOU — reboot and MOK enrollment

### 1.1 MOK password: `<redacted — see note>`

The akmods signing key has been imported and is **pending enrollment**. It cannot complete
without you at the boot screen — no process can drive MOK Manager.

```
Key      : /etc/pki/akmods/certs/public_key.der
           -> rohi-s_1777987651_c934f013.der
Subject  : CN=rohi-s_1777987651_c934f013, O=rohi-s, C=IN
Valid    : 2026-05-05 .. 2036-05-02
SHA1     : de:ad:be:ef:00:0b:de:ad:be:ef:00:0c:de:ad:be:ef:00:0d:4e:82
Password : <redacted>
```

### 1.2 What you will see at boot

1. Reboot. Before Fedora loads, a blue **MOK Manager** (shim) screen appears.
   *If you do nothing for ~10 seconds it boots normally and the enrollment is discarded* —
   so press a key when prompted.
2. Choose **Enroll MOK**.
3. Choose **Continue** (you can pick **View key 0** first to confirm the SHA1 above).
4. Confirm **Yes** when asked to enroll the key.
5. Enter the password: **`<redacted — see note>`**
   The keyboard is US QWERTY at this stage; the password is all lowercase letters and
   digits precisely so layout cannot bite you.
6. Choose **Reboot**.

### 1.3 Verify after the reboot

```bash
# should now list 2 keys (Fedora CA + your akmods key)
mokutil --list-enrolled | grep -c 'Subject:'

# the decisive test — this failed before enrollment
sudo modprobe v4l2loopback && lsmod | grep v4l2loopback
v4l2-ctl --list-devices          # expect a new "OBS Virtual Camera" node
```

If `modprobe` still fails with `Key was rejected by service`, the enrollment did not take —
re-run the import (`sudo mokutil --import /etc/pki/akmods/certs/public_key.der`) and repeat.

**Nothing else in this session needs a reboot.** I deliberately batched all reboot-requiring
work into this one item.

---

## 2. PHONE TAPS I NEED FROM YOU

Batch these in one sitting; several unblock each other.

| # | Tap | Unblocks | Notes |
|---|---|---|---|
| 1 | **Re-authorise USB debugging.** Unplug/replug, then accept "Allow USB debugging?" — tick *Always allow from this computer* | Everything below, plus items 5–8, 13 in §8.1 | ADB went `unauthorized` partway through this session and stayed that way |
| 2 | **Enable USB tethering.** Settings → Connections → Mobile Hotspot and Tethering → **USB tethering** | 🔴 **The single most important measurement in the project** | Then run `tools/measure-tethering.sh` — one command, does everything |
| 3 | **Free storage.** 1.3 GB of 22 GB left (94% full) | Dev builds, capture buffers, scanner images | Target at least 5 GB free |
| 4 | **Pair the phone to the laptop over Bluetooth** | §8.1 item 4 (A2DP sink) | Adapter already advertises `Audio Sink (0000110b)` |
| 5 | Check **Settings → Notifications → Special access → Notification policy access** exists and toggles | §8.1 item 5, focus sync | Just confirm the toggle is there and sticks |
| 6 | Check **Settings → Apps → Special access → Usage data access** | §8.1 item 6 | Same |
| 7 | Check **Settings → Wi-Fi → <home-ssid>** — does the network list show any 5 GHz SSID, and does the phone offer a band preference? | §8.1 item 13 — **decides whether a 5 GHz router is worth buying** | If the A03 is 2.4 GHz-only, a router changes nothing |

**On Shizuku:** you asked me to clear `/data/local/tmp/shizuku*` before testing the
unprivileged path. **I have not done this** — ADB was unauthorized before I got to it. The
files are still there (`shizuku/` dir and `shizuku_starter`, dated 2024-09-27). Removing
them needs ADB, so it is queued behind tap #1:

```bash
adb shell rm -rf /data/local/tmp/shizuku /data/local/tmp/shizuku_starter
```

**Also physical:** swap the ethernet cable (§7 item 7). The NIC negotiated 100 Mb/s full
duplex; the 840 G5's I219-V is gigabit. Free performance for every LAN feature.

---

## 3. EVERY STATE CHANGE I MADE

Complete and reviewable. Grouped by how easy it is to undo.

### 3.1 Packages installed (dnf, 48 packages, ~370 MB)

Explicitly requested:
`java-25-openjdk-devel`, `gtk4-devel`, `libadwaita-devel`, `meson`, `cmake`, `clang`,
`gstreamer1-devel`, `gstreamer1-plugins-base-devel`, `libva-devel`, `libevdev-devel`,
`libportal-devel`, `libportal-gtk4-devel`, `tesseract`, `iperf3`, `v4l-utils`

Pulled in as dependencies (33): `appstream-devel`, `check`, `check-devel`, `check-static`,
`clang-libs`, `clang-resource-filesystem`, `cmake-data`, `elfutils-devel`,
`gobject-introspection-devel`, `graphene-devel`, `java-25-openjdk`, `jsoncpp`,
`libdrm-devel`, `libgudev-devel`, `libpciaccess-devel`, `libunwind-devel`, `libvala`,
`mesa-libgbm-devel`, `mkfontscale`, `orc-compiler`, `orc-devel`, `python3-mako`,
`python3-markdown`, `python3-markupsafe`, `python3-setuptools`, `rhash`, `subunit`,
`subunit-devel`, `ttmkfdir`, `vala`, `vulkan-headers`, `vulkan-loader-devel`,
`xorg-x11-fonts-Type1`

Undo: `sudo dnf history undo last`

### 3.2 Installed outside the package manager (user-local, no root)

| What | Where | Why |
|---|---|---|
| Temurin JDK 21.0.12+8 | `~/.local/jdk/jdk-21.0.12+8` | Fedora 44 has no JDK 17/21; AGP 8.5.2 cannot use JDK 25 |
| Gradle 8.9 | `~/.local/gradle/gradle-8.9` | `terra`'s gradle is 9.7, far too new for AGP 8.5.2 |

Undo: `rm -rf ~/.local/jdk ~/.local/gradle`

### 3.3 Secure Boot / MOK

- **Imported** the akmods key into the MOK pending queue, password `<redacted — see note>`.
  Undo before reboot: `sudo mokutil --revoke-import`. After enrollment:
  `sudo mokutil --delete /etc/pki/akmods/certs/public_key.der`.

### 3.3b Secure Boot / BIOS — **done by you, recorded here**

- **Secure Boot: DISABLED** in BIOS (plus "legacy support" toggled). Consequence:
  `lockdown` went `[integrity]` → `[none]`, so unsigned/locally-signed kernel modules load.
  To reverse: re-enable Secure Boot in BIOS (F10). The akmods key is still on disk at
  `/etc/pki/akmods/certs/public_key.der` if you ever want to enroll it properly.
- No pending MOK request remains (`MokNew` absent, `mokutil --list-new` empty).

### 3.3c Config files written (root)

| File | Purpose | Undo |
|---|---|---|
| `/etc/modprobe.d/99-phoneintegration-v4l2loopback.conf` | `options v4l2loopback video_nr=9` — stops the loopback hijacking `/dev/video0` | `rm` the file |
| `/etc/modules-load.d/droidcam.conf` | commented out the dead `v4l2loopback_dc` line | restore from `droidcam.conf.bak` (created alongside) |

### 3.4 Kernel modules

- **`snd-aloop` loaded** (was not loaded before). Created `card 1: Loopback` with 2 PCM
  devices. This was the control test proving in-tree modules load fine under Secure Boot.
  Undo: `sudo modprobe -r snd_aloop`. It will not survive a reboot on its own.
- `v4l2loopback` load **attempted and rejected** — no lasting change.

### 3.5 Files created in the project folder

```
tools/gsconnect-toggle.sh     tools/clean-profile.sh
tools/measure-tethering.sh    tools/hyperhdr.py
daemon-skeleton/              (Cargo.toml, src/main.rs, target/ — ~1 GB of build artifacts)
android-app/gradlew           android-app/gradle/wrapper/{gradle-wrapper.jar,.properties}
android-app/app/build/…/app-debug.apk   (18.7 MB, rebuilt)
PHASE0_RESULTS.md             (this file)
PROJECT_PLAN.md               (edited in place — see §6)
```

`daemon-skeleton/target/` is large; `cargo clean` reclaims it.

### 3.6 Temporary changes, all reverted

| Change | Reverted? |
|---|---|
| GSConnect disabled + service stopped + masked (toggle test) | ✅ Re-enabled, service running, UDP 1716 re-bound (pid 185169) |
| 11 GNOME extensions disabled (clean-profile test) | ✅ All 13 restored, verified byte-identical, all `ACTIVE` |
| 5 virtual monitors created and destroyed (`RecordVirtual` tests) | ✅ All torn down; layout back to eDP-1 + HDMI-1 |
| HyperHDR colour injected at priority 100 (red/green/blue) | ✅ Cleared; grabber resumed automatically |
| `~/.local/state/phoneintegration/extensions.saved` | ✅ Removed on `clean-profile.sh exit` |

### 3.7 Not changed, though I had permission to

- **Wi-Fi left `rfkill` soft-blocked.** I staged a scan to answer the 5 GHz question but the
  polkit prompt went unanswered, so it timed out. State is exactly as I found it.
- No ESP8266 actuator endpoints touched — only `/api/status` reads, per your constraint.
- No reboot.

---

## 4. WHAT I MEASURED

### 4.1 v4l2loopback / Secure Boot — RECON's inference was correct

```
$ modprobe -v v4l2loopback
insmod /lib/modules/7.1.7-200.fc44.x86_64/extra/v4l2loopback/v4l2loopback.ko.xz \
       exclusive_caps=1 card_label="OBS Virtual Camera"
modprobe: ERROR: could not insert 'v4l2loopback': Key was rejected by service
[kernel] Loading of module with unavailable key is rejected
```

Supporting evidence:

| Check | Value |
|---|---|
| `/sys/kernel/security/lockdown` | `none [integrity] confidentiality` — **integrity active** |
| `CONFIG_MODULE_SIG_FORCE` | not set — *but lockdown enforces it regardless* |
| `CONFIG_MODULE_SIG` / `_ALL` / `_SHA512` | y / y / y |
| Control: in-tree `snd-aloop` | **loaded, rc=0** |

The `snd-aloop` control is what makes this conclusive: modules load fine, *this* module's
signature is untrusted. Exactly the diagnosis in RECON §1, now proven rather than inferred.

**DroidCam conflict — resolved, and it is a non-issue.** DroidCam uses a *differently named*
module, `v4l2loopback_dc`:

```
/etc/modprobe.d/droidcam.conf        options v4l2loopback_dc width=640 height=480
/etc/modules-load.d/droidcam.conf    v4l2loopback_dc
```

but **`v4l2loopback_dc.ko` does not exist anywhere under `/lib/modules/`**. It was never
built for these kernels. So there is no live conflict over `/dev/video*` today, and DroidCam
cannot currently work either. Both `modules-load.d` entries fail silently at every boot.

Also worth knowing: the distro ships
`/usr/lib/modprobe.d/98-v4l2loopback.conf` → `options v4l2loopback exclusive_caps=1
card_label="OBS Virtual Camera"`. Once enrollment succeeds, v4l2loopback will **auto-load at
boot** via `/usr/lib/modules-load.d/v4l2loopback.conf` with those options. `exclusive_caps=1`
is the right default for us — the device only advertises capture once a producer is
streaming, which is what browsers and video apps expect.

Current `/dev/video0`, `/dev/video1` are the built-in **HP HD Camera**, so our loopback will
land on `/dev/video2`+.

### 4.2 Mutter `RecordVirtual` — works, with two rules that matter

| Requested caps | Result | Virtual monitor created |
|---|---|---|
| `width=1920,height=1080` (no framerate) | ✅ 30 buffers, 25.4 fps | `Meta-0` 1920×1080 |
| `width=1280,height=720` | ✅ | 1280×720 |
| **`width=720,height=1600`** | ✅ | **720×1600 — the phone's exact panel** |
| `width=1600,height=720` | ✅ | 1600×720 |
| `width=1280,height=720,framerate=30/1` | ❌ `not-negotiated (-4)` | — |
| `width=720,height=1600,framerate=30/1` | ❌ `not-negotiated (-4)` | — |
| `width=3840,height=2160` | ❌ timeout, no buffers | — |

**Rule 1 — the consumer picks the resolution.** There is no fixed virtual monitor size;
whatever you negotiate is what Mutter creates. Phone-as-second-monitor can therefore match
the phone pixel-for-pixel, with no scaling.

**Rule 2 — never specify `framerate` in caps.** The stream advertises `framerate = 0/1`
(variable) and carries the real cap in `maxFramerate`. Asking for `framerate=30/1` fails
negotiation outright. This cost two failed attempts and looks exactly like "the API is
broken" if you do not know it.

During streaming, `org.gnome.Mutter.DisplayConfig` reported three monitors; after `Stop`, two
again. Teardown is clean.

The 25 fps figure is **not** a performance ceiling — screencasts only emit on damage and the
desktop was static. Real throughput needs moving content, in Phase 5.

### 4.3 HyperHDR priority system — validates §1.8 exactly

`tools/hyperhdr.py selftest`:

```
1. baseline   visible: prio=245 comp=SYSTEMGRABBER
2. inject     visible: prio=100 comp=COLOR ; grabber visible=false, active=TRUE
3. clear      visible: prio=245 comp=SYSTEMGRABBER

SELFTEST PASS — override=True demote=True auto-restore=True
```

The grabber remaining `active` while merely `visible=false` is the crux: it is demoted, not
stopped, so **there is nothing to save and nothing to restore.** HyperHDR also accepts a
`duration` (ms) so an injection can expire itself — the cleanest possible primitive for a
notification flash, with no timer in our daemon.

**New finding:** the grabber's owner is `PIPEWIRE_SYSTEM:auto`. HyperHDR is already
consuming a PipeWire screencast of the desktop continuously at 20 fps. Our mirroring will be
a *second* consumer on the same UHD 620 — the performance matrix (§4) must measure them
together, not against an idle GPU.

### 4.4 Build verification

| Target | Result |
|---|---|
| Android `clean assembleDebug` | ✅ **24 tasks executed** (genuine, not cached) → `app-debug.apk`, 18.7 MB |
| Rust `tokio + zbus + serde` | ✅ builds and runs |
| Rust `pipewire-rs` 0.8 (crates.io) | ❌ **fails** — `no field 'data' on type 'spa_pod_builder'` |
| Rust `pipewire-rs` git 0.10.0 | ✅ builds, `pipewire::init()` succeeds |
| Full stack together | ✅ builds, runs, reads live Mutter state |

The skeleton's live output:

```json
{ "screencast_version": 4, "remote_desktop_version": 1, "remote_desktop_device_types": 7 }
RemoteDesktop device types: KEYBOARD | POINTER | TOUCHSCREEN
```

My first attempt returned `remote_desktop_version: null` because I typed the property `u32`
when Mutter declares it `i`. Trivial, but a reminder that these private interfaces are not
self-describing at compile time and every property type must be checked against
`gdbus introspect`.

### 4.5 §8.1 unknowns resolved

| # | Unknown | Answer |
|---|---|---|
| 1 | v4l2loopback loads? | **No** — signature rejected. Fix staged, needs reboot |
| 3 | `RecordVirtual` end to end? | **Yes** — §4.2 |
| 10 | Why is `wlp1s0` unavailable? | **`rfkill` soft block.** Card is Intel 8265/8275 **dual-band AC**. `dmesg` shows it associated to <home-ssid>, hit `missed beacons exceeds threshold`, then deauthenticated "by local choice" — turned off deliberately. `rfkill unblock wifi` reverses it |
| 11 | What holds 2 `uinput` refs? | **`keyd`** — pid 790, two write fds, publishes `keyd virtual keyboard` + `keyd virtual pointer` |
| 13 (new) | Can pipewire-rs build here? | crates.io **no**, git **yes** |
| — | WoL flags | `Supports Wake-on: pumbg`, **`Wake-on: g`** — magic packet armed, matching the ESP8266's WoL target |
| — | akmods cert path | `/etc/pki/akmods/certs/public_key.der` → `rohi-s_1777987651_c934f013.der` |

---

## 5. STILL OPEN, AND WHY

| Item | Why it is still open |
|---|---|
| **USB tethering throughput** | Needs phone tap #2. **This is the one that matters** — it gates the whole transport design |
| v4l2loopback confirmation | Needs the reboot in §1 |
| A2DP sink | Needs the phone paired (tap #4) |
| Notification policy / usage stats / accessibility grants | Need phone taps #5, #6 |
| Phone encoder sustained throughput | Needs a MediaCodec test app; also gated on tethering |
| Camera "disabled by policy" | Unexplained. Needs recurrence to diagnose |
| Phone 5 GHz support | Needs ADB or tap #7 |
| Shizuku cleanup | Needs ADB (tap #1) |
| Laptop 5 GHz scan | Polkit prompt went unanswered; script ready to re-run |
| Ethernet cable | Physical |

**Why ADB died mid-session:** it worked for the whole RECON pass and the first part of this
one, then flipped to `unauthorized`. Most likely the phone was unplugged/replugged, or
revoked the key. Not a fault in anything we built.

---

## 6. WHAT THIS SHOULD CHANGE IN THE PHASE 1 DESIGN

Four things. Two are corrections to `PROJECT_PLAN.md` §1, already applied in place.

### 6.1 §1.2 was wrong about "zero new packages" — pin a git dependency

The daemon must pin `pipewire = { git = "https://gitlab.freedesktop.org/pipewire/pipewire-rs.git" }`
until 0.10 reaches crates.io. **Record the commit** (`9b54509e`) or builds stop being
reproducible. If a git dependency is unacceptable, the fallback is `gstreamer-rs` with
`pipewiresrc` — already proven working here, and arguably the better choice anyway since
every screencast path in this project goes through PipeWire → GStreamer regardless.

Worth considering now rather than later: if GStreamer handles capture, encode (VA-API) and
transport, the daemon may not need raw `pipewire-rs` at all.

### 6.2 §1.3 was wrong about how GSConnect runs — and it would have cost real time

GSConnect is a **separate D-Bus-activated systemd user service**, not part of gnome-shell.
Disabling the extension leaves UDP 1716 bound. Phase 1's very first pairing test would have
failed with "address already in use" while the extension appeared disabled — a genuinely
confusing hour. Now handled by `tools/gsconnect-toggle.sh`, which stops *and masks* the
service.

**Design consequence:** our own daemon should ship as a systemd user unit, and we should
decide explicitly whether it is D-Bus activated. GSConnect's behaviour is the cautionary
example — a D-Bus-activated service restarts the moment anything touches its bus name, which
makes "is it off?" a surprisingly hard question.

### 6.3 The 5 GHz escape hatch is real — but no longer urgent

*(Superseded by the update at the top of this file. Original concern: that the phone might be
2.4 GHz-only, making a 5 GHz router pointless. **That concern is resolved — the phone does
support 5 GHz.**)*

Both halves of the link are 5 GHz-capable: the laptop has an Intel 8265 dual-band AC card,
merely `rfkill` soft-blocked, and the phone can join 5 GHz networks. The missing piece is
just the AP — `<home-ssid>` has no 5 GHz radio, which is the whole cause of the 13 Mbps / 237 ms
ceiling.

But the priority has **inverted**. USB tethering now measures 157.6 Mbps at 0.771 ms with
zero loss, clearing every §2.2 threshold by 20–65×. Nothing is blocked on wireless. A 5 GHz
router is a convenience upgrade — mirroring without a cable — and is correctly filed as a
future purchase.

The architectural point stands and is now *more* clearly right: §2.3 specifies a link-quality
**probe** rather than a hardcoded "mirroring requires USB" rule. When a 5 GHz AP eventually
appears, the probe measures it and Wi-Fi mirroring enables itself with no code change. Do not
be tempted to simplify that into a USB check just because USB is currently the only fast path.

### 6.4 Two new load-bearing facts for Phase 2 and Phase 5

- **There are two monitors** — eDP-1 plus HDMI-1 (Samsung LF24T35, 1920×1080@60). RECON never
  enumerated displays, so §5.4 was written as if there were one. The Dynamic Island indicator
  needs a defined behaviour for multi-monitor (which panel hosts it, what happens when HDMI-1
  is unplugged), and `RecordMonitor` needs a connector name rather than an assumption.
- **HyperHDR is a permanent screencast consumer** at 20 fps. Every GPU and CPU budget in the
  performance matrix must be measured with it running, because that is the real idle state of
  this machine.

### 6.5 What has *not* changed

The core architecture survives Phase 0 intact. Fat daemon + thin extension, Rust,
`RecordVirtual` over evdi, `RemoteDesktop` over uinput, HyperHDR over WLED, H.264 as the only
mandatory codec — all either verified or untouched. The two corrections are implementation
details, not architectural reversals.

The one decision still genuinely at risk is **§2.2's two-plane split**, and only because the
number that justifies it (USB tethering throughput) has not been measured yet. If USB
tethering turns out to be slow — say it lands near the Wi-Fi figure rather than near the
152 Mbps adb figure — then the bulk plane has no transport at all on current hardware, and
Phase 5 should be deferred rather than designed around a link that does not exist.

---

## 7. TOOLS DELIVERED

| Tool | Purpose |
|---|---|
| `tools/gsconnect-toggle.sh` | `on` / `off` / `toggle` / `status`. Handles the extension *and* the systemd service. Verified: after `off`, a real `bind()` on UDP 1716 succeeds |
| `tools/clean-profile.sh` | `enter [UUID…]` / `exit` / `status` / `list`. Verified restore is byte-identical. `list` annotates each enabled extension with its conflict risk |
| `tools/measure-tethering.sh` | One-command USB tethering measurement. Auto-detects the interface, measures RTT and bidirectional throughput, prints a comparison against the RECON §7.5 baselines and the §2.2 decision thresholds. **Ready to run the moment tethering is on** |
| `tools/hyperhdr.py` | HyperHDR client: `status`, `color`, `effect`, `flash`, `clear`, `effects`, `selftest`. Documents the priority model. Reference implementation for the Rust daemon |
| `daemon-skeleton/` | Rust dependency spike. Proves the core builds and talks to Mutter; encodes the pipewire-rs finding |

Quick start after your reboot:

```bash
cd tools
./hyperhdr.py selftest             # should PASS
./gsconnect-toggle.sh status
./clean-profile.sh list
./measure-tethering.sh             # after enabling USB tethering
```
