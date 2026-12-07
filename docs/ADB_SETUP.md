# What Orbit needs ADB for, on the phone

Written 2026-09-07 against the real device: **Samsung Galaxy A17 5G (SM-A176B), Android 16 (API 36),
One UI 8.0.5**, security patch 2026-07-05, Exynos 1330, 7.3 GB RAM, 8 cores, 81 GB free.

## The short answer: no shipped feature needs ADB at runtime

The question worth answering is *"in the finished application, which functionality depends on ADB being
enabled?"* — and today the answer is **none**. ADB is used to *set up* the phone faster than tapping
through Settings, and to *test* behaviour changes before they bite. Every grant below has a Settings
equivalent, and once granted it persists with no ADB involved. Pull the cable and everything keeps
working.

**One proposed feature would change that, and it is worth knowing before it is built.** The USB transport
(#71) was proved using `adb reverse`, which requires USB debugging to stay switched on — so built that
way it would be a developer-only feature, not a shipped one. Two ADB-free routes exist and one is
clearly better:

| route | needs ADB? | needs developer mode? | notes |
|---|---|---|---|
| `adb reverse tcp:5290` | **yes** | **yes** | what was verified; fine as an opportunistic extra, wrong as the only path |
| **USB accessory mode (AOA)** | no | no | `android.hardware.usb.accessory` **is present** on this device. The app receives the connection directly via `UsbAccessory`; the laptop speaks AOA over libusb. The right long-term answer. |
| USB tethering | no | no | creates a real network interface, so no protocol work at all — but the user must toggle it, and it can route mobile data. Not advertised as a feature on this device, so needs testing before relying on it. |

So: if the USB link ships, it should be **AOA**, with `adb reverse` kept only as a developer convenience.
That decision belongs in #71 before any code is written.

**Nothing else is even a candidate.** Notification sync, media control, SMS, contacts, mirroring, the
phone-mute op, file transfer and pairing are all ordinary app functionality behind ordinary permissions.

---

## Everything below is setup and diagnostics, not runtime

Two things this section is careful about. **Nothing here needs root or an unlocked bootloader** — every
command is an ordinary `adb` call against a normal debuggable connection, and none of it trips Knox.
And **most of it is a convenience**: almost everything can also be granted by tapping through the phone's
own Settings, which is noted per item. ADB is faster and repeatable, which matters when a phone is
replaced.

The one genuinely ADB-only item is the **compatibility testing** section at the end.

---

## 1. Required for Orbit to work at all

### Notification listener access

Without it there is no notification sync and no media control of other apps' players — the phone can see
its own audio and nothing else.

```
adb shell cmd notification allow_listener \
    dev.orbit.companion/dev.orbit.companion.OrbitNotificationListener
```

**Use `cmd notification allow_listener`, never `settings put secure enabled_notification_listeners`.**
The secure setting is a single colon-separated list and writing it *replaces* the whole thing. On this
device that would have silently removed four working listeners: Android Auto, the One UI launcher,
Suzuki's app and Samsung Smart Mirroring. `allow_listener` appends.

*By hand instead:* Settings → Notifications → Advanced settings → Notification access.

### Battery optimisation exemption

```
adb shell dumpsys deviceidle whitelist +dev.orbit.companion
```

Doze will otherwise suspend the network socket and the link dies within minutes of the screen going off.

*By hand instead:* Settings → Apps → Orbit → Battery → Unrestricted.

### One UI's own battery management — needs the phone, and is not urgent yet

Samsung's Device Care (`com.samsung.android.lool`) keeps its own "sleeping" and "deep sleeping" app
lists, separate from Android's Doze whitelist and more aggressive. There is no ADB equivalent.

> Settings → Battery → Background usage limits → **Never sleeping apps** → add Orbit

**Orbit will not appear in that list yet, and that is expected** — measured on this device,
`sem_sleeping_apps`, `sem_deep_sleeping_apps` and `sem_never_sleeping_apps` are all `null`, so Samsung has
not observed or categorised anything. The menu only offers apps it has already decided about. A freshly
installed app is not one of them.

So this is a *later* step, not a blocker: the Doze exemption above covers Android's side today. Check back
after a few days of normal use, and if Orbit turns up under **sleeping apps**, move it to never-sleeping.
On a Samsung this remains the most likely explanation for "it worked and then stopped" — just not on day
one.

---

## 2. Runtime permissions

Granted on this device already, because they are functional rather than personal:

```
adb shell pm grant dev.orbit.companion android.permission.POST_NOTIFICATIONS
adb shell pm grant dev.orbit.companion android.permission.BLUETOOTH_CONNECT
adb shell pm grant dev.orbit.companion android.permission.BLUETOOTH_ADVERTISE
```

`POST_NOTIFICATIONS` matters more than it looks: denied, the app cannot show anything at all, which makes
a working link indistinguishable from a broken one.

Deliberately **not** granted without a decision, because each is a privacy choice rather than a device
risk — the feature each one buys is listed so the trade is explicit:

| Permission | What it enables | Granted? |
|---|---|---|
| `READ_SMS`, `RECEIVE_SMS`, `SEND_SMS` | SMS sync, and replying from the laptop | no |
| `READ_CONTACTS` | names instead of numbers on calls and messages | no |
| `CAMERA` | the phone-as-webcam feature | no |
| `READ_MEDIA_IMAGES` | sending photos to the laptop | no |

```
# only if wanted:
adb shell pm grant dev.orbit.companion android.permission.READ_SMS
adb shell pm grant dev.orbit.companion android.permission.RECEIVE_SMS
adb shell pm grant dev.orbit.companion android.permission.SEND_SMS
adb shell pm grant dev.orbit.companion android.permission.READ_CONTACTS
adb shell pm grant dev.orbit.companion android.permission.CAMERA
adb shell pm grant dev.orbit.companion android.permission.READ_MEDIA_IMAGES
```

Revoke any of them with `pm revoke` in place of `pm grant`.

### Declared but broken regardless of granting

* **`READ_EXTERNAL_STORAGE` has been ignored since Android 13.** Photos work through
  `READ_MEDIA_IMAGES`; documents, video and audio do not, because `READ_MEDIA_VIDEO` and
  `READ_MEDIA_AUDIO` are not declared and there is no storage-access-framework path. Granting it changes
  nothing — this needs a manifest change.
* **`BLUETOOTH_SCAN` is not declared** and has been required since API 31. Any code that scans fails.
  Also a manifest change, not a grant.
* **Clipboard reading cannot be fixed by any permission.** Since Android 10 `getPrimaryClip()` returns
  null unless the app has focus, is the default keyboard, or holds accessibility access. Writing from the
  background is restricted too. `OrbitClipboard.kt` needs a different mechanism entirely.

---

## 3. Installing and replacing the app

```
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
```

`-r` reinstalls over the existing copy, keeping app data and every grant above. A plain `adb install`
fails on an already-installed package, and `adb uninstall` first would throw away the grants and the
pairing.

Pairing survives a reinstall. Verified on this device: the app connected to the daemon on its own after
installing, with no pairing step — `orbitctl sessions` showed `SM-A176B` within seconds.

---

## 4. Diagnostics — read-only, safe to run any time

```
adb devices -l                                   # is the phone attached
adb shell getprop ro.build.version.sdk           # API level (36 here)
adb shell dumpsys package dev.orbit.companion    # permissions, services, targetSdk
adb shell settings get secure enabled_notification_listeners
adb shell dumpsys deviceidle whitelist | grep orbit
adb shell appops get dev.orbit.companion         # what it is actually allowed to do
adb logcat -s OrbitClient:* OrbitService:*       # the app's own logging
adb shell pidof dev.orbit.companion              # is it running
```

`appops get` is worth knowing separately from `dumpsys package`: a permission can read as granted while
its appop is `ignore`, and then calls fail silently at runtime. When something is inexplicably not
working, check both.

---

## 5. ADB-only: testing behaviour changes before they bite

This section has no Settings equivalent, and it is the reason ADB access is genuinely valuable rather
than merely convenient.

Orbit currently targets **SDK 34**. That is *protective*: the two worst Android 15+ restrictions are
gated on `targetSdk`, so they do not apply yet. The most dangerous is the **6-hour `dataSync` foreground
service cap** — Orbit's main connection service is `dataSync`, and an app targeting 35+ gets six hours of
it per 24, then `onTimeout()` fires and the service must stop or the app is killed. For an
always-connected companion that is fatal.

It can be turned on for testing without bumping `targetSdk`:

```
adb shell am compat enable FGS_INTRODUCE_TIME_LIMITS dev.orbit.companion
adb shell am compat reset  FGS_INTRODUCE_TIME_LIMITS dev.orbit.companion   # undo
```

**Do this before raising `targetSdk`, not after.** The fix is Companion Device Manager, which this device
supports (`android.software.companion_device_setup` is present) and which exempts a paired companion from
the cap. Order matters: **CDM first, then the `targetSdk` bump.**

Related, same idea:

```
adb shell dumpsys deviceidle force-idle     # force Doze, to test link survival
adb shell dumpsys deviceidle unforce
adb shell am kill dev.orbit.companion       # does it come back?
```

---

## 6. What ADB is *not* needed for, and must not be used for

* **Making Orbit a system or privileged app.** It requires root or an unlocked bootloader, and on a
  Samsung that trips Knox permanently — an irreversible efuse. Secure Folder, Samsung Wallet, Samsung
  Health data and some banking apps stop working for good, and no reflash undoes it. Decided against
  2026-09-07: Companion Device Manager plus the grants above gets the practical benefit at no risk.
  Worth noting that Samsung's own `com.samsung.android.mdx.kit` — the Link to Windows component, which
  does much of what Orbit does — is not a privileged system app on this device either.
* **`device_admin`.** The feature is available. It is invasive, hard for a user to remove, and buys
  Orbit nothing it cannot get another way.
* **Anything with `pm disable` or `pm uninstall --user 0` on system packages.** Nothing Orbit needs
  requires removing a vendor app, and the failure modes are severe.
