# orbit-hub — the Dell OptiPlex 3060

Adopted 2026-09-14 as an always-on box, because the laptop sleeping is what breaks routines,
Tailscale and anything voice-shaped. Wake-on-LAN was how it was found; `de:ad:be:ef:00:08`.

## What it is

| | |
|---|---|
| Model | Dell OptiPlex 3060, service tag CFL5TR2 |
| CPU | i5-8500T — 6C/6T, **35 W TDP**, Coffee Lake, **AVX2** |
| RAM | 8 GB DDR4-2666 in DIMM2; **DIMM1 free** |
| Disk | Toshiba DT01ACA100, 932 GB, 7200 rpm. SMART `predictFailure=False`. The M.2/SSD is dead and gone. |
| Net | Realtek GbE **only — there is no Wi-Fi card**, so it lives wherever the cable reaches |
| Audio | Realtek codec, **output endpoints only. No microphone exists on this machine.** |
| Firmware | UEFI, BIOS 1.32.0, **Secure Boot ON** |

The `T` suffix is the reason this is worth keeping: ~10–15 W idle rather than the 40–60 W a desktop
usually costs, while still being roughly ten times a Pi's compute. AVX2 plus six real cores is what
makes local Whisper viable, which a Pi cannot do.

## Why it lags

Windows 11 idles at **3.6 GB of the 7.8 GB** and never stops touching a spinning disk — Defender,
the search indexer, telemetry. The disk is healthy; the OS is the problem. Storage-service calls
(`Get-Partition`, `Get-Volume`) hang outright over SSH, which is the same symptom from the outside.

## Remote access as it stands

* OpenSSH Server installed (`Add-WindowsCapability`), set to auto-start.
* Local admin `orbit`; key auth via `C:\ProgramData\ssh\administrators_authorized_keys`
  (the file Windows reads *instead of* `~/.ssh/authorized_keys` for administrators — and sshd
  refuses it unless the ACL is exactly SYSTEM + Administrators, which it now is).
* `ssh -i ~/.ssh/id_ed25519 orbit@192.168.1.10`.

## The Debian install, staged and not yet fired

Nothing has been destroyed. Windows is still the default boot entry.

* **Secure Boot is not being disabled.** The chain verifies end to end: Microsoft-signed shim
  (`bootnetx64.efi`) → Debian-signed `grubx64.efi` → Debian-signed installer kernel. So the BIOS
  never has to be opened, which matters on a machine with no monitor attached.
* **`ntfs` and `loopback` are compiled into Debian's signed grub.** That is the whole reason this
  works: the ESP is 100 MB with Windows already in it, and the kernel + initrd are 51 MB. They live
  on the NTFS partition instead and grub reads them from there. An external `ntfs.mod` could not be
  loaded — Secure Boot forbids unsigned modules, so only a monolithic grub can do this.
* **The preseed is embedded in the initrd**, appended as a gzipped cpio (the kernel concatenates
  gzip streams). No web server, no network fetch, nothing to time out.
* **The preseed deliberately stops before partitioning.** It answers everything unanswerable-in-the-
  dark — locale, keyboard, clock, static IP, mirror — and then loads `network-console`, which starts
  an SSH server *inside the installer*. The disk is the one irreversible step and there is no
  monitor, so it gets done by hand with eyes on it rather than by a recipe.

Laid down:

| Where | What |
|---|---|
| `S:\EFI\debian\` (ESP) | `bootx64.efi` (shim), `grubx64.efi`, `grub.cfg`, `font.pf2` — 3.3 MB |
| `C:\orbit-install\` | `linux`, `initrd.gz` (preseed appended) — 51 MB |
| UEFI | entry `{74505e00-573c-11f1-9976-c456dd8c70af}` → `\EFI\debian\bootx64.efi` |

`grub.cfg` carries a **Windows Boot Manager fallback entry**, and is copied to four candidate paths
because the signed grub's baked-in prefix cannot be read from outside the binary and a wrong guess
means a rescue prompt on a screenless machine.

### To fire it

```
bcdedit /set {fwbootmgr} bootsequence {74505e00-573c-11f1-9976-c456dd8c70af}
shutdown /r /t 5
```

`bootsequence` is **one-shot**. If the installer does not come up, power-cycling returns to Windows
on its own — no BIOS, no USB stick, no monitor. Then:

```
ssh installer@192.168.1.10      # password Orbit@1234
```

## Planned role

1. Tailscale subnet router, so the room answers when the laptop is asleep — the thing `#51` wanted.
2. Local voice: openWakeWord → faster-whisper `small.en` int8 → intent → Piper, talking to the ESPs'
   existing HTTP APIs. **Separate from Orbit's halted voice path**, which stays off.
3. Eventually `orbitd`'s home, so it stops depending on a laptop lid.

Bridging to *Google Assistant* or SmartThings is still the same wall as Matter: it needs a hub or a
cloud endpoint. This replaces that assistant locally rather than joining it.

---

# Session log — 2026-09-14 evening: seven reboots, not yet installed

**Nothing destructive has happened.** The disk has never been partitioned, Windows boots, and the
data on `E:` (label `shub` — the résumé, the Corel and FL Studio projects) is untouched.

## Faults found, each one real and each hidden behind the last

1. **grub.cfg at the wrong path.** The netboot `grubx64.efi` carries a baked-in prefix of
   `/debian-installer/amd64/grub`, read out of the signed binary. Four other locations were tried
   first. Without a config grub drops to a rescue prompt — on a keyboardless machine, a halt.
2. **Whole-disk BitLocker.** *Every* volume was `XTS-AES 128` encrypted with protection "Off", so
   Windows read them transparently and nothing looked unusual from inside. grub cannot read a
   BitLocker volume at all. `D:` was empty, so `manage-bde -off D:` finished in 20 seconds.
3. **No implicit `boot`.** Entries ended on `save_env` and GRUB's end-of-menuentry boot did not
   fire. Made explicit.
4. **The instrumentation was wrong twice, which cost two reboots.** All three entries first wrote
   the same variable `m`, so the last overwrote the evidence. Then sequential markers were read as
   proof of success — but **GRUB script does not abort on a failed command**, so they only proved
   execution reached that line. `if <command>; then` is the only construct that tests success.

## What the working instrumentation finally said

```
a=S-  r=hd0,gpt1  _L-_I-_Bret     search FAILED; root fell back to the ESP
b=N-  ip=         _L-_I-_Bret     net_bootp FAILED; no address
```

* **grub cannot read NTFS here** even after BitLocker was removed. It sees partitions — it reports
  `hd0,gpt1` — but `search --file` finds nothing on them.
* **grub's network stack gets no address**, so the HTTP route was dead too. Most likely the UEFI
  network stack / PXE is disabled in firmware, which cannot be changed from the OS.

`linux` and `initrd` were therefore never succeeding; both failures were upstream of them. The
kernel was never the problem: properly signed (`Debian Secure Boot Signer 2022 - linux` under
`Debian Secure Boot CA`), and the db does carry `Microsoft Corporation UEFI CA 2011`. **Secure Boot
was never the obstacle** — an early hypothesis in this file that turned out wrong.

## Where it was left

A 2 GB **FAT32** partition (`ORBITBOOT`, Volume 3, carved from the empty `D:`) holds
`\orbit-install\linux` and `initrd.gz`, FAT being the one filesystem grub provably reads here. That
attempt also failed to come back reachable; its marker has not been read yet.

| | |
|---|---|
| Boot entry | `{74505e00-573c-11f1-9976-c456dd8c70af}` -> `\EFI\debian\bootx64.efi` |
| One-shot | consumed on each attempt; **Windows is still the default** |
| Read the trace | `mountvol S: /S & type S:\debian-installer\amd64\grub\grubenv` |
| Back in | `ssh -i ~/.ssh/id_ed25519 orbit@192.168.1.10` |

## Recommendation for next session

**Attach a monitor and keyboard for ~15 minutes.** The blind approaches are exhausted: grub cannot
read NTFS, has no network, and the FAT32 route did not return either. A screen shows grub's error
text directly — the one thing seven reboots could not obtain. While in firmware, also set **AC power
recovery** and check the **UEFI network stack**; neither can be set from the OS.

After installation none of this recurs: Debian becomes the only OS, so there is no boot menu and no
input device is ever needed again.

## Unrelated, and good, from the same session

* The **INMP441 already on the ESP32-C3** works — `/api/status` reports
  `"audio":{"mic":true,"level":220}` — and `POST /api/mic?on=1&host=<ip>&port=<n>` streams
  **16 kHz mono 16-bit PCM over UDP to any destination**, exactly Whisper's native input. The hub
  needs no audio input hardware, which also settles where the cabinet lives: anywhere.
* **Backlog #66 is already done** (2026-08-30) — wake word, UDP mic streaming, three-tier
  recognition — then halted a day later at the user's request. This is a migration, not a build.
* **Correction to the plan earlier in this file:** `small.en` is wrong. PROJECT_PLAN §9a.2 measured
  `faster-whisper` `base` int8 at **0.80x realtime** and `small` at **2.15x** on the laptop's
  i5-8350U. The hub's i5-8500T is stronger, so `base` should sit near 0.4x with headroom. Start at
  **`base` int8, `beam_size=1`**.
* The C3's Wi-Fi is **-86 dBm**, marginal for a continuous 256 kbit/s UDP stream. The firmware
  counts dropped samples, so this is measurable — but if voice feels unreliable, look there before
  blaming the microphone.

---

## The screen session: a checklist, so it takes 15 minutes and not an evening

> **Superseded in part — read the 2026-09-15 morning section below first.** This list was written
> before the boot chain was proven to work. Steps 2 and 4 (grub rescue prompt, repairing Windows)
> are no longer the likely outcomes; the machine boots the installer. What the screen is for now is
> narrower: seeing why the *installer* dies before networking.

Everything is already staged. The point of the screen is to read **one error message** that seven
blind reboots could not obtain.

**State the machine was left in (2026-09-15, ~22:15):** halted, ARP-only, not returning to Windows
even after a power-cycle — which it *had* done reliably up to that point. Either Windows is running
a disk check after two forced power-offs, or the `diskpart` shrink/create disturbed the boot path.
Unresolved.

### In order

1. **Power on and watch the screen.** Do not press anything yet. Note whether it reaches Windows, a
   Dell error ("No bootable device", "Invalid signature detected"), or a `grub>` / `grub rescue>`
   prompt. That alone distinguishes every remaining hypothesis.
2. **If a grub prompt appears**, it is the richest possible outcome. Type `ls` — it prints every
   device grub can see. Look for the FAT32 `ORBITBOOT` volume. Then `ls (hdX,gptY)/` on each until
   `/orbit-install/` appears. That names the device the config should reference directly, removing
   the dependence on `search` that has failed throughout.
3. **If Windows boots**, read the marker first — it is the answer to the question the whole evening
   was spent on:
   ```
   mountvol S: /S & type S:\debian-installer\amd64\grub\grubenv
   ```
   `a=S+...L+_I+` with no `_Bret` means the installer **did** boot and the problem is
   network-console, not booting — a different and much easier fault.
4. **If Windows will not boot**, the boot path needs repair from a recovery environment: `bootrec
   /rebuildbcd`. Only reachable with a screen, which is why this list exists.

### While in firmware (F2) — things that cannot be set from the OS

* **AC power recovery → On.** A power cut must bring an always-on box back without a button press.
* **UEFI network stack / PXE → enabled.** `net_bootp` returning no address points here, and enabling
  it re-opens the HTTP install route as a fallback.
* **Secure Boot** can stay **on** — it was verified innocent (`Microsoft Corporation UEFI CA 2011`
  is enrolled, and the installer kernel is properly Debian-signed). Turn it off only to remove a
  variable, not because it is implicated.

### The honest option

If the screen is attached anyway, a **USB stick installer is far simpler than any of this** and
takes about twenty minutes start to finish. The remote route was worth attempting — it would have
cost nothing — but with a monitor in front of you it has no advantage left. The preseed, the static
address (`192.168.1.10`, `orbit-hub`) and the partitioning plan all carry over unchanged.

### After installation, none of this recurs

Debian becomes the only OS: no boot menu, no input device, ever. That requirement was never at risk
from any of the above.

---

# 2026-09-15 morning — the boot chain is solved; the installer is the remaining problem

## The decisive evidence

Marker from the first FAT32 attempt: `a=S+r=hd0,gpt6_L+_I+` — **no `_Bret`, no `c=fellback`**.
`boot` never returned and the Windows fallback never ran, which means **the kernel was launched**.
Shim, grub, search, load and boot all work. Everything diagnosed as a boot failure last night was
something else.

That also retracts two conclusions from the night before:

* **"grub cannot read NTFS"** — probably wrong. More likely the volume simply was not ready, or the
  same flakiness described below.
* **"it is halted at a firmware screen, we need a monitor to boot it"** — wrong. It was booting the
  installer each time.

## What replaced the FAT32 partition, and why

`ORBITBOOT` (gpt6) read correctly on one boot and refused on the next two, with:

* files **SHA256-identical** to the originals (verified both ends),
* the partition index **confirmed** as 6 against `diskpart list partition`,
* a healthy filesystem,
* and `root` set explicitly, so `search` was not involved.

No explanation was found and none is needed: everything moved to the **EFI partition**, the one
volume grub has read on *every* boot without exception — it loads `grub.cfg` from there and writes
the marker back to it each time. The config now performs **no `search` at all**, since grub's
default root is already that partition.

To make 48 MB fit in a 100 MB ESP:

* deleted `memtest.efi` and its `.mui` in ~20 language folders (the Windows Memory Diagnostic —
  optional; Windows boots without it), plus the stray `grub.cfg` copies from the prefix hunt;
* recompressed the initrd as **xz with `--check=crc32`** (the kernel's initramfs reader rejects
  crc64): 39 MB -> 34 MB. Gzip would not fit.

Result: `S:\orbit-install\{linux,initrd.xz}`, 2.4 MB spare.

## Where it stands, and the one thing still unknown

On the last attempt the machine **did not fall back to Windows for over seven minutes**. With
`fallback=1`, a failing entry returns to Windows in seconds — so the kernel booted and stayed
booted. But it never fetched `preseed.cfg` from the laptop's HTTP server and never answered on any
address.

So the installer starts and dies before networking, consistently. Candidates, none distinguishable
from the network:

1. a kernel panic after handoff (the xz initramfs, or the `auto=true`/`url=` cmdline),
2. d-i stopping on a question that `priority=critical` did not suppress,
3. the `r8169` NIC not coming up inside the installer.

**A screen answers this in seconds** — the installer prints its state to the console, and a panic or
a stuck question is visible immediately. That is now the only missing instrument, and unlike last
night the reason is specific rather than a shrug.

## Left in this state

The Dell is powered and running whatever the installer became; it is not reachable. Hold the power
button to switch it off — the disk is still untouched, and the next power-on returns to Windows
because the one-shot entry is consumed on each attempt.

Nothing has been partitioned. `E:` (label `shub`) is intact.


---

# What the screen is actually for, as of 2026-09-18

The Dell is **off or halted** — ARP answers, ICMP and SSH do not. Nothing is lost: the disk has
never been partitioned and `E:` is intact.

Since the checklist above was written, the boot chain stopped being a suspect. The marker proved
shim, grub, `search`, the kernel load and `boot` all succeed, and the machine sat booted for seven
minutes without falling back. **The installer starts.** It then dies before it reaches the network,
which is why nothing ever answers and no preseed is ever fetched.

So the screen has one job, and it is a thirty-second job:

**Power on and read what the installer prints.** It will be one of:

| What you see | What it means |
|---|---|
| A kernel panic trace | the xz initramfs or the cmdline — rebuild the initrd as gzip on a bigger boot partition |
| A blue/grey Debian installer screen asking something | `priority=critical` did not suppress a question; answer it on screen, or preseed that key |
| Installer reaches "Configure the network" and fails | the `r8169` NIC — needs firmware or a different driver path |

Any one of those names the fix outright. Photograph it if easier than transcribing.

### While in firmware (F2), two settings that cannot be reached from an OS

* **AC power recovery → On** — an always-on box must survive a power cut without a button press.
* **UEFI network stack → Enabled** — `net_bootp` returning no address points here.

Secure Boot stays **on**: verified innocent, with `Microsoft Corporation UEFI CA 2011` enrolled and
the installer kernel properly Debian-signed.

### The recommendation has not changed

With a screen and keyboard attached, **a USB stick install is simpler than everything staged here**
and takes about twenty minutes. The remote route was worth attempting while it was the only option;
it has no advantage once somebody is standing in front of the machine. The preseed, the static
address (`192.168.1.10`, `orbit-hub`) and the partitioning plan all carry over unchanged.

After installation none of this recurs: Debian becomes the only OS, so there is no boot menu and no
input device is ever needed again.

---

# 2026-09-18 — orbit-hub is real

Debian 13 (trixie) installed from a USB stick in about twenty minutes, after nine reboots of blind
remote attempts got nowhere. **The USB route was the right answer the moment a screen was available,
and I should have said so sooner and more firmly.** Everything staged remotely — the shim chain, the
xz initrd, the FAT32 partition, the instrumented grub configs — existed only to work around not
having a monitor, and none of it was needed in the end.

`youruser@orbit-hub`, kernel 6.12, 908 GB single partition. Windows and BitLocker are gone.

**Getting in, as of 2026-09-20:** `ssh youruser@192.168.1.10` — port **22**, key auth, no
password needed. The three older lines in this file (`orbit@`, `installer@`) are the Windows and
installer logins and are dead. One trap: this laptop's `known_hosts` carried only a
`[192.168.1.10]:1739` entry, left over from the Termux convention every phone here uses, so a plain
`ssh` failed with *"Host key verification failed"* on a host that was answering perfectly —
`ssh-keyscan 192.168.1.10 >> ~/.ssh/known_hosts` once, and it has been fine since.

## The number that was the whole point

| | Windows 11 | Debian 13 |
|---|---|---|
| RAM at idle | **3.6 GB** of 7.8 | **0.4 GB** of 7.6 |

That is the lag, explained and removed. No desktop packages are installed at all.

## What is set up

**Network — static, and it survives a reboot.** `192.168.1.10/24`, gateway `.1`, DNS `.1` + `1.1.1.1`.
Applied behind a `systemd-run --on-active=180` auto-revert so a bad config could not lock the box
out; the revert was cancelled once the link came back. Two traps found by rebooting rather than by
assuming: `dhcpcd` had been rewriting `/etc/resolv.conf`, and an ifupdown static stanza populates no
DNS at all without `resolvconf` — so the first reboot came up with an empty resolver and no
internet. Both fixed, then verified across two more reboots.

**Power, measured via RAPL rather than estimated:**

| State | CPU package |
|---|---|
| Idle (900 MHz, `powersave`, `intel_pstate`) | **0.2 W** |
| Transcribing (boosting to 3118 MHz) | **5.5 W** |
| Back to idle | 0.1 W |

So voice costs ~5.5 W for the second or two it runs, and nothing at rest. Whole-system draw is
dominated by the 3.5" HDD and the PSU, not the CPU — the `T` part is doing its job.

**HDD-friendly tuning**, since that drive is now the main wear item: `noatime` on root, journald
capped at 300 MB with a 5-minute sync interval so the head is not woken to record that nothing
happened.

**Tailscale** installed and configured as a **subnet router** for `192.168.1.0/24`, with IP
forwarding on and their UDP GRO tuning applied as a boot unit. **It is waiting for authentication** —
see below.

## The voice stack, and a measured correction

`faster-whisper` 1.2.1 / CTranslate2 4.8.2 in a venv at `/opt/orbit-voice`. The CPU has AVX2, F16C
and FMA across 6 real cores.

**The model choice changed, and this supersedes the recommendation in `WORKOUT_APP`-era notes and
in §Planned role above.** Benchmarked here against espeak speech, not a tone — a tone decodes almost
no tokens and flatters the result:

| Model | RTF | Transcript of *"orbit turn on the room lights and set the ambient mode to movie"* |
|---|---|---|
| `base` int8 | 0.15x | "...ambient mode to **move it**" — 12/13 words |
| **`small` int8** | **0.40x** | "...ambient mode to **movie**" — **13/13** |

`base` reproduced *exactly* the error PROJECT_PLAN §9a.2 recorded on the laptop. On the laptop
`small` was unusable at 2.15x; here it runs at 0.40x with 2.5x headroom, so there is no reason to
accept the worse transcript. **`small` int8, `beam_size=1`.**

### End to end, on real room audio

The C3's INMP441 streams to the hub and is transcribed:

```
{"ok":true,"streaming":true,"to":"192.168.1.10:5140","rate":16000,"format":"s16le-mono"}
136 datagrams, 4.35 s audio, lost 0, peak 2289/32767, RTF 0.387
```

**Packet loss was 0-0.4%**, which is far better than -87 dBm suggested. The weak link was the thing
I expected to be the problem and it is not — worth remembering before anyone moves an antenna.

Wire format, read out of `audio.h` rather than guessed: 4-byte big-endian sequence, then 512 samples
of int16 little-endian at 16 kHz — 1028 bytes, 32 ms per datagram. The sequence number is what makes
loss measurable, which is the difference between "quiet room" and "broken link".

### `orbit-listen`

A systemd service holding the model **resident** — `small` costs ~48 s to load cold and 1.4 s warm,
so paying it per command would make the thing useless. Idle cost of holding it: 0.1-0.2 W and about
600 MB of 7.2 GB free.

```
GET http://192.168.1.10:8770/health          model + readiness
GET http://192.168.1.10:8770/listen?secs=6   stream, capture, transcribe, return JSON
```

**Deliberately not built yet: no wake word, and it acts on nothing.** Both need a person in the room
to tune, and a service that fires relays from an untested transcript is a bad idea. This proves the
ear; the mouth and the hands come next.

## Verified by rebooting, not by hoping

Three reboots. Everything returns unattended in **55 seconds**: static IP, DNS, Tailscale, GRO
tuning, and `orbit-listen` ready. No keyboard, no monitor, no boot menu — the original requirement,
met.

## What needs you

1. **Authenticate Tailscale** — open `https://login.tailscale.com/a/1b5f221a015f96`, then approve
   the `192.168.1.0/24` subnet route in the admin console under Machines -> orbit-hub -> Route
   settings. That is what makes the ESPs reachable from mobile data.
2. **Say something to it** — `curl "http://192.168.1.10:8770/listen?secs=6"` while speaking, so the
   transcript can be checked against a real voice rather than espeak. Gain is adjustable per request
   (`&gain=16`) if it comes back quiet.
3. **BIOS, if not already done** — AC power recovery On, UEFI network stack Enabled.

---

# 2026-09-18 evening — the speaker is off for good, and the C3 microphone is not enough

## No sound can come out of this machine

Asked for directly: *"can you please not use dell's speaker? ... its in a location where i dont want
anywhere to hear it."*

Not using it is a promise; removing the ability is a guarantee. So:

* `espeak-ng` **purged** — I had installed it for the model benchmark and it had no business staying.
* The sound hardware is **blacklisted** in `/etc/modprobe.d/blacklist-orbit-audio.conf`
  (`snd_hda_intel`, the codecs, `soundcore`).

Verified after a reboot: `/proc/asound/cards` reads **`--- no soundcards ---`**, `/dev/snd` holds
only `seq` and `timer` — no playback node at all — and neither `aplay` nor any speech binary exists.
A package installed later cannot make this machine talk by accident.

**Audio out belongs on the laptop** until a standalone solution exists. Audio *in* needs none of
this: it arrives as UDP from the network, not from a capture device.

## The finding that matters: the C3 cannot be the assistant's ear

The microphone itself is **good**. Measured on the signal, not guessed:

```
peak 13480/32767   rms 2447   clipped 0   dc offset 88
energy: <100Hz 4.4%   100-300Hz 6.9%   300-3400Hz (speech) 62.8%   >3400Hz 25.9%
loudest tones: 420-430 Hz      <- voice fundamentals
```

That is a properly levelled, speech-shaped signal. **Delivery is what fails.**

| Condition | Result of an 8 s capture |
|---|---|
| Laptop streaming ambient LED frames to the C3 | **capture fails entirely** |
| Laptop stream stopped | 8.16 s, 255 datagrams, 9% loss — then 0.96 s on the next run, then 0.13 s |

The C3 reported **`dropped_samples: 118049` against `sent_bytes: 129528`** — it discarded roughly as
much audio as it managed to send. It is a single core driving 99 LEDs at 57 fps, receiving realtime
frames from the laptop on one UDP socket, and trying to send 256 kbit/s of audio out of another, at
-78 to -87 dBm. Something had to give and it is the audio.

Whisper's output confirms it from the other end: `'Kiitos.'` and `'pa va ver que a mo secta pareía.'`
— hallucinations on fragments, which is what a recogniser does when handed 0.9 s of a 6 s sentence.

**So this validates the instinct that a dedicated microphone is needed.** The C3 path is a fine
demonstration and a useful test rig; it is not something to build an always-listening assistant on.
The realistic options, in order of honesty:

1. **A USB microphone on the hub** — the plan already, once the cabinet can take one. Removes the
   radio, the shared core and the LED contention in one move.
2. **A second ESP32 doing nothing but audio** — no LEDs, no realtime stream. Plausible, and it keeps
   the microphone where the person is.
3. **Pausing the ambient stream during capture** — makes it work today, at the cost of the strip
   freezing during every command. A hack, recorded so nobody re-derives it as a good idea.

## Housekeeping from the same session

* **The Wi-Fi outage was not the hub.** Its firewall tables were empty, proxy ARP off, `tailscale0`
  unaddressed, no IP conflict — and the ESPs dropped at the same time as the phones, which points at
  the access point, not at clients. A router power-cycle fixed it. My repeated `/24` ping sweeps are
  a plausible trigger on a Mercusys MW301R and I have stopped doing them; every address worth
  knowing is recorded now.
* **The C3 dropped off Wi-Fi for 29 s during testing but did not crash** — `boots` stayed at 36 and
  uptime kept climbing.
* Its brightness was disturbed by my test commands (255 -> 31 -> 15) and has been **restored to 255**
  with the Orbit Sunrise effect still running.
* `orbit-listen` now logs what it heard, so a transcript can be checked against what was said.
  `ORBIT_LOG_TEXT=0` in the unit reduces that to metrics only.

## Tailscale is live

`100.116.17.38`, `orbit-hub`, online and authenticated. **One thing remains:** the
`192.168.1.0/24` subnet route is advertised but **not approved** — until it is, the tailnet reaches
the hub but not the ESPs behind it. Approve it at `login.tailscale.com` under
**Machines -> orbit-hub -> ... -> Edit route settings**.

---

# 2026-09-19 — retraction: the C3 microphone is fine, and the real limit is a firmware constant

**The section above titled "the C3 cannot be the assistant's ear" is wrong and is retracted.** It was
written from measurements taken while the Wi-Fi was sick — the router had just been power-cycled, the
C3 was at -87 dBm and dropping off the air entirely. Re-measured on a healthy network at -78 dBm,
the picture is the opposite.

## What clean measurement shows

| Condition | 8 s capture |
|---|---|
| Strip ON (57 fps, brightness 255), daemon **running** | 7.49 s, 234 datagrams, **0.0% loss** |
| Strip ON, daemon **stopped** | 7.49 s, 234 datagrams, **0.0% loss** |
| Strip OFF, daemon stopped | 7.46 s, 233 datagrams, **0.0% loss** |

**60 seconds continuous: 1750 datagrams, 0 lost, 290-292 per 10 s window — perfectly even.**

So LED rendering costs nothing, the laptop's ambient stream costs nothing, and the radio at -78 dBm
loses nothing. Every earlier conclusion to the contrary came from confounded data.

## The one real limit, and it is arithmetic

Audio still arrives ~7% short of wall-clock, with **`dropped_samples: 0`** — so nothing overflows
the ring and nothing is lost in flight. The C3 never *reads* it:

```
MIC_READ_SAMPLES 32  x  MIC_MAX_READS_PER_LOOP 8   = 256 samples per loop pass
58 loop passes/s     x  256                        = 14,848 samples/s captured
MIC_SAMPLE_RATE                                    = 16,000 samples/s produced
                                        shortfall  = 7.2%   (measured: 6.9%)
```

The I2S read is starved at the read stage, so roughly one sample in fourteen is never taken off the
peripheral. It appears not as a gap but as a **silently time-compressed stream** — micro-splices
spread through the audio, which is exactly the kind of degradation that clips the ends of words
without looking like anything is wrong.

**The fix is a firmware constant, not hardware.** Raising `MIC_MAX_READS_PER_LOOP` from 8 to 12 gives
22,272 samples/s of headroom at the current loop rate — comfortably above 16,000 — and costs a few
hundred microseconds per pass only when the microphone actually has data waiting. It needs a reflash
of the C3, which is the awkward part (BOOT button, see `HARDWARE_REDESIGN` §6).

## What this means for the wake word

**The C3 still cannot run the wake word itself.** It is a single 160 MHz RISC-V core with ~400 KB of
RAM; Espressif's own WakeNet requires an ESP32-S3, and `BACKLOG` #66 already recorded this retreat
("openWakeWord on the laptop because the C3 cannot carry a model"). That has not changed.

But it no longer needs to. The proposal — *"the moment it hears the wake command, stop other
activity, go static, transmit, then return"* — was designed around a bottleneck that does not exist.
**Continuous streaming already works at 0% loss with the strip at full brightness and the ambient
feed running.** So the architecture is simply:

```
  C3: streams continuously, changes nothing about what it is already doing
  hub: openWakeWord on the stream -> on wake, buffer the utterance -> Whisper small -> intent -> act
```

No mode switching, no pausing the strip, no coordination protocol. The hub has six idle cores and
the stream costs it almost nothing.

The cost of always-on streaming is 256 kbit/s of continuous Wi-Fi, which measured clean for a
minute straight, and the C3's existing load, which measured unchanged.

---

# 2026-09-19 — always-listening voice is live

`orbit-wake` runs on the hub as a systemd service: it holds the C3's UDP stream open permanently,
runs openWakeWord over it, and on a detection captures the utterance, transcribes it with Whisper
`small`, matches an intent and acts on the ESPs.

```
GET http://192.168.1.10:8771/health   wake word, detections, stream state
GET http://192.168.1.10:8771/recent   the last 25 events, with transcripts
```

`orbit-listen` is **disabled** — the C3 streams to exactly one address, so the two services cannot
both own the microphone. `orbit-wake` is the superset.

## Three gates before anything switches

A misheard sentence must not be able to switch mains relays, so:

1. **the wake word**, at a threshold above the noise floor;
2. **a tight intent pattern** — not a fuzzy best guess. Unmatched text is logged and discarded,
   because "it did something odd" is much worse than "it did nothing";
3. **absolute commands only** (`/api/setRelay?on=0|1`), never a bare toggle, so a command repeated
   after a dropped reply cannot invert the room. `CLAUDE.md`'s standing rule, and it matters most
   here because nobody is watching a screen when this fires.

The **AC is deliberately unreachable by voice** — an IR device with no state feedback, where a
misfire is invisible and slow to undo.

Intent matching was tested against realistic transcripts, **16/16 correct**, including rejecting the
two Whisper hallucinations this project has actually seen (`'Kiitos.'`, `'pa va ver que a mo secta'`)
and rejecting "turn on the air conditioner".

## "Hey Orbit" is trained — and is not yet good enough to use

The unfinished training from `CHANGELOG` was resumed and **completed all 10,000 steps** (12 minutes,
not the estimated 35). It emitted `hey_orbit.onnx` + `.onnx.data`, staged on the hub at
`/opt/orbit-voice/models/`. The run then failed on `convert_onnx_to_tflite` for want of `onnx_tf` —
which does not matter, because the trainer's own docstring says TensorFlow is deliberately absent and
Orbit loads ONNX.

Validated against 120 positives and 200 negatives:

| Threshold | Recall | False-fire |
|---|---|---|
| 0.10 | **65.0%** | 0.50% |
| 0.20 | 62.5% | 0.50% |
| 0.50 | 54.2% | 0.50% |

**Recall caps at about 65-72% however low the threshold goes.** Roughly one "Hey Orbit" in three
would be missed. `hey_jarvis`, by comparison, was measured at **0.94-0.99 in this room**.

And that 65% is the *optimistic* reading: the positives are piper-generated synthetic voices, so this
tests the model against the same distribution it trained on — the weakest possible test.
`HINDI.md` §6 flagged precisely this: *"Whether Rohit's 'Hey Orbit' lands inside that distribution is
untested and untestable right now."* It still is.

**So `hey_jarvis` stays live** and `hey_orbit` is staged for a real-voice test. To try it:

```
sudo systemctl edit orbit-wake     # ORBIT_WAKE_PATH=/opt/orbit-voice/models/hey_orbit.onnx
                                   # ORBIT_WAKE_THRESHOLD=0.10
```

If real speech scores like the synthetic clips, the fix is more training data with the user's own
voice in it, not more steps — the model has converged, it has simply learned a distribution that may
not contain him.

## The firmware fix did not land

`MIC_MAX_READS_PER_LOOP` 8 -> 12 is committed in `config.h` and built, but **three OTA attempts
failed** — see `GOTCHAS.md`. The C3 still captures ~7% short. Needs a USB session.

---

# 2026-09-19 — correction: continuous streaming crashes the C3, and the cause is probably power

**Reported by the user: the ESPs had gone unreachable.** They were right and it was my doing.

`orbit-wake` held the microphone stream open **permanently**. After roughly twenty minutes of that:

* `192.168.1.30` (C3): **100% ping loss**, HTTP timing out at 35 s
* `192.168.1.20` (ESP8266): completely fine, 0% loss

Stopping the stream brought the C3 back within five seconds — but `boots` had gone **36 -> 37** with
uptime reset to 196 s. It had not merely been busy. **It rebooted.**

## I swung too far, twice

* On 2026-09-18 I concluded the C3 could not carry the microphone at all. That was measured while
  the Wi-Fi was sick and was wrong.
* On 2026-09-19 I retracted it and said the microphone path was fine. Also wrong — I had tested
  **60 seconds** of streaming and never tested whether the node stays *alive* through sustained use.

The truth is narrower than either: **short captures are reliable; continuous streaming is not.**
8 to 60 second bursts run at 0% loss with the strip at full brightness. Twenty minutes kills it.

## Why it is probably power, not CPU

`reset_reason` reads `POWERON` rather than a watchdog — which is what a **brownout** looks like from
the inside. And `HARDWARE_REDESIGN.md` §5 predicted exactly this failure, before any of it happened:

> exceeding [the strip's power budget] does not merely dim the strip — **it browns out the C3 that is
> holding the Wi-Fi link**, so the failure presents as a network fault.

99 LEDs near full brightness, plus a Wi-Fi radio transmitting at a high duty cycle continuously, on a
shared supply. Short bursts of TX fit inside the headroom; a permanent one does not. That also
explains the **three failed OTA attempts** — sustained transmit, at full brightness, is the same
load, and the failure point moved around exactly as a marginal supply would predict.

This is a hypothesis with strong supporting evidence, not a measurement. **The test that would settle
it:** stream continuously with the strip at brightness ~40 instead of 255. If it survives where full
brightness crashed, it is the supply. That deliberately stresses the user's hardware, so it is left
for a moment when somebody is watching rather than run unattended.

## What is running now

* `orbit-wake` **stopped and disabled** — it would otherwise resume streaming on every hub boot and
  crash the node again.
* `orbit-listen` **re-enabled** — on-demand capture, `:8770/listen?secs=N`. Proven safe: bursts, not
  a permanent stream.
* Strip restored: on, brightness 255, Orbit Sunrise.

## What this means for always-listening voice

**It needs a microphone that is not on the strip controller.** Not because the C3 cannot do the work
— it does 0% loss while rendering — but because the node cannot hold a continuous radio load on that
supply. A USB microphone on the hub, or a second ESP with no LEDs attached, removes the coupling
entirely. Until then, voice is **on demand**, which works today and cannot destabilise anything.

---

# 2026-09-19 — `orbit-room`: the room no longer depends on the laptop being awake

This is what `BACKLOG` #51 was actually for. Tailscale made the *network* reachable from anywhere;
nothing on the hub could switch anything, so a routine firing at sunset still died if the lid was
shut. Now:

```
GET  http://192.168.1.10:8772/          the route list
GET  http://192.168.1.10:8772/state     measured relays, fan speed, strip
POST http://192.168.1.10:8772/light?on=1|0
POST http://192.168.1.10:8772/night?on=1|0
POST http://192.168.1.10:8772/fan?on=1|0
POST http://192.168.1.10:8772/fan/speed?n=1..4
POST http://192.168.1.10:8772/strip?on=1|0
POST http://192.168.1.10:8772/strip/brightness?n=0..255
POST http://192.168.1.10:8772/wake      the ESP8266's own Wake-on-LAN
```

Bound to `0.0.0.0`, so it answers on the LAN **and** on the tailnet (`100.116.17.38:8772`) — verified.

Verified end to end: night light off -> `on=1` -> `/state` reports `night: true` from **`src:
"measured"`**, i.e. the optocouplers rather than an assumption -> `on=0` -> `false`. 32-36 ms per
call.

## Constraints carried over rather than reinvented

* **Absolute commands only.** Never a bare `/toggleRelay`; a retried request must not invert the room.
* **One relay per request, never batched.** The inrush stagger lives in the ESP8266's firmware and
  the standing rule is not to add a second one — so this never fires two relays itself.
* **Health-check over HTTP, never ping.** Measured this session: the ESP8266 showed **100% ICMP loss
  from one host and 0% from another while HTTP worked from both**. Pinging it reports a fault that
  is not there.
* **No authentication, matching the estate.** The ESPs have none, and `esp.rs` records the LAN as
  trusted-by-assumption; anyone who can reach this can already reach the nodes directly.
* **The AC is not exposed** — IR, no state feedback, misfires invisible and slow to undo.

## A bug worth recording

The first version truncated every response body to 300 characters *and then parsed the truncated
string*. The relay node's reply is short so it worked; the strip's is longer so it silently reported
`{"error": "unparsed"}` while the device was healthy and answering in 52 ms. **Truncation is a
presentation concern and must never touch the data being parsed.**

## Service state, confirmed across a reboot

| Service | State | |
|---|---|---|
| `orbit-room` | active / enabled | room control |
| `orbit-listen` | active / enabled | on-demand voice capture |
| `orbit-wake` | **inactive / disabled** | always-listening — leave it off until the mic moves off the C3 |
| `tailscaled` | active / enabled | `100.116.17.38`, subnet route approved |

---

# 2026-09-19 — firmware flashed, and three things measured that change how voice behaves

## The flash took, over USB, first try

Eleven seconds: 1,281,728 bytes, "Hash of data verified", `boots` 37 -> 38. The same image that
failed three OTA attempts. Both fixes are on the device — `MIC_MAX_READS_PER_LOOP` 12 and the
`fxBpm` brightness clamp.

**The microphone fix is confirmed on hardware.** A 20 s capture, before and after:

| | Before | After |
|---|---|---|
| Audio delivered | 18.6 s | **19.65 s** |
| Shortfall | 6.9% | **1.8%** |

With the microphone board reconnected the node sends ~590 datagrams in 20 s — about 15,900
samples/s against 16,000 produced, i.e. it now keeps up. `dropped_samples` stayed 0 throughout.
What shortfall remains is stream start-up, not starvation.

## Whisper's repetition loop is real, and it is the dominant failure mode of an always-on mic

`BACKLOG` #64 recorded a **23,224 ms** repetition loop ("light red." x75). Measured again here:
**52.6 s to transcribe 6 s of quiet room audio**, RTF 10.2. A decoder given nothing to anchor on
generates until it hits a limit, and for an always-listening microphone *a room with nobody talking
in it is the common case*, so this is not an edge.

Three guards now, in `listen.py`:

1. **An RMS gate before Whisper is called at all.** Below the floor the request returns in 0.0 s
   with `"skipped": "below the speech floor"`. This removes the entire failure mode for pennies.
2. `condition_on_previous_text=False` — without it the decoder feeds its own output back in and a
   stutter becomes a spiral.
3. A length sanity check: a transcript longer than the audio could plausibly hold is collapsed
   repetition, not speech, and is discarded.

Also fixed: the model is now **warmed** at load. Loading weights is not the whole cost — the first
real inference pays for lazy allocation inside CTranslate2, which is why the first command after any
restart took 18 s.

## Do not raise the microphone gain

Measured against room noise at three settings:

| Gain | Peak | Outcome |
|---|---|---|
| 2x (default) | 10,233 | below the speech floor, skipped |
| 8x | 20,072 | transcribed, empty |
| **16x** | **32,767 — hard clipping** | hallucinated *"That's your neck."* |

16x clips on room noise **before anyone speaks**, and a clipped signal is what produces confident
nonsense. The INMP441's own docs put its sensitivity at -26 dBFS/94 dB SPL; the converter's range is
not the thing that is short. **Leave `stream_gain_q8` at 512.**

## What is still unverified

**That it transcribes this user's actual voice.** Every capture so far has been an empty room. The
silence floor (RMS 900, against a room that idles at 610-790) is a first guess and wants calibrating
against real speech — if a spoken command is skipped as "below the speech floor", that number is too
high, and it is one environment variable.

---

# 2026-09-20 — voice works, on the hub's own microphone

`orbit-wake` is live and always listening. `"Hey Jarvis" -> "turn on the light"` switches the relay.

```
wake 0.74  ->  "Turn on the light."                      -> main light on
wake 0.62  ->  "Turn off the light"                      -> main light off
wake 0.96  ->  "Turn on the nightlight."                 -> night light on
wake 0.77  ->  "Can you turn off the nightlight please?" -> night light off
```

Natural phrasing works — that last one was not designed for.

## The microphone, and how long it took to find the settings

The front-panel headset jack does work. Getting there took most of a session because three separate
things were wrong at once and each masked the others.

**Final settings, every one chosen by measurement:**

| | | why |
|---|---|---|
| Input Source | `Headset Mic` | a 4-pole headset's mic is the **headset** contact. `Headphone Mic` is the retask for a 3-pole mic and reads dead — 0.97x response to speech |
| Headset Mic Boost | **1** | the floor jumps **94 -> 1461** between boost 1 and 2. SNR 27.8 dB at boost 1, 18.1 dB at boost 2 |
| Capture | ~~**45**~~ **20** (2026-09-24) | 45 gave the best SNR *in a quiet room*. The room is now ~25 dB louder and at 45 a quietly-spoken wake word scores **0.247** against a 0.6 threshold, and 100% of frames read as speech. At 20 it scores 0.999. See `GOTCHAS.md` — SNR was the wrong objective |
| Filter | `highpass 200, lowpass 7000, +8 dB, limiter` | nothing adaptive — see below. Unchanged; the `+8 dB` was briefly set to `0 dB` on 2026-09-24 and reverted |

## What cost the most time, and it was self-inflicted

**Filters that behave differently live than on a file.** `afftdn` and `dynaudnorm` were chosen from
measurements on *recorded* audio, where they have the whole signal to analyse. Fed a live stream in
small reads they do something else entirely:

* `afftdn` continuously re-learns its noise profile, decides a quiet room is all noise, and subtracts
  it. Measured: `+20 dB` **with** it produced peak 738; **without** it, 4334. It was eating 15 dB of
  speech, which is why every early utterance transcribed as empty at peak 1028 (3% of full scale).
* `dynaudnorm` normalises *silence* upward too, driving the noise floor to 1218 — constant loud hiss
  between words.

Both are gone. The live chain is four fixed stages with no adaptation, so it cannot behave one way
under test and another in service.

**Calibrating against the wrong stimulus, twice.** The gain was first set so a *tap on the capsule*
peaked at -6 dBFS — but a tap at zero distance is 20-30 dB louder than speech across a room, so the
result was far too quiet to use. Then the silence threshold (350) was left over from a chain whose
floor was 336; after removing `afftdn` the floor was 150-200, so **ordinary pauses read as
end-of-sentence** and captures ended at ~1.0 s with nothing in them. The one that worked ran 2.72 s.

Fixed with a **2.2 s minimum utterance** and silence that only counts **after speech has been heard**
— the gap while somebody draws breath after the wake word is speech rhythm, not the end of a sentence.

## Biasing the recogniser beats filtering it

On a noisy microphone, `"turn on the light"` came back as `"You're not the knight"` and `"night
light"` as `"next aid"`. Both are plausible English; the acoustics really are ambiguous. Two cheap
fixes worth more than any amount of DSP:

* **`initial_prompt`** listing the room's actual vocabulary, so the decoder prefers words somebody
  would say to a light switch.
* **`beam_size=3`** — the CPU has the headroom at RTF ~0.4, and a wider beam is exactly what rescues
  an ambiguous phrase.
* A short **homophone table** built from real misses (`knight`->`light`, `next aid`->`night light`),
  applied before intent matching. It repairs; it does not guess — `"You are not the knight"` still
  matches nothing, because it has no verb.

## Why this matters beyond the microphone

The C3's INMP441 cannot do always-listening: continuous streaming **browns the node out** (measured,
~20 minutes reset it, `boots` 36 -> 37). A wired microphone on the hub has no radio and no shared
supply, so that constraint is gone and the wake word can run permanently for the first time.

Three gates still stand before anything switches: the wake word, a tight intent pattern (16/16 in
test, including rejecting Whisper hallucinations and the AC), and **absolute on/off commands** rather
than toggles, so a repeat cannot invert the room.

## `orbitd` runs here too, and the room now has a controller that never sleeps

Built **on the hub**, not cross-compiled. The laptop is Fedora 44 with glibc 2.43 and the hub is
Debian 13 with 2.41, so a binary built on the laptop could reference symbols the hub does not have;
musl would have solved that but needs `musl-gcc`, which is a `sudo dnf` the user was not there to
approve. The hub already had `cc`, `gcc`, `make` and `git` — only `pkg-config` was missing, and
nothing in this dependency set needs it because the crypto is `ring`/`rustls` rather than OpenSSL.
`rustup` installs entirely under `~/.cargo` with no root at all.

**The build is not the expensive part.** 109 crates, **2m 00s** for a release build of `orbitd` and
`orbitctl` on six cores — cheaper than the argument about how to avoid it. Source is rsynced to
`~/orbit-daemon-src` (3.2 MB with `target/` and `.git/` excluded); a rebuild is
`cargo build --release` there.

| | |
|---|---|
| Unit | `~/.config/systemd/user/orbit-daemon.service`, `WantedBy=default.target` |
| Linger | **required** — `loginctl enable-linger`, else the user manager dies at logout and takes the daemon with it |
| Session bus | `dbus-user-session` was already installed; `zbus::Connection::session()` is a hard `?` in `main`, so without it the daemon exits at startup |
| Identity | `device_name()` reads `/etc/hostname` → **`orbit-hub`**, distinct from the laptop with no configuration |
| Device id | `69c5d79e9b059fd975af1917cc8ea2a7` |
| Environment | `ORBIT_WLED=192.168.1.30`, `ORBIT_ESP_HOST=192.168.1.20` |

**Verified across a reboot, 2026-09-20**, because "starts at boot" is exactly the claim that is
cheap to assert and expensive to be wrong about — and enabling linger *is* a change to the boot
path. After `systemctl reboot`, with nobody logged in: `orbit-wake`, `orbit-room`, `orbit-lift`,
`tailscaled` and the user-scoped `orbit-daemon` were all active, and `orbitctl esp status` from the
hub answered with measured relay state. The HDD makes it slower than the 55 s recorded earlier in
this file — closer to 90 s to a settled `systemctl is-system-running`.

**A headless host is a supported shape, not a broken one.** The probe reports `session=tty`,
Mutter's `ScreenCast` and `RemoteDesktop` names are absent, and 10 limitations are logged. Nothing
crashes: 25 plugins register, 8 are Ready, and every unavailable one carries a reason. The ones that
matter here are Ready — `lights` (Room and lights), `ping`, `filetransfer`, `media`,
`battery-phone`, `otp`, `shortcuts`, `callaudio`.

**Two daemons on one LAN was already anticipated.** `protocol::Identity` carries `tcp_port`
explicitly, commented *"so discovery does not have to assume `PORT` — useful when several instances
run for testing"*. Within seconds of first start the hub logged `discovered peer device=rohi-s
addr=192.168.1.101` and `answered a peer's broadcast`, and `orbitctl peers` on the hub lists the
laptop under its own device id.

What this buys is the thing `#51` wanted: `orbitctl esp status` from the hub answers
`relays (measured) 1:on 2:off 3:on`, `stagger 15 ds`, `queue 0` — so the room is addressable from a
machine that is not asleep, by the real daemon rather than by `room.py` reimplementing a slice of it.

### Not done, and deliberately

`suspend.rs` still logs *"the strip now follows the laptop into sleep"* on this host. It is inert —
the sleep-delay inhibitor is refused (`AccessDenied`) and the hub does not suspend — but the message
is written for a laptop and reads as a promise the hub should not be making. Left alone rather than
branched on hostname, which would be the wrong axis.
