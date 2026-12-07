# What the Galaxy A17 5G offers Orbit

A survey of the replacement phone, 2026-09-07. **SM-A176B, Android 16 (API 36), One UI 8.0.5**, patch
2026-07-05, Exynos 1330, 7.3 GB RAM, 8 cores, 81 GB free.

Everything below was read off the device rather than looked up. The three findings worth acting on are
in §1; the rest is what was ruled in or out.

**Orbit already works on it, unmodified.** The SDK-34 debug APK installed, launched with no crash and no
`SecurityException`, and **paired itself** — `orbitctl sessions` showed `SM-A176B` within seconds of the
install, with no pairing step. So none of what follows is about getting it working; it is about what this
device makes newly possible.

---

## 1. The three things worth doing

### 1.1 The Wi-Fi complaint is a 2.4 GHz association, not the code

Measured on the device:

```
RSSI: -73        Link speed: 72 Mbps        Frequency: 2417 MHz
```

**2417 MHz is 2.4 GHz, channel 2.** Every slow transfer, every stuttering mirror and every dropped
datagram has been travelling over a congested 2.4 GHz link at -73 dBm. That is the explanation for a long
run of symptoms previously attributed to firmware, encoding and packet loss.

The fix is a setting, not a change: put the phone on the **5 GHz** band. It costs nothing and no code is
involved. Worth doing *before* optimising anything that moves bytes, because it changes the baseline
every other measurement was taken against.

### 1.2 Orbit can run over the USB cable — verified

The phone is plugged in for development anyway. `adb reverse` maps a laptop port into the phone's own
loopback, and it works over USB with no network at all:

```
adb reverse tcp:5290 tcp:5290
adb shell "toybox nc -w 2 127.0.0.1 5290 </dev/null && echo CONNECTED"   # -> CONNECTED
```

That is the phone reaching the daemon's real protocol port through the cable. A USB transport would be
faster and far more reliable than a 2.4 GHz link at -73 dBm, and it costs nothing while charging — which
is most of the time a phone sits on a desk.

What it needs: the app trying `127.0.0.1:5290` as a candidate address alongside the LAN ones, and the
laptop side running `adb reverse` when a device appears. The daemon's existing multi-address logic
already probes several routes and picks the best, so this is a new candidate rather than a new mechanism.
Note it is **not** USB tethering (which this device did not report as available) — it is a loopback
forward, and needs no tethering permission.

### 1.3 Hardware HEVC encoding, for mirroring

```
c2.exynos.h264.encoder     c2.exynos.hevc.encoder     c2.exynos.vp8.encoder
c2.android.av1.encoder     (software — unlikely to be fast enough)
```

Mirroring currently uses H.264. **HEVC at equal quality is roughly 40-50% fewer bits**, in hardware, and
the encoder is right there. On a link this weak that is the difference between a watchable mirror and a
slideshow. The laptop already reports `h264 decode=true encode=true lowpower=true`; the decode side needs
checking for HEVC before committing.

---

## 2. Available, and worth knowing about

* **Companion Device Manager** — `android.software.companion_device_setup` is present. This is the
  sanctioned way for a companion app to survive Doze and background-data limits, granted once at pairing.
  It is also the prerequisite for ever raising `targetSdk` past 34: see `ADB_SETUP.md` §5 for the 6-hour
  `dataSync` cap that a bump would otherwise activate. **CDM first, then the bump.**
* **Smart View / Smart Mirroring is launchable by intent** — `com.samsung.intent.action.SMARTMIRRORING_SETTINGS`
  resolves to 12 activities, so Orbit could offer "cast this to the TV" by handing off rather than
  implementing anything.
* **Wi-Fi Direct** is supported (Wi-Fi Aware is not) — a route to high-bandwidth transfer that bypasses
  the router entirely, and a second answer to §1.1 if the 5 GHz move is not possible.
* **USB accessory and host modes** both present; current config is `mtp,adb`.
* **`device_admin` is available** and deliberately unused — invasive, hard to remove, and buys Orbit
  nothing it cannot get from CDM.

## 3. Ruled out, so nobody spends time on it

* **No BLE peripheral mode** — the phone cannot advertise as a peripheral, so presence detection by BLE
  advertisement is out.
* **No UWB** — no precise ranging.
* **No Wi-Fi Aware** (NAN), despite Wi-Fi Direct being present.
* **NNAPI is not advertised as a feature.** The SoC has an NPU, and NNAPI was deprecated in Android 15 in
  favour of vendor delegation, so the missing flag is not conclusive — but nothing should be planned
  around on-device acceleration without testing it first.
* **System-level integration.** Requires root or an unlocked bootloader, which on a Samsung trips Knox
  permanently and irreversibly — Secure Folder, Samsung Wallet, Samsung Health and some banking apps stop
  working for good. Decided against by the user, 2026-09-07.

  Worth recording *why* this costs less than it sounds: **Samsung's own `com.samsung.android.mdx.kit` —
  the Link to Windows component, which does much of what Orbit does — is not a privileged system app on
  this device either.** Orbit is not at a disadvantage against the vendor's own integration.

* **Samsung's official Always On Display — cannot be restored.** `com.samsung.android.app.aodservice`
  is absent from this firmware entirely: not in any system partition, not disabled, not
  uninstalled-for-user. The *scaffolding* remains, which is what makes this look solvable when it is
  not — `AODManagerService` is running, SystemUI carries ~1000 doze/AOD references, five AOD
  permissions are declared by the missing package, and `SEC_FEATURE_AOD_LOOK_CHARGING_UI` is `true`
  (the charging animation on an otherwise-black screen is that feature, and is the reason it is
  tempting to believe the rest is one setting away).

  Settings are a dead end: `doze_always_on=1` changes nothing, and `aod_mode=1` made it *worse* — the
  screen went fully off — and was reverted.

  Sideloading the real APK is a dead end too, and the reason is worth keeping. Samsung's build 8.9.15.44
  is genuinely platform-signed: its certificate is **byte-for-byte identical** to the one signing this
  device's own `SystemUI.apk`
  (`56:34:DF:0E:…:5F:90:0A`, `CN=Samsung Cert, OU=DMC`), and it declares
  `sharedUserId="android.uid.systemui"`. The install is still refused, by a Samsung layer below the
  installer:

  ```
  E AASA_ASKSManager: Violate security policy of MSTG.
                      Package(com.samsung.android.app.aodservice) is blocked.
  W PackageManager: INSTALL_FAILED_REJECTED_BY_BUILDTYPE   (-3001)
  ```

  **So a valid platform signature is necessary but not sufficient on a `user`/`release-keys` build** —
  ASKS additionally requires the package to belong to *this firmware*. That generalises well beyond AOD:
  no platform-signed Samsung app can be sideloaded onto this phone, whatever its signature. Only root
  lifts it, which is ruled out above.

  Verified 2026-09-08; the device was left untouched (nothing installed, SystemUI pid unchanged,
  verified boot still `green`).

  **A third-party AOD is technically possible and was rejected — do not propose it again.** Tried on
  2026-09-08 (`domi04151309/alwayson` 3.10.0, F-Droid): it installs and every grant it needs is
  obtainable (`SYSTEM_ALERT_WINDOW` for the background activity start, a `<force-lock/>`-only device
  admin so it can turn the screen back off, battery exemption, notification access). The user's verdict
  after seeing it: it does not appear on the locked screen without finishing a setup wizard, and
  "third party alternatives looooks cheap". Uninstalled the same day.

  The underlying reason it can only ever look cheap: it is **not** a dozing panel. It is an ordinary
  activity holding the screen genuinely on with a black image and forced-low brightness — so it costs
  several times what Samsung's ~1 %/hr panel doze costs, it cannot be drawn by the display driver, and
  it needs a device admin purely to undo its own screen-on. There is no third-party route to real AOD on
  this device, only an imitation of one.

## 4. What will still break, and cannot be granted away

* **One UI Device Care** (`com.samsung.android.lool`) keeps its own "sleeping apps" list, separate from
  Android's Doze whitelist and more aggressive. It will kill the link regardless of the exemption or the
  foreground service. Needs *Settings → Battery → Background usage limits → Never sleeping apps*, by
  hand. This is the most likely cause of "it stopped working" on this phone.
* **Clipboard sync.** No permission fixes it: since Android 10 `getPrimaryClip()` returns null unless the
  app has focus, is the default keyboard, or holds accessibility access. `OrbitClipboard.kt` needs a
  different mechanism.
* **Non-image file transfer.** `READ_EXTERNAL_STORAGE` has been ignored since Android 13, and
  `READ_MEDIA_VIDEO`/`READ_MEDIA_AUDIO` are not declared. A manifest change, not a grant.
* **Bluetooth scanning**, if any code does it — `BLUETOOTH_SCAN` is not declared and has been required
  since API 31.

---

## 5. Current grant state on this device

Done over ADB, 2026-09-07 (commands in `ADB_SETUP.md`):

| | state |
|---|---|
| Notification listener | **granted** — and the four pre-existing listeners were preserved |
| Battery optimisation exemption | **granted** |
| `POST_NOTIFICATIONS`, `BLUETOOTH_CONNECT`, `BLUETOOTH_ADVERTISE` | **granted** |
| `READ_SMS`, `RECEIVE_SMS`, `SEND_SMS`, `READ_CONTACTS`, `CAMERA`, `READ_MEDIA_IMAGES` | **left denied**, awaiting a decision — each is a privacy choice rather than a device risk |
| One UI *Never sleeping apps* | **not done** — needs the phone in hand |
