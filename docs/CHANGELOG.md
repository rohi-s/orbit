# Orbit — what has been fixed and built

Completed work, split out of `WORK_IN_PROGRESS.md` on 2026-08-24 when that file reached 94 KB and had
become three documents in one: work in flight, work parked with a spec, and a history of things already
solved. This is the third of those.

**Why keep it at all.** Every entry here records a *mechanism* — what was actually wrong, how it was
measured, and which plausible first guess turned out to be false. That is the part worth re-reading when
something in the same area breaks again, and several entries exist precisely because a wrong diagnosis was
believed for a while. Deleting them would throw away the expensive half.

Newest first is not maintained here; entries sit in the order they were written.

---

## 2026-09-07 (later still) — call *state* without the cable, and the timeout a pushed state needs

The companion half of the call feature had already moved off ADB: answer, reject, hang up and silence
go through the phone's own `TelecomManager`/`AudioManager` over the ordinary link. **State had not.**
`plugin/call.rs` read `dumpsys telephony.registry | grep mCallState=` over the cable every time it
wanted to know what the phone was doing, which meant that with USB debugging off the laptop could act
on a call it could not see: `observe` dropped the ringing notification with a warning, so no bubble
appeared, and `orbitctl call status` said `unknown` while the phone was ringing in the user's hand.

**Almost all of the fix was believing a signal that was already arriving.** `OrbitCallAudio.kt` has
reported the phone's audio mode over the link since the media duck was built, and the duck has run on
it the whole time — `MODE_RINGTONE` *is* a ringing phone, on a Samsung and on WhatsApp alike, with no
permission and no cable. The dialer's notification, carrying the resolved contact name, was already
arriving too. So the work was promotion, not invention: `resolve_state` now tries the audio mode
first, the notification second and `dumpsys` third, and reports which one answered.

**Verified on the real phone**, with no live call: `orbitctl call duck test ringing` drives
`MODE_RINGTONE` for real through `AudioManager`, and `orbitctl call status` mid-hold reads
`RINGING … source: the phone's own audio mode, over the ordinary link — no cable (3s ago)` with
`answer yes reject yes silence yes`. Before this change the same moment read `idle`, because the
self-test is not a telephony call and `mCallState` was correctly reporting 0 — which is a neat
demonstration of the gap: the old source was blind to the very signal the phone was sending.

**Three things it was tempting to get wrong, and did not.**

*The key events are still gated on `dumpsys`, freshly, and nothing else.* `KEYCODE_HEADSETHOOK` with
nothing telephony-ringing is a media button that can redial the last number, and `MODE_RINGTONE` for a
ringing WhatsApp call is a true report of a noisy phone and a false gate for that key. Those routes
also need the cable to send the key at all, so a cable-free source buys them nothing. The layered
state is what Orbit *believes and shows*; `mCallState` is what it *acts on* when it is about to press
something physical-feeling. Conflating the two is how a media key gets sent at an idle phone.

*Orbit's own buttons are still not drawn on a VoIP call.* That used to fall out for free, because
`mCallState` read idle for one. Now that the state sees VoIP calls, the discriminator has to be
explicit: `is_dialer` checks the notification's package against the existing `CALL_PACKAGES` list, and
a `dumpsys`-sourced non-idle state proves telephony outright. `acceptRingingCall()` owns a cellular
call and not a WhatsApp one, so the alternative was an Answer button that does nothing sitting next to
the app's own button that works. An unrecognised dialer fails benignly — the generic notification path
shows it with the app's own buttons — which is why a package allow-list is tolerable here.

*A pushed state can get stuck; a pulled one cannot.* This is the real cost of the change and it is
where the tests went. An ADB read is true when it is taken. A push is true when it was sent, and if
the `MODE_NORMAL` that ends a call is lost — link drop, app killed — the laptop believes a call is in
progress for ever: volume down, players paused, bubble up, nothing that will ever undo it.
`~/orbit-references/gsconnect/src/service/plugins/telephony.js` has exactly this shape and exactly
this bug: `isCancel` arrives or it does not, `_restoreMediaState()` runs or it does not, and there is
no timeout anywhere in the file. So `report_is_live` gives every report an expiry — a ring after 90 s
(`RING_CAP`; this phone gives up at about 45), a call after 6 h, *anything* after 90 s with no phone
on the link — and an expired report is **forgotten**, not merely ignored: the volume goes back, the
players resume, the bubble closes, and the phone is asked to say it again. A session opening does the
same, from `forget_capabilities`, because that is the moment the laptop's memory is least trustworthy.

**One bug found while writing that, which was cosmetic before and would not have been after.** The
guard that stops a ring report walking the phase backwards during a call read `phase` alone. A phase
left stuck at in-call by a lost `MODE_NORMAL` therefore made *every subsequent ring* look like an echo
of the finished call, and swallowed it — silently, for the rest of the day. It is written against the
report's clock now (`ring_echoes_a_live_call`), so an expired report is an echo of nothing. The
watchdog's caps and `set_duck(false)` also reset the phase and the report, which they never did: they
put the audio right and left `phase` saying "ringing" for ever, which mattered only to `duck_status`
until the phase became the state everything reads.

**`probe` stopped lying in both directions.** It used to report Degraded whenever the cable was out,
citing a missing fallback for the state — true when written, false the moment the audio mode was
believed. Now a session is a complete route and a cable is a complete route, and only having neither
is Unavailable. The first version of that arm reported Degraded for "cable, no session" too, which is
the normal state for the first seconds of *every* daemon start, and it put a WARN in the journal at
every boot; walked back to Ready, because a probe that cries wolf is worse than one that says nothing.

**Android side**, one APK: the raw audio mode goes on the wire beside the folded three-way `state`
(the laptop needs cellular-vs-VoIP and the wire had thrown it away); a report goes out when the raw
mode moves even if the folded phase does not, because the laptop reads each arrival as the call being
re-confirmed; `op: get` re-reads `AudioManager.mode` before replying rather than echoing what was last
pushed, which is the reconciliation half and differs from the pushed value exactly when it matters;
and `stop()` says the call is over before it stops watching, rather than leaving the laptop's 90-second
timeout to work it out. A timeout is a worse answer than a packet when a packet is available.

**`READ_PHONE_STATE` was re-examined and stays out**, with the reasoning now written into the manifest
rather than assumed. It would be *narrower*, not wider: `onCallStateChanged` describes cellular calls
only, so WhatsApp, Signal and Meet would all read idle — which is most of the calls that arrive here,
and is why GSConnect misses them. The one thing it would add is certainty about which kind of call it
is, and `is_dialer` covers that with a benign failure mode and no runtime prompt. One honest
uncertainty behind the decision: whether Android sets `MODE_RINGTONE` for a call arriving on a phone in
silent mode has not been measured here. It very probably does — the mode is about focus and routing,
not noise — and if it does not, the dialer's notification is still the second source and still arrives,
which is the reason for having a second source at all.

**11 new tests, 633 passing.** All of them on the pure functions, because that is where the traps are:
each expiry at its boundary and one second past it, every state against an absent phone, the echo
guard against both a live and a dead in-call report, and the ordering assertion that a ring's window is
the tightest of the three — putting them in the wrong order would expire a call before a ring.

**Not verified, and it needs one incoming call:** the bubble appearing from a cable-free ring with the
caller's name on it, the audio mode arriving *after* the notification and refreshing that bubble in
place (the ordering race `refresh_bubble` exists for), and whether a silenced phone sets
`MODE_RINGTONE` at all. The expiries themselves are unit-tested and one of them was seen firing on real
hardware — reinstalling the APK dropped the session and the daemon logged
`age_secs=157 session=false … treating it as over`, then reasserted and got a fresh report.

---

## 2026-09-07 (later) — call control from the laptop, and a cached "no" that outlived its truth

Calls can now be answered, rejected, hung up and **silenced** from the laptop, and the largest part of
the work was deleting a false premise rather than adding code. `plugin/call.rs` already existed at 1546
lines and already did answer/reject/hangup — but only by injecting `KEYCODE_HEADSETHOOK` over ADB, and it
reported itself **Unavailable** without a cable. That came from generalising a note about *input
injection*: `TelecomManager.acceptRingingCall()` and `endCall()` need only the runtime permission
`ANSWER_PHONE_CALLS`, no dialer role and no signature permission. So the cable is now the **fallback**,
not the mechanism.

**Silence the ringer** is new, and is the button GSConnect users praise most. `~/orbit-references/gsconnect`
settled the division of labour before any code was written: the desktop says "mute", the phone does it.
The phone mutes `STREAM_RING` *and* drops the ringer mode to silent — a stream mute alone leaves the
vibration buzzing — and **the phone restores both itself**, from its own audio-mode listener, with the
prior mode written to `SharedPreferences` before anything is touched. A laptop that goes to sleep
mid-ring must not be able to leave a phone permanently silent.

Stated plainly rather than half-built: `TelecomManager.silenceRinger()` is unreachable at any grant a
user can give (it needs `MODIFY_PHONE_STATE` or the privileged dialer), so `AudioManager` is the route.
VoIP calls — WhatsApp, Signal, Meet — cannot be answered or ended, because they do not register
self-managed connections with Telecom; their own notification buttons already work and are already
forwarded. **The ringer silence does work for them.**

### A cached `false` that outlived its truth

Granting `ANSWER_PHONE_CALLS` over ADB and relaunching the app left `orbitctl call status` insisting the
permission was missing — and worse, insisting it had to use the cable when it did not. The capability is
volunteered by the phone on an audio-mode change and asked for only when *unknown*; the stored value was
`Some(false)`, not `None`, so nothing asked again. The only way out was an unrelated command that
happened to make the phone volunteer its capabilities.

A session opening is exactly when the answer may have changed, because the app has restarted. So the
cached capability is now forgotten on session open and asked again. Verified: after a clean daemon
restart with no nudge, `status` reads *"granted — these go over the ordinary link, no cable needed"*.

**The general shape is worth remembering.** A cache keyed on "do I know?" rather than "is this still
true?" fails silently in the direction of the older, more pessimistic answer — and a pessimistic answer
looks like correct conservative behaviour, which is why nobody investigates it.

### Do Not Disturb access was already held, by accident

`enabled_notification_policy_access_packages` is `null`, yet `isNotificationPolicyAccessGranted()`
returns **true**: an enabled `NotificationListenerService` carries policy access implicitly, and Orbit
has held that since Phase 3. So the ringer silence needs no new grant — and it will break the day someone
revokes the *notification listener*, which is not where anyone would look. In `GOTCHAS.md`.

Not built, deliberately: a call row in the GNOME popup. The desktop notification already carries all
three buttons and the island already rings, and it would cost a logout with four extension builds already
stacked behind one. Filed as #58a — `CallAnswer`/`CallReject`/`CallHangup` already exist on D-Bus, so it
is cheap whenever it is wanted.

## 2026-09-07 (later) — the phone now talks to the laptop over the USB cable

The user cannot move the phone to 5 GHz for now, which made the 2.4 GHz measurement from earlier today
(2417 MHz, 72 Mbps, -73 dBm) a constraint rather than a fixable setting. So the cable became the route
worth having, and it works:

    UsbCable     lo          rtt 0.054 ms   loss 0.0%
    Ethernet     enp0s31f6   rtt 24.799 ms  loss 0.0%

**0.054 ms against Wi-Fi's previously measured 3.25 ms** — and reproducible: two consecutive clean
connects both landed on `127.0.0.1:5290`.

### Built as one more advertised address, not a second mechanism

`TransportKind::UsbCable` ranks above Wi-Fi and below real USB tethering (the same cable, but through
`adbd` rather than a kernel network device). `transport/usb.rs` supervises the tunnel: it checks whether
`adb` exists at all first — the common case is that it does not — then keeps a reverse open for each
attached device, re-checking every ten seconds because `adb` restarting silently drops every reverse it
held.

The phone already walked the advertised address list and the daemon already sorted it by preference, so
the cable needed no negotiation, no new socket and no new handshake: just `127.0.0.1` at the front of a
list something else already knew how to traverse. Only advertised while a tunnel actually exists, since
to any device *not* on the other end it is a refused connection and a wasted attempt.

### Why it did not work first time

`connectCandidates` on the phone puts the broadcast's **source address** first, and there is a good
reason for that written above it: when it works it is both cheapest and proven to carry traffic. But on
Wi-Fi it always works, so the USB candidate was never reached.

Loopback now goes ahead of it, and it is the one candidate that can do so for free. Every other address
costs `lanConnectMs` (2 s) when wrong, which is exactly why `from` leads them. **Loopback cannot hang** —
the kernel accepts or refuses in microseconds because there is no network between the call and the
answer. Trying it first risks nothing.

### A limitation, measured rather than assumed

On a **clean** connect the phone takes the cable, twice out of two. On an immediate reconnect after the
daemon restarts it takes **Wi-Fi**: the tunnel opened at 14:01:55.718 and the peer was identified at
14:01:55.896, 178 ms later, so the phone dialled a cached address before the announcement carrying
loopback could reach it.

So the cable is chosen when the phone acts on a *fresh* announcement, not when it reconnects from cache.
Migrating a live link to a better route once one appears is follow-on work under #71 — worth having,
since it is also what would let the link survive the cable being pulled mid-transfer.

### And the probe was lying about what it had measured

It reported the cable as **"Ethernet" at 0.055 ms**: the right number under the wrong name. The probe
derives a candidate's kind from the *local interface* in the routing table, and no interface says
"cable" — `lo` classifies as `None`, so the link was being attributed to whichever ordinary interface
happened to match. A loopback peer is now emitted explicitly as `UsbCable`. A wrong name in a diagnostic
is how the next person reaches the wrong conclusion.

### A test of mine that my own guard broke

`chunked_processing_cancels_a_known_path` began failing in the full suite while passing alone. The cause
was the echo canceller's cost guard, added earlier the same day: under parallel test load `process`
exceeded its budget for twelve consecutive chunks, the canceller switched itself off exactly as designed,
and the test then measured a pass-through.

**A timing guard and a correctness assertion must not share a test.** The guard now has an explicit
opt-out for tests that measure cancellation rather than speed, and keeps its own two tests which drive it
directly instead of by making the machine slow. 613 tests pass, reliably.

## 2026-09-07 — the new phone, and a 2.4 GHz association that explains a lot

The old phone is gone; the replacement is a **Galaxy A17 5G (SM-A176B), Android 16 (API 36), One UI
8.0.5** — 7.3 GB RAM, 8 cores, 81 GB free. Surveyed over ADB with the user's explicit consent for
read-only inspection and app installs, and explicit refusal of anything that could compromise the
device.

**Orbit works on it unmodified.** The SDK-34 debug APK installed, launched without a crash or a
`SecurityException`, and **paired itself** — `orbitctl sessions` showed `SM-A176B` seconds after the
install, with no pairing step. Two accesses were granted over ADB (notification listener, battery
optimisation exemption) plus three functional runtime permissions; SMS, contacts, camera and photos were
deliberately left denied pending the user's decision, since each is a privacy choice rather than a device
risk.

Full survey in `docs/NEW_PHONE_SURVEY.md`; the ADB reference the user asked for is `docs/ADB_SETUP.md`.

### The finding that matters most

    RSSI: -73        Link speed: 72 Mbps        Frequency: 2417 MHz

**2417 MHz is 2.4 GHz, channel 2.** Every slow transfer, stuttering mirror and dropped datagram has been
crossing a congested 2.4 GHz link at -73 dBm. That is a simpler explanation than the firmware, encoding
and packet-loss theories those symptoms were previously attributed to — and it means **every throughput
figure Orbit has measured was taken against this baseline** and should be redone after moving the phone
to 5 GHz. Filed as #70. It is a setting, not a change.

### Two opportunities, one verified on the device

**Orbit can run over the USB cable.** `adb reverse tcp:5290 tcp:5290`, then from the phone
`toybox nc -w 2 127.0.0.1 5290` returns **CONNECTED** — the phone reaching the daemon's real protocol
port with no network at all. Faster and far more reliable than 2.4 GHz at -73 dBm, and free while
charging. It needs the app to offer `127.0.0.1:5290` as one more candidate address, which the daemon's
existing multi-address probing already knows how to choose between. Filed as #71.

**Hardware HEVC encoding** is available (`c2.exynos.hevc.encoder`) where mirroring currently uses H.264 —
roughly 40-50% fewer bits at equal quality, in hardware. Filed as #72.

### Decided against, with the reason written down

The user asked whether Orbit could become an internal or core component of the device. It cannot, without
root or an unlocked bootloader, and on a Samsung that trips Knox **permanently and irreversibly** —
Secure Folder, Samsung Wallet, Samsung Health and some banking apps stop working for good, and no reflash
undoes it. Declined by the user once the cost was stated.

Worth recording why that costs less than it sounds: **Samsung's own `com.samsung.android.mdx.kit` — the
Link to Windows component, which does much of what Orbit does — is not a privileged system app on this
device either.** Companion Device Manager (present, filed as #73) plus the grants above gets the practical
benefit at no risk to the device.

### Two mistakes avoided by checking first

`settings put secure enabled_notification_listeners` would have been the obvious way to grant listener
access. That setting is a single colon-separated list and writing it **replaces** the whole thing — on
this device it would have silently removed four working listeners: Android Auto, the One UI launcher,
Suzuki's app and Samsung Smart Mirroring. `cmd notification allow_listener` appends. Recorded in
`GOTCHAS.md`.

And the port: the first `adb reverse` test used 1716, which is **KDE Connect's** port. Orbit's is 5290.
The tunnel came up either way, which is exactly why it would have been an easy thing to believe.

## 2026-08-31 (halt) — voice switched off at the user's request, and the sidecars gated

*"i wanna halt it here, disable this feature and also stop any running process that slows my system that
relates to this voice feature."*

Everything voice-related is off: `wake.json` `enabled:false` and `cancel_echo:false`, `speak.json`
`enabled:false`, the ESP node told to stop streaming (`POST /api/mic?on=0`), and the wake-word training
job stopped.

**But turning the feature off did not stop the cost, and that is the bug worth recording.** With the wake
word disabled the daemon still started three sidecars holding **3.9 GB** between them — 3.4 GB of it the
3B language model, 2 GB of *that* locked into RAM and therefore unreclaimable. A quarter of a 15 GB
machine, spent on a feature nobody could use, because `warm_understanding()` and the streaming
recogniser were started unconditionally at boot.

Warming is an optimisation for a feature *in use*; it has no business running for a switched-off one. Both
are now gated on `Wake::is_enabled()`. `Understander::ensure` was already lazy, so a text command through
D-Bus still works with the microphone off — it just pays the load on first use, which is the right trade
for something disabled.

Measured after: **no voice sidecars running, memory 3.4 GB free to 8.1 GB free.** The only processes left
near the top are Firefox and the `gst-launch` pipeline feeding the LED strip's screen-following, which is
a different feature and one the user actually uses.

### State of the voice work as it stands

Not abandoned, just stopped, and everything is verified to the point stated:

* **Working and left in place** — the endpointer fix (captures end on speech rather than running to the
  cap), dual-language streaming recognition, several commands per sentence, pronouns, Devanagari anchors,
  the question guards, and the four fuzzy-match misfires (`right`->`night`, `step`->`stop`).
* **Verified but switched off** — echo cancellation, at 14.1 dB on real hardware with the phantom command
  eliminated. It switched *itself* off under real load at 0.70x realtime against a 0.5x limit, so the
  next step is tuning `TAPS` down from 2048 and re-measuring, not re-enabling it as it is.
* **Unfinished** — wake-word training for "Hey Orbit". All the data survives (17.3 GB of features, 24,000
  clips, 270 impulse responses, all four feature files); only the ~35 minute training step is outstanding.
  Resume with `--stage train`.
* **Never measured** — the microphone gain against the user's actual voice. The sweep that looked like
  data transcribed as empty on all three runs, so 4x is inference from ambient levels, not measurement.
* **The user's verdict on the whole thing:** *"it feels kinda okay, but still not up to the mark."* Worth
  keeping in view — the remaining gap is most likely the microphone's position and level rather than any
  model, since it is underdriven and several metres away.

## 2026-08-31 (night) — "the voice command are not working. its like glitched, and have unnessary delay"

Reported immediately after echo cancellation was switched on. It was two separate things, and the first
was a plain mistake.

### The glitch: a performance measurement taken in one build and shipped in another

`aec.rs` has a real-time budget test. It reported **0.36x realtime** — run with `--release`. The daemon is
installed from `target/debug`, and the same code there runs at **3.72x realtime**. Ten times slower, far
over budget, so the filter could not keep up with the microphone: audio backed up behind it and the
result was glitching and latency.

Two fixes, and the second matters more than the first:

* **The daemon is now installed from `target/release`** (19.9 MB against the debug build's 184 MB). There
  was never a reason for a deployed service to be an unoptimised build; this speeds up the whole audio
  path, not only the canceller.
* **`Canceller` now measures its own cost and switches itself off** above `COST_LIMIT` (0.5x realtime),
  after `COST_BREACHES` consecutive over-budget chunks so one scheduling hiccup does not disable it.
  Nothing now depends on remembering which build is deployed. A feature that degrades audio when it is
  too slow must not rely on a human noticing.

**And the guard immediately earned its place.** With the release build installed it *still* fired —
**0.70x realtime live**, against the 0.36x benchmark, because this machine is simultaneously running
wake-word training, two Vosk decoders and the 3B model. So 2048 taps does not fit the budget here under
real load, and the honest position is that echo cancellation is off until the tap count is tuned. That is
a measurement, not a retreat: the cancellation itself is verified at 14.1 dB on this hardware.

### The delay: it was the assistant talking

Measured on the same command, one variable changed:

    speech off:  0.02 s
    speech on :  2.44 s

The command path is essentially instant; the 2.4 s is Piper synthesising and playing "It's 10:41 PM."
The action happens *before* the reply — `execute` then `say` — so a relay fires promptly and only the
spoken acknowledgement is slow. Worth knowing before optimising the wrong thing.

Blocking during speech is deliberate in one place: the follow-up window must not open while the assistant
is still talking, or it captures its own voice. Blocking on the *final* reply serves nothing, and is the
one worth making asynchronous.

### Two more alignment guards, both from watching it run

A spurious lock appeared with the speakers idle: **980 ms at 0.41 confidence**, against a 1000 ms search
window, where real playback measures 80 ms. Correlating noise against noise can clear a confidence
threshold. Two guards followed:

* **No alignment is attempted below `MIN_REFERENCE_RMS`.** Nothing playing means no echo to align to.
* **A peak at the top of the search range is refused** — that is the search running out of room, not a
  measurement. The *bottom* is deliberately still allowed: zero lag is physically implausible here, but
  it is the correct answer when two signals genuinely coincide, and rejecting it broke that test.

The alignment is also re-estimated every ~30 s now rather than latched for the daemon's lifetime, since
the delay is a network figure and an unlucky lock should not be permanent. A later 860 ms lock shows the
guards are still not tight enough for an idle machine — filed, and it matters less while the feature is
off.

## 2026-08-31 (home) — echo cancellation verified on the real hardware, and three bugs only it could find

`cancel_echo` was written offline and shipped switched off, because the one quantity the offline
validation could not include was the live ESP32-C3 stream's network delay. With the hardware reachable it
was switched on, and it works — but getting there took three failures that no offline test would have
caught, which is the argument for having waited rather than claiming it done.

**It works.** Same playback, same microphone gain, live ESP32-C3 stream:

| | RMS | peak | recogniser heard |
|---|---|---|---|
| before cancellation | 5669.7 | **100%** (167 clipped) | *"Can you turn off the main light please, it's too bright in here"* |
| after cancellation | 1119.4 | 13.4% (0 clipped) | *(nothing)* |

**14.1 dB of reduction, and the phantom command is gone.** That middle column is the point: a confident,
completely wrong command assembled from words nobody in the room said, now silent.

Alignment on the live stream: **delay 80 ms, confidence 0.48**. 80 ms is exactly right for speaker →
room → ESP ADC → UDP → daemon, and it is the number the offline work could only guess at.

### The three bugs

**1. `pw-record` recorded the wrong node, silently.** `--target=@DEFAULT_MONITOR@` produced a valid,
correctly-formatted, **silent** capture: RMS 8 while audio was playing loudly enough to clip the
microphone across the room. No error, no warning. The sink's explicit monitor name behaved identically.
`parecord --device=@DEFAULT_MONITOR@` on the same device during the same playback gives RMS 347.

The dangerous part is how convincing the original check looked. The file was the right length, rate,
channel count and sample width — every header field correct, only the *contents* wrong, and nothing about
"16 kHz mono s16, 5.9 s" reveals that. **Verify a capture by its energy, never by its header.**

**2. The delay estimator was fed 80 ms of audio and needs 2 s.** `estimate_delay` requires at least
`MAX_LAG_FRAMES * 2` envelope frames on *both* signals — 100 frames at 20 ms, so 2 s. The first version
passed the current pump chunk as the microphone signal: 4 frames. It returned `None` every time, and the
only symptom was a log line that never appeared. Fixed by keeping a rolling microphone history
specifically so the estimator has something to correlate.

**3. A units error: bytes-per-second is not frames-per-second.** The replacement then asked for
`RATE * 2` bytes of reference — 32000 bytes, which is **one** second of 16-bit audio, giving 54 envelope
frames. Still under the estimator's own 2 s minimum, still failing silently. Both windows are 3 s now,
with a 2.5 s threshold before estimating, so a marginally short ring cannot disable the feature
invisibly.

The pattern in all three: **a component that degrades to "do nothing" fails invisibly**, and that same
property is what makes it safe. Worth logging the refusal path at least once, which the trace call now
does.

### Microphone gain: the sweep that measured nothing

Also attempted was setting the microphone gain against real speech, and it produced a lesson rather than
a number. Three recordings at 4x, 8x and 12x looked like clean data — monotonic peaks, a clipping
threshold at 12x — and **all three transcribed as empty**. Nobody was speaking; the sweep measured room
noise, and the "speech band" column was the 95th percentile of ambient.

The prompts asking for speech were printed to tool output, which the user does not reliably see. Asking
in the reply is the only way to get a person to do something. Gain left at 4x, which the ambient figures
support — a voice roughly 3x above ambient lands near 54%, good headroom — but this is inference, not
measurement, and it is written down as inference.

## 2026-08-31 (late) — two relay misfires, one of them freshly introduced

### The Devanagari anchors were asymmetric, and biased towards ON

Adding Devanagari anchors earlier the same day covered `relay.main.on` and **not** `relay.main.off`.
Because reach decides ties, Hindi input then leaned towards switching things **on**: "मेन लाइट बंद कर दो"
— *turn the main light **off*** — matched `relay.main.on` at 67%. The worst possible direction for a
mains relay, introduced by a change intended to make Hindi work.

Fixed by mirroring every group, and then by asserting the property rather than the instance:
`every_on_off_pair_covers_the_same_scripts` walks `INTENTS` and fails if one half of an on/off pair has
non-ASCII anchors and the other does not. The next person to add an anchor in any script cannot
reintroduce this quietly. Verified live afterwards — the same phrase now matches `relay.main.off` at 100%,
and "मुख्य बत्ती जला दो" still matches `relay.main.on` at 100%.

### `step` reached `stop`

`distance("step", "stop") == 1`. Found because "strip ko neela kar do" — *make the strip blue* — matched
`media.pause` at a full 100%, and it did so in **all three** recognisers, so this was misfiring on English
too. "step", "strip" and "strips" join "right" in `NEVER_FUZZY`. Now refused.

That is the third word this session found sitting one edit from a command: `right`→`night`,
`step`→`stop`, after the pre-existing `can`→`fan` and `please`→`release`. The pattern is clear enough to
state: **a five-letter command word with an edit budget of 1 has a large neighbourhood in ordinary
English, and every member of it is a misfire waiting for the right sentence.**

### Evaluated `Oriserve/Whisper-Hindi2Hinglish-Swift` (#69)

20 synthesised utterances plus the three real ESP-microphone captures, one model resident at a time:

| | Vosk en+hi (fast path) | Whisper `base` (fallback) | Hinglish-Swift |
|---|---|---|---|
| median per utterance | **57 ms** to finalise | 1999 ms | 2068 ms |
| peak RSS | ~300 MB | 1048 MB | 903 MB |
| correct intent (of 20) | 8 | 9 | 11, or 17 with romanised anchors |
| **wrong intent at >=60%** | 3 | **7** | **1** |
| English controls | 4/4 | 4/4 | 4/4, no regression |

**The decisive column is the wrong-intent row, not accuracy.** Whisper `base` does not transcribe
Hinglish, it *translates* it — and sometimes backwards, always confidently. "मेन लाइट बंद कर दो" (main
light **off**) came back as *"Turn on the main light."* and matched `relay.main.on` at **100%**: a relay
firing opposite to the instruction, at the matcher's top score. Swift produces one such case instead of
seven, and fails by **refusing** rather than by inventing.

So the recommendation is to replace the Whisper fallback: same architecture, same latency, less memory,
less disk, strictly safer. Filed with the honest caveat that **it cannot move Hinglish onto the fast
path** — Whisper does not stream, so a Hinglish command goes from ~2.2 s through the 3B model to ~2.1 s
through Swift. A wash on latency; what improves is a deterministic matcher with a score in the audit
trail. The real fast-path win would be transliterating the **Vosk Hindi** lane, which is already 57 ms
and already has the right words in the wrong script (#69e).

`Prime`, the large-v3 sibling, was deliberately not measured: 6.17 GB fp32, and the conversion needs the
whole checkpoint resident against ~3.2 GB free with the trainer running. Revisit on a quiet machine.

## 2026-08-31 (evening) — several commands in one sentence, and Devanagari anchors

### #68, several commands per utterance

Asked for: *"one more thing we will be implementing is support for multiple commands triggering."*
`intent::split_commands` splits on joiners — "and", "then", "also", "plus", and the Hinglish "aur" and
"phir" — and `handle_text` runs the parts in order. Verified end to end with read-only pairs:

    "what is playing and what is the time"     -> query.media + query.time
                                                  "Nothing is playing. It's 3:21 PM."
    "what is the time and how is the battery"  -> query.time + query.battery

**A split is only acted on when every part matches a command.** "set the strip to black and white"
splits perfectly well syntactically and means exactly one thing, so trusting the split would break it;
there is a test for that phrase by name. Falling back to the whole sentence costs nothing, because the
whole sentence is what would have been tried anyway. Confirmed live: "what is playing and white" takes
the single path and answers `query.media`.

`MAX_PARTS` is 4. Beyond that a sentence is far more likely to be a mis-transcription containing several
joiners than a person asking for five things, and the cost of being wrong is a burst of mains relay
switching.

**On the relay stagger, which was the reason to be careful here: it is not this code's to violate.** It
lives in the ESP8266 firmware — `processActionQueue` in `firmware/nodemcu/NODEMCU_v1.6/NODEMCU_v1.6.ino`
holds a 12-deep queue and spaces actions by `staggerDs` (1.5 s default), measured from when an action
actually *runs* rather than when it was queued, so a stalled loop drains paced instead of dumping. Two
relay commands issued back to back are serialised by the device. Checked before writing anything, rather
than assumed to carry over from the single-command path. `MAX_PARTS = 4` sits well inside the queue even
if every part is a relay.

The visible consequence is that the second relay in a sentence takes effect ~1.5 s after the first, and
the reply reflects it: every part's outcome is reported, joined. A sentence where the first command
worked and the second could not reach the ESP says both things, rather than one flat success or one flat
failure.

**Pronouns compose with this rather than colliding.** "turn on the light and dim it" splits into two
parts, which looks like it breaks the pronoun — it does not. Parts run in order and pronouns are
resolved *per part*, so by the time "dim it" is matched the first part has already recorded the light as
the subject.

### Devanagari anchors, now that they are safe

Added for the main light, the night light, the fan and the off/on groups: मेन, मुख्य, छत, लाइट, बत्ती,
बल्ब, ऑन, जला, जलाओ, चालू, ऑफ, बंद, बुझा, नाइट, रात, फैन, पंखा. "लाइट ऑन कर दो" now matches
`relay.main.on` on the fast path instead of costing a ~2.2 s trip through the model.

These were **correctly refused earlier**, and what changed is two bug fixes rather than a change of mind:
`tokenise` was shredding Devanagari at the virama, so an anchor could never have matched reliably; and
`similar()` measured its edit budget in bytes while `distance()` counted characters, giving a Devanagari
anchor roughly triple the fuzzy reach of an English one. With both fixed an anchor in Devanagari behaves
like an anchor in English.

Only unambiguous command words are listed. Nothing that doubles as a common conversational word, for the
same reason "right" is barred from reaching "night".

Not every Hinglish phrasing is on the fast path yet — "क्या लाइट्स ऑन है" and "फोन की बैटरी कितने परसेंट है"
still go to the model, correctly. Whether to keep extending the anchor lists or switch to a recogniser
that emits romanised Hinglish is the open question in #69.

## 2026-08-31 (later still) — Hindi input, and three ways a question switched a mains relay

The user asked what was possible with Hindi. The answer is both directions, and the input side came out
better than expected — but investigating it turned up three separate paths by which **a question could
switch a mains relay**, two of them in English. Those matter more than the feature.

### Both recognisers run, and there is no language setting

Measured on this machine: the English Vosk model at 0.159x realtime, the Hindi one at 0.227x, and
**both fed the same chunks in one pass at 0.562x** — comfortably real time, for 300 MB resident between
them. So `tools/orbit-stream.py` now loads every installed model and reports each transcript separately,
tagged with its language, and the daemon picks by *result*: whichever transcript the anchor matcher
scores highest. Nothing detects a language.

That degrades in the right direction, which is why it is safe. Fed Hindi, the English model returns
obvious nonsense — "been carbon the ghetto" for "पंखा बंद करो" — that matches nothing, while the Hindi
model returns the sentence verbatim (3 of 3 in testing). Whisper's own language detection was measured
and rejected for this job: 14 of 20 correct, and it *broke working English* — "turn on the main light"
detected as Thai.

When no transcript is confident enough to act on, the non-Latin one is handed to the model first, because
a non-Latin transcript is evidence of its own correctness: the Hindi recogniser only ever produces
Devanagari and the English one never does. Verified end to end — "समय क्या है", "क्या चल रहा है" and
"फ़ोन की बैटरी कितनी है" all answer correctly.

### The three relay bugs

**1. "right" reached "night".** `distance("right", "night") == 1`, so "the light is on right" — an
ordinary English sentence — matched `relay.night.on` at a full 100%. A `NEVER_FUZZY` guard now blocks a
handful of common words from *reaching* an anchor by edit distance; exact matches are untouched, and the
real variants of "night" ("nite", "knight") were already enumerated.

**2. Question detection read only the first word.** So nothing marking a question at the *end* was seen:
"…right?" in English, "…hai kya" in Hinglish. Both now count. Adding "can"/"could"/"would" to the
interrogative list broke two existing tests immediately and correctly — "could you turn on the light" is
a polite *command*, and English politeness is built almost entirely from interrogative forms.

**3. The model was not bound by the question rule at all.** The anchor matcher has always restricted a
question to `query.*` intents, but the natural-language tier had no such constraint, and it showed:
"बत्ती जली है क्या" ("is the light on?") came back as `relay.main.on`. The check is now applied to the
model's answer in `voice/mod.rs`, not written into its prompt — a prompt is a request and this is a rule,
and applying it in code means the guarantee holds in every language the model understands, including ones
no anchor list will ever cover.

### And the bug underneath all of it: Devanagari was being shredded

`tokenise` and `is_question` both split on "not alphanumeric". **The virama U+094D that joins a Devanagari
consonant cluster is category `Mn` and is not alphanumeric**, so the splitter cut words apart mid-syllable:
`क्या` became `क` + `या`, and `बत्ती` became `बत` + `ती`. Verified directly rather than reasoned about.

That is why the question marker `क्या` could not be found — by the time anything looked, it no longer
existed as a word. Every Devanagari token the matcher has ever seen was mangled the same way. Both now
split on a `word_char` predicate that keeps combining marks.

Also fixed while there: `similar()` took its edit budget from `target.len()` (**bytes**) while
`distance()` counts **characters**. Devanagari is three bytes per character, so a five-character word
scored 15 and landed in the widest budget. Harmless while every anchor is ASCII — which is exactly why it
is worth fixing before one is not.

## 2026-08-31 (later) — the echo canceller itself, `daemon/src/voice/aec.rs`

Built on the aligned reference from `voice/reference.rs`. Validated against the recogniser rather than
against a dB figure, because a dB figure is a proxy and the transcript is the actual goal. Near speech
is the user's own voice from the ESP microphone; the echo is real playback through a real MIT room
impulse response:

| signal | what the recogniser reported |
|---|---|
| near speech alone | *"So can you please turn on the night light?"* |
| echo 10 dB above the speech, uncancelled | *"Can you turn off the main light please, it's too bright in here"* |
| the same, **cancelled** | *"So can you please turn on the night light?"* |

The middle row is a confident, completely wrong command assembled from words nobody in the room said —
a false-activation vector, not just a noise problem. After cancellation the phantom is gone and the real
command returns verbatim.

At 20 dB above speech the phantom still disappears but the real command only partly survives
(*"turn on the night day"*). That is not a defect to fix in the filter: at 20 dB the near speech is 1%
of the energy and removing the echo cannot restore detail the echo had already masked. `voice/duck.rs`
already drops other audio to 15% (about -16 dB) the instant the wake word fires, which puts the working
point inside the range where recovery is complete. **Ducking and cancelling do different jobs and both
are needed** — worth stating because it would be easy to think one replaces the other.

**Least squares per block, not an adaptive filter, and the reason is a scar.** The first attempt was a
hand-written frequency-domain adaptive filter that returned **-66 dB** — it amplified the echo, and
nothing in its output said so. Adaptive filters have a step size, a leakage term and a running power
estimate to get wrong, and they fail silently. A least-squares fit minimises the residual, so it
**cannot make the signal worse**: the worst case is a bad fit, which is no cancellation. There is a test
for exactly that property (`an_unrelated_reference_does_not_make_things_worse`), because this runs
unattended on someone's home audio.

Solved with Levinson-Durbin: the system is Toeplitz and positive definite by construction, which is
what the recursion is for, and it needs no linear-algebra dependency. Measured at **0.31x realtime** on
this 1.7 GHz part, so it fits alongside the recognisers.

**A test bug worth recording**, because it failed in the more dangerous direction — the filter was right
and the test was wrong. `near_speech_is_preserved` reported 1.3 dB fidelity where the maths predicts
about 19 dB. The test's noise generator returned `x/2^31 - 1.0`, spanning [-1, 0) rather than [-1, 1]:
a constant -0.5 offset. Reference and near speech then shared a large DC component, were correlated
through it, and the filter correctly cancelled part of the near signal. Zero-mean test signals are not
a detail. Real audio is fine here — the ESP firmware DC-blocks before it transmits.

## 2026-08-31 — echo cancellation: measured first, and the answer is alignment

The user's complaint was that with music playing out loud the assistant cannot hear them. A capture
taken today showed a worse version of the same thing: the ESP microphone heard the **laptop's own
playback** of "can you turn off the main light please", and both recognisers transcribed it as a
command. Nothing downstream can distinguish that from a real one, because as far as the pipeline is
concerned it *is* one. So this is a false-activation vector, not only a noise problem.

Before building anything, the question "will echo cancellation actually help here?" was measured as a
Wiener bound — the best any linear canceller could possibly achieve, computed in closed form from
correlations so that a low number is a fact about the signals rather than about an implementation:

| signals | best ERLE |
|---|---|
| real MIT room impulse responses, alignment known exactly, echo 10 dB above speech | **10.4 dB** |
| same, echo level with speech | **3.0 dB** |
| the real ESP capture, using the played *file* as the reference | **0.2 dB** |

**10.4 dB is the arithmetic maximum, not a modest result.** If the echo carries ten times the energy of
the near speech, removing all of it while leaving the speech untouched reduces total energy by exactly
10.4 dB; 3.0 dB is the same calculation at equal energies. Both matched to 0.1 dB, so in the aligned
case the echo is being cancelled essentially completely — the bound is capped only by the near speech,
which must *not* be cancelled.

The 0.2 dB was the same room and the same speakers. It failed because the reference was "the file that
was played", with an unknown start offset and no shared clock. **Every dB of that gap is alignment.**

Two false starts worth recording. The first feasibility attempt brute-forced ~290 candidate delays, each
building a ~150 MB design matrix and running least squares on it — that, on top of training and a
2 GB mlocked model, exhausted a 15 GB machine and the kernel killed the user's editor. The second
attempt wrote an adaptive filter that returned **-66 dB**, which says nothing about the problem and
everything about the code. The closed-form bound is immune to both: correlations by FFT and a Toeplitz
solve of size `taps`.

**Built: `daemon/src/voice/reference.rs`** — captures the default sink's *monitor* (the mix that
actually went to the speakers, which is the only correct reference), keeps 12 s of history, and
estimates the offset between that and the microphone stream. The offset is not a constant: the audio
comes from the ESP32-C3 over UDP, so it is whatever the network did.

Delay is estimated on **energy envelopes**, not waveforms, and that choice is the reason it works. A
speaker and a room destroy the waveform's phase — waveform correlation on the real capture measured
**0.069** — but reverberation smears energy in time without moving it, so the envelope survives. On the
same real pair the envelope method finds **r = 0.603 at 40 ms**, which is physically sensible for
speaker → room → ESP → UDP. The estimator **refuses** below a confidence threshold, deliberately:
subtracting the played audio at the wrong offset damages the recording, so "I do not know where these
line up" has to be an available answer. Six tests, including a recovered known delay, a 34 dB level
mismatch, and three refusal cases.

Still to build: the cancellation filter itself, which now has an aligned reference to work with.

## 2026-08-31 — the microphone was throwing away 8 of its 24 bits

The user: *"the sound i hear right now from mic is mostly filled with disturbance. i see the issue with
accuracy"*. Measured with the new `orbitctl mic record`: peak **3.5% of full scale**, speech band 1.7%,
noise floor 0.4%, **zero clipping**, and the daemon compensating with a **14-17x** software gain.

The INMP441 delivers **24 bits** left-justified in a 32-bit I2S slot. `pollAudio` took the top 16 with
`>> 16` and discarded the low 8. For a voice three metres away, sitting ~60 dB below full scale, only
about **6 of those 16 bits carried anything** — so the daemon's 14x was amplifying the quantisation
staircase left behind by the truncation, along with the voice. That is what "mostly filled with
disturbance" sounds like, and no model or amount of training can recover information already discarded.

The fix applies the gain **in the 24-bit domain, before the truncation**, using bits the microphone
already captured. A DC blocker runs ahead of it, because the INMP441's standing offset shifts the
waveform toward one rail and costs headroom for nothing. The envelope path that drives the strip's music
reactivity deliberately keeps the old 16-bit scale, so nothing about the lights changes.

Two things worth recording:

* **The multiply had to be 64-bit.** A full-scale 24-bit sample times the maximum gain is 1.4e11, which
  does not fit in int32; it would wrap to a full-scale spike of the *opposite* sign — a click, and to a
  recogniser a consonant that was never spoken. The input never reaches full scale here, which is
  exactly why it would have sat undetected until the one loud noise that found it.
* **8x was too much and 4x is the default.** At 8x a room with music playing peaked at 83% of full
  scale. Nothing clipped, but speech is louder than ambient, so the next loud word would have — and
  clipping is the one microphone fault that cannot be undone afterwards. 4x measures 38.5% peak.
  Settable at runtime with `POST /api/mic?gain=4` and reported as `stream_gain_q8` in `/api/status`, so
  it can be tuned by ear without a reflash.

**Measured after the flash: the daemon's compensating gain fell from 14-17x to 1.0x.** The signal now
fills the converter on its own.

**What this does not fix, stated plainly.** Signal-to-noise is a property of the room and of where the
microphone is; gain multiplies signal and noise equally and cannot change it. The captures measure 6-11
dB either way, and the variation between them is the room being louder or quieter, not the fix working
or failing. Neither capture contained speech, so those figures are music-against-room. The fix addresses
*resolution* — bits of real data — which is a different axis from SNR, and both were contributing to
what the user heard. The remaining lever on SNR is distance: ~6 dB per halving, which no code can match.

## 2026-08-30 — voice latency: recognise it while it is being said

Asked to make execution feel real time. Measured the budget first, from the moment the speaker stops:
550 ms silence hang + ~150 ms levelling and WAV write + **~1900 ms Whisper** + ~100 ms relay ≈ 2.6 s.
Four changes, in order of what they bought.

**The endpointer never fired at all** (the largest single delay, and not where I expected it). Every
capture in the journal read `secs="5.0"` or `"6.0"` — the hard cap — so after the user finished, the
daemon recorded silence for up to four more seconds before starting recognition. The cause was learning
the room's noise floor in a fixed ~320 ms window just after the wake word's tail: people speak straight
after the acknowledgement chime, so that window contained *their voice*, the floor was set to the level
of a human voice, the threshold to 2.5x one, and `speech_seen` therefore never became true — after which
`observe` could only return "keep recording". `Endpoint` now keeps every chunk's RMS and re-decides over
the whole capture, so the first genuinely quiet chunk retroactively reveals the speech before it and it
no longer matters *when* the quiet arrives. A threshold cap inside the capture's own dynamic range
handles the case where the quietest moment is still loud, guarded by `ENDPOINT_DYNAMIC_RATIO` so a
silent capture cannot have its threshold dragged under its own noise. Verified on real voice:
`reason="speaker stopped"` at 3.9 s, 2.4 s and 4.5 s where it had been 6.0 s every time.

**Streaming recognition** (`tools/orbit-stream.py`, `voice/stream.rs`), which is the real answer to
"why is it not instant". Whisper cannot start until the recording ends and then costs a *fixed* ~1.9 s —
measured, 5.8 s and 3.4 s of audio took the same time, because it always processes a 30-second window.
Vosk is an online decoder running at ~0.45x realtime here, so fed the same chunks the pump already
reads, it is always caught up: **the final transcript arrives 34 ms after the last byte of audio**. The
daemon acts on it when the anchor matcher scores it >= 0.9 and falls back to Whisper otherwise — Vosk's
free-form text is the less accurate of the two, so the rule is not "prefer the fast one" but "act on the
fast one when the matcher is confident, and pay for Whisper when it is not". Protocol is length-prefixed
PCM in, JSON lines out, with a zero-length frame meaning "finalise and reset".

**Ending on a complete command rather than on silence.** With partials available, a capture can stop as
soon as what has been said already matches an intent at >= 0.9 *and* the partial has held still for
three chunks (~240 ms). The stability requirement is what stops a prefix being acted on: "turn off the
main light" is complete, but if the sentence was "...and the night light" the partial is still growing,
so it never holds still long enough to count. Replaces a 550 ms fixed wait with ~240 ms of evidence.

**No WAV on the fast path** — no levelling, no file written, no file to delete.

**Memory, which is why the model stalled for 25 s.** The machine runs with ~8.7 GB in zram swap, so
between commands the kernel paged the 2 GB of Qwen weights out and the next question had to fault them
back in. `use_mlock=True` makes residency non-negotiable — and needed `LimitMEMLOCK=infinity` on the
unit, because the default is 8 MB and the lock was failing silently. Also `n_threads` from 8 to the 4
*physical* cores (asking for all 8 hyperthreads measured **50% slower** on the Whisper sidecar: 1789 ms
to 2672 ms on this 15 W part) and `n_batch` 512 to 128, since the output buffer is `n_batch x vocab x 4`
and Qwen's vocabulary is 151k tokens — over 300 MB reserved for a prompt that is never longer than a
sentence. Natural-language latency 4.60 s to 3.96 s; the ~2-4 s is the honest floor for a 3B model on
this CPU, which is why the fast path exists to avoid it.

**Context and pronouns.** "turn it off" resolves against the last command that actually *acted* —
refusals and unmatched guesses are not antecedents. A sentence that already names its subject is left
alone, so "turn the night light off and dim it" is not hijacked; with no history the pronoun is refused
rather than guessed. Substitution happens before matching, so the grammar, the anchor matcher and the
model all see the resolved sentence.

**`orbitctl trace` was cutting `heard` at the first word.** The parser only understood quoted values and
the daemon logged free text unquoted, so `heard=Can you turn off the light?` rendered as `Can`. Both
ends fixed: unquoted values now run to the next real `key=` field, and the daemon logs free text with
`?` rather than `%`. One test asserts the *limit* of the unquoted path rather than pretending it has
none — `x=4` inside a value is genuinely indistinguishable from a field, which is why quoting exists.

Not worth doing, measured rather than assumed: a bigger model (slower), more threads (50% worse), a
narrower beam (no change), the Intel UHD 620 via Vulkan (~1.5x at best, shares memory bandwidth),
training the wake word for speed (it only affects accuracy).

## 2026-08-27 — one bar instead of four, a tap ladder, and a message that named a button that did not exist

### The mirror message pointed at nothing

The passphrase now verifies — the reset and the fixed phone UI worked. What came back next was Android's
screen-capture consent, which is a genuine second gate: `MediaProjection` is granted to a tap and to
nothing else, so no amount of laptop-side work can skip it.

But the message said *"Open Orbit and tap \"Allow mirroring\" once"* — **and no button with that label
exists anywhere in the app.** The real one is "Mirror this screen", and `MainActivity` had it right all
along, two files away. The one message whose entire job is to be actionable sent the reader looking for a
control that was never there. Now quoted exactly, with the section name, and with the reason the step
cannot be automated.

### The joystick's tap ladder, and the latency it honestly costs

Double = Enter, triple = Shift+Enter, per `BACKLOG.md` §0. Enter is the frequent action, so it gets the
shorter gesture — which is the point of the reversal recorded there.

**Enter now waits one 300 ms tap window, and that is unavoidable rather than sloppy.** A second tap is
only known to be *final* once the window passes with no third, so Enter is scheduled and a third tap
cancels it. Firing Enter immediately and Shift+Enter on the third would deliver **both** — in a chat box,
the message sent and then a newline typed into the box after it. The rejected alternative was undoing the
Enter with a BackSpace, which is a guess about what the far end did with a keystroke. Haptic and an
"Enter…" label fire on recognition, so the wait is not silence.

It reuses the latch-aware bracketing rather than inventing a second modifier path — the hazard the
backlog's own note for #59 warns about: a Shift already latched from the extra-keys row must be neither
pressed twice nor released underneath the user, or Shift sticks down on the laptop with nothing on the
phone able to lift it.

### Three-finger middle click

Mirrors the two-finger right click, keyed on `maxPointers` rather than the live count, because by the
time a finger is lifting the count has already fallen. It needed a once-per-gesture guard: three fingers
report `ACTION_POINTER_UP` **twice** on the way down to one, and a doubled middle click in a browser
opens a tab and instantly closes it — which looks exactly like nothing having happened.

### The searching indicator existed; what was missing was motion

`BACKLOG.md` #19 said a search produced silence. Stale: a `Search.Running` state and a sentence naming
the query were already there. The complaint had survived the fix because **a line of static text among
other lines of static text is not read as *happening***. Motion says "working"; the words say what is
being worked on.

A sweeping bar, accumulated per frame rather than driven by an infinite tween — the lesson from the phone's
status rings, where a rate-multiplied tween snapped when it wrapped, and a sweep that jumps backwards
reads as exactly the stall it exists to deny. Fixed 2 dp height, so it cannot start the layout flicker
loop the desktop popup ran into yesterday.

### Barycentre exists — the laptop's own control page

`daemon/src/automation/barycentre.rs`, served at **http://127.0.0.1:1799/ui**. Status header with the
three device lights, the room (relays, fan, scenes, room profiles), and the strip (source chips and
brightness). One self-contained page: no asset files, no install step, and nothing that can go stale
relative to the binary serving it.

**Why a page at all**, when the phone, the popup and `orbitctl` already reach all of this: none of them
can be *roomy*. A popup that grows past the height of the panel it hangs from is the complaint that
produced the Deck rewrite, and a phone screen has one column. The things that keep being deferred — the
scanned-document editor, a per-app notification list, the settings now hiding behind one collapsed row —
are deferred because there is nowhere with space to put them.

**Why it is safe to put the API token in the page**, which is the decision worth stating plainly:

* The server **cannot** be reached from the network. `http::serve` *refuses* to bind a non-loopback
  address, with a log line explaining why — a hard refusal, not a convention. Confirmed on the socket:
  `LISTEN 127.0.0.1:1799`.
* It sends **no `Access-Control-*` header at all**, which `http.rs` records as deliberate. A page on any
  other origin therefore cannot read a response, so it cannot lift the token out of this page.
* A custom header forces a CORS **preflight**, and with no CORS approval the preflight is never answered
  — so a foreign page cannot even send `X-Orbit-Token`.

Which is what the token has always been for: loopback is not a boundary, because the browser is *on*
loopback. Embedding it in a same-origin page changes none of that. The module note records the one edit
that would break this reasoning — adding a permissive CORS header — so nobody has to rediscover it.

Two smaller things fell out. `/light/brightness` had **no HTTP route**: brightness was reachable from the
phone over the session protocol and, since this morning, over D-Bus, but not from the API. And `/ui` had
to go on the *read* allowlist, because a browser navigating to a URL cannot be made to send a custom
header — the writes the page then makes do carry the token.

Details carried over from lessons already paid for elsewhere in this project: reads use
`Promise.allSettled`, never `all`, so one unreachable device cannot blank the page; the strip light reads
`wled.answered` rather than `reachable`; relays are set absolutely rather than toggled; the brightness
slider commits on `change` rather than `input`, because every intermediate value would be a POST to a
device whose web server is already contended by the pixel stream; and everything fetched is inserted with
`textContent` rather than `innerHTML`, which matters more than usual because some of those strings arrive
from the phone.

### The shade's card, faded

*"i dont mind them being colored, but its too bright… it should depict the status color, but faded out."*

The obvious reading is alpha, and alpha does not work: the system paints a colorized card itself and takes
the notification colour as opaque, so an alpha channel is discarded and the card returns at full strength.
Blending does work and gives the same result by a different route — and is more predictable, because a
translucent card would take its final colour from whatever wallpaper or skin sat behind it, which is not
something the app can know.

So the status colour is mixed 62% toward the shade's own card grey rather than toward black: black would
darken the hue but also flatten it, and a card mixed to black reads as "dark" more than as "green".
Green `#3FB950` → `#295732`, amber `#D29922` → `#614B20`, red `#FF7B72` → `#72403F` — still three
obviously different lights, which is the whole point of a traffic light. Past roughly 0.75 the amber and
the red converge, so the ceiling is real rather than arbitrary.

Verified on the handset: `color=0xff295732` in `dumpsys`, and the card in a real shade screenshot reads as
muted dark green sitting *on* the shade rather than punching a hole in it.

### Three items in parallel: the shade, sticky notes, and the mirror's controls

Run as two background agents plus my own work, on disjoint file sets.

**The phone's shade went from five Orbit rows to two (#29).** The backlog under-counted, and the reason is
worth keeping: three separate Orbit-chrome notifications is enough for Samsung's ranker to **auto-group**
them, so the shade carried a *fourth* Orbit row — `tag=ranker_group` — containing no information at all.
That row was the clearest evidence for *"there are too many elements right now"*, and it disappears for
free once the count drops below the grouping threshold. Measured on the handset: 5 records → **2**, the
one service notification plus the user's own note.

The survivor is still id 1 on `orbit-status` — still the foreground-service notification, because Android
requires one and killing it kills the link. It carries the three actions the plan asked for (Add note,
Lock the screen…, Send clipboard), which is exactly Android's ceiling; that coincidence is now written
into the file header so the next person adding a fourth button knows it forces a rethink rather than
discovering it.

Two details beyond the brief. The traffic light is passed **explicitly at all seven call sites** rather
than sniffed from the status string, and it distinguishes "looking" (red) from "connecting" (amber) from
"connected" (green) — a transient a boolean ring cannot show. And the now-dead `orbit-commands`
**channel** was deleted, not just its notification: a channel outlives the code that created it, so an
empty "Laptop commands" category with a switch that does nothing is the same clutter complaint one screen
deeper.

Verified through a real link loss: Wi-Fi off → salmon and "Looking for laptop…", Wi-Fi on → green within
six seconds. And the moved reply field round-tripped — "Add note" → typed → a new note on both devices →
deleted with its own action → summary back to "· 1 note", with every reconnect logging
`synced 1 note(s), 11 tombstone(s), 0 owed`.

**Sticky notes on the laptop (#31).** Two surfaces, because "sticky" meant two things: pinned notes become
**persistent tray notifications** (`expire_timeout 0`, Unpin and Done), and the popup gains a **Notes
submenu** for reading, adding, pinning and deleting. Urgency 1 rather than 2 deliberately — critical keeps
the banner up forever and shows through Do Not Disturb, which is right for the find-my-laptop ring and
wrong for a shopping list.

The interesting engineering is the "already shown" record: persisted in `notes.json` and keyed by the
**notification server's D-Bus owner name**, the same mechanism `desktop_notify.rs` already uses, because
gnome-shell's tray does not survive gnome-shell. Without the owner check pinned notes would silently
never reappear after a logout; without the record every phone reconnect would republish all of them.
A/B'd across a daemon restart: 239 posts → 239, zero duplicates; then with a fault-injected owner change,
239 → 240 and one deliberate re-post.

A note arriving *from* the phone announces itself once, with a "Keep on desktop" button — guarded by a
five-minute freshness window, because the phone pushes its whole backlog as individual `put`s on first
connect and announcing those is the resync re-announcement bug in new clothes.

Confirmed independently on the bus: pinning emits `Notify` with the first line as title, the rest as body,
`local:note-unpin:` / `local:note-done:` actions and `expire_timeout 0`; unpinning emits
`CloseNotification`. **375 daemon tests pass**, up from 359.

One limitation reported rather than hidden: the server id needed to *close* a bubble lives in an
in-memory map, so a note pinned before a daemon restart cannot be closed afterwards — unpinning leaves
one stale bubble to dismiss by hand. The fix is persisting `local_posted` beside `shown`, in a file that
task did not own.

**The mirror's controls became one set (#64).** `End`, the mode cell and a single `− 1.0× +` zoom group now
sit as one bar sharing a bottom edge with the joystick, in the Deck's idiom: geometry and a hairline edge,
state carried by the accent, no platform `Button` anywhere. `End` stays a word and is red rather than
accent, because the accent means *on* and End is not a state.

The controls fade to 30% after four idle seconds and return on the next touch. The safety argument is the
whole feature: the fade is **opacity only**, and `alpha` takes no part in hit testing, so touch routing to
the video is identical faded or not. Animating to `INVISIBLE` would have changed it — the bar's area would
start reaching the laptop, and the tap that woke the chrome would also click the desktop. Verified myself
against a live mirror: the cluster reads as one row, and the stick's mean luminance went 108 → 35 across
the fade.

I first concluded the fade was broken, from two identical screenshots six seconds apart. They were
identical because the chrome had **already faded** before the first one — the mirror had been open eight
seconds. Measuring from a known interaction is the only way to read a timer.

### Keys that travel, fire on press, and repeat

*"laterplease improvise the keypress anmation."* The caps had the app's standard ripple, and on a key a
ripple reads as flat — a ripple is what a *surface* does when touched, and a key is meant to move.

The cap now drops the full height of its own shoulder while held. The shoulder was already there for the
typewriter look, so the travel costs no new drawing and the key reads as bottomed-out rather than tinted.
70 ms down against 120 ms back, because that is what a key feels like: a finger drives it down and a
spring returns it, and equal timings read as sluggish going in. Moved by *padding* rather than an offset,
so the cap keeps its size instead of sliding past the shoulder and showing a sliver of background.

Replacing `clickable` with `awaitEachGesture` bought two things a ripple could not:

* **It fires on press, not release.** Release is what a button does.
* **It repeats while held** — 380 ms then every 45 ms, close to a Linux console's own defaults, which is
  the right reference because this is driving a Linux machine and a rate that disagreed with the one
  already on it would feel wrong in a way nobody could name. This is also what makes backspace usable:
  holding it deletes rather than needing a tap per character.

Plus `KEYBOARD_TAP` haptics rather than a generic tick, so it honours the user's keyboard-haptics setting
instead of buzzing regardless.

**Modifiers and Done deliberately do not repeat.** These latch, so a repeat would toggle one many times a
second and leave its state a coin flip.

An old comment claiming press-time haptics and repeat was also removed — it had described the intent
rather than the code, which is the kind of comment that makes the next reader trust the wrong thing.

**Measured, not assumed:** one tap = 1 keystroke; a 1.2 s hold = 19, matching `1 + (1200−380)/45`
exactly; a 1 s hold on shift = exactly one toggle. And a latch still applies — `Shift_L` then `SHIFT+A`.
One intermediate result looked like a latch failing to apply and was my own test's fault: a chain of
holds had toggled it off before the keystroke.

### The keyboard broke the laptop's own keyboard

*"even my keyboard connected physiclly is affetctrd and types only when i keep pressing the key for a
second. they both should be independent."* Entirely my doing, and the mechanism is worth knowing.

GNOME arms keyboard accessibility **shortcuts** by default, and one is *hold Shift for eight seconds to
enable Slow Keys*. Slow Keys then requires every key to be held for 300 ms before it registers — on
**every** keyboard attached to the machine. Checked and confirmed: `slowkeys-enable` was `true`,
`slowkeys-delay` 300.

The keyboard latched modifiers by really pressing them and leaving them down, which is what a latch
means on the trackpad, where Ctrl+drag needs it. But a latch is a *UI state* — it sits there for as long
as someone takes to decide what to type. During my own adb testing Shift stayed down for well over eight
seconds while I took screenshots, and the laptop dutifully switched on a feature that made the user's
physical keyboard unusable.

**Fixed by never holding a modifier across think-time.** A keyboard latch is now intent held on the
phone, applied atomically per keystroke by `TrackpadPad.tapKeyWithMods`: modifiers down, key, modifiers
up, in one burst on the critical path. The modifier is down for the length of a keystroke instead of the
length of a thought. It also skips any modifier the *pad* is genuinely holding, so the extra-keys row —
where holding really is the point — composes with it rather than being fought over. And a forgotten latch
can no longer leave anything pressed on the laptop at all, which the original note about sharing latches
was trying to protect against by the opposite means.

Slow Keys switched back off on the user's machine.

**Verified:** a latch held **14 seconds**, then `SHIFT+A` delivered correctly, then plain `a` after
release — and `slowkeys-enable` still `false` afterwards. Plain letters and the Ctrl ladder re-checked
too, and Done still returns the phone to portrait.

The general rule is in `GOTCHAS.md`, along with the one-line check, because the symptom shows up on the
*physical* keyboard and so points away from the phone entirely.

### The keyboard did not type, and the reason was one I had already been warned about

Reported: *"i dotn see it typing."* Correct, and the cause was mine from an hour earlier.

The first version **returned early** when the keyboard opened, so the pad was not composed, so
`AndroidView` disposed it, so the view detached — and `TrackpadPad.onDetachedFromWindow` cancels the
`drain` coroutine that is the **only consumer** of its `critical` channel. Every keystroke was queued
into a channel nothing read. And `criticalSend` counts a successful `trySend` as sent, so the counters
agreed it had worked.

That is verbatim the failure `TrackpadPad`'s own comment records from when it was extracted from the
activity — *"buttons, the click zones, keys and text all queued into an unbounded channel that nothing
ever read"* — including its note on why it is hard to spot: motion takes a different path and keeps
working, so the symptom is "the pointer works but nothing clicks". I reintroduced it by detaching the
view, which is why the comment in `Trackpad.kt` is now long enough to stop the next person reaching for
an early return there.

**Two wrong turns on the way to the fix, both worth recording.** A `Popup` was the obvious way to cover
the window from inside a page, and it is the wrong tool: a Popup's window is wrap-content, so the
keyboard was alive, held the landscape orientation it had just requested, and drew **zero pixels** — the
phone turned sideways and kept showing the trackpad. Sizing the content explicitly did not help either.
The route that works is the one this codebase already proves for the full-screen pad: an app-level flag
in `Shell.kt` that composes the keyboard *instead of* the Scaffold, so there is no rail beside it and no
popup window to mis-measure.

And **rotation was destroying the screen that requested it.** `MainActivity` declared no
`configChanges`, so the landscape the keyboard asked for recreated the activity and threw away every
`remember` in the tree — the keyboard appeared for one frame and vanished. Now declared, which also fixes
something nobody had reported: turning the phone was destroying the pad and its **latched modifiers**, so
a Shift held from the extra-keys row silently let go on rotation.

**Verified end to end by driving the phone over adb**, with a small GTK key-logger focused on the laptop:

* tapping `h e l l o` on the phone produced `h e l l o` on the laptop;
* tapping ctrl, then s, then a, then ctrl again, then s produced
  `Control_L`, `CTRL+s`, `CTRL+a`, `s` — which is exactly the latch the user specified: *"its tapped once
  so its being pressed, tehn type anythign, adn then tap again the ctrl to release"*;
* the header read **"Holding Ctrl + Shift"** with two latched.

**Landscape, and back again.** The screen requests landscape so it works with auto-rotate off, and the
exit restores what it found. Restoring `requestedOrientation` alone was not enough and this was measured:
the previous value is `UNSPECIFIED`, meaning "the system decides", and with auto-rotate off the system's
decision is to leave the phone where it is — so Done closed the keyboard and left it sideways. The exit
now *forces* the orientation it found and releases control 700 ms later. Both halves are needed: forcing
without releasing locks the whole app to portrait, and releasing without forcing does nothing.

Measured with auto-rotate off: portrait → landscape on open → **portrait on Done**.

### A keyboard with actual keys

*"i also want to have a full screen keyboard - oen with actual key (maybe we have design it as a
typewriter) and also it reacts to holding ctrl and other keys."* `ui/Typewriter.kt`, opened from a fourth
trigger on the Trackpad screen.

**Why it is not the phone's own keyboard.** The IME already types into the trackpad's text field, and that
is a different thing: it sends *text*, one committed string at a time, through a field that needs focus.
This sends **keystrokes** — so Ctrl+S reaches the laptop as Ctrl+S rather than as the letter s, arrows
move a cursor rather than a caret, and Escape is a key rather than an impossibility.

**It shares the pad's modifier latches, and that was the requirement rather than a shortcut.** This
item's own note in the backlog said why: a keyboard with its own notion of which modifiers are down
*would fight the extra-keys row*, and the symptom is a Shift stuck down on the laptop with nothing on the
phone able to lift it. So every keystroke goes through the single `TrackpadPad` the screen already owns,
and both surfaces render one set of latches. The keyboard returns early rather than drawing over the pad,
because leaving that view composed underneath means every key press also lands on a pad that is listening.

Three decisions that are about touchscreens rather than taste:

* **Modifiers latch, they do not hold.** A finger on Ctrl cannot also press S.
* **Letter keys send *unshifted* keysyms even with Shift latched.** The modifier is genuinely down and
  bracketed around the tap, so the laptop's own layout decides what Shift+2 is. Sending a shifted keysym
  as well would get one character right and every punctuation key wrong.
* **The held set is named in words at the top.** A stuck Ctrl is the worst thing this screen can cause,
  and a lit key is easy to miss on a screen full of keys.

The typewriter feel is a **shoulder**: a darker slab offset 3 dp below each cap, so a key stands above the
deck instead of being a rectangle painted on it. One extra Box, no blur — cheaper than a shadow and it
survives both palettes, which a soft shadow on a dark surface does not. Labels are monospace, because a
row of single letters in a proportional font looks unevenly spaced even when the caps are not.

### Notification fixes, and zoom on the mirror

**#11 was not what I had analysed.** Clarified: it is Orbit's own *"Photo saved from your phone"*
notification, which had **Open** and **Show folder** buttons but no `default` action — so clicking the
body only dismissed it. *"all i want is the notification of teh photo saved to laptop… to not dismiss the
moment is click on it. it can stay in teh notificaiton tray. or open the folder."*

`default` is a name the spec reserves — it is what the server invokes on a body click and it only works
under that exact name, so it cannot carry the `local:` prefix every other local action gets. The notifier
now special-cases it and remembers what it means **per server id**, resolved through `local_default_for`
rather than guessed from the key. Clicking the body opens the photo; Show folder stays a button. No
daemon→Shell channel was needed after all, which is what my earlier reading of this item had concluded
was the blocker.

**Clearing the laptop's tray was pausing the music on the phone.** The worst bug of the day, because it
did real damage rather than looking wrong.

A MediaStyle notification is not a message *about* the player, it **is** the player's session UI. So
forwarding a laptop dismissal as `cancelNotification` told Android the session was over and playback
stopped. Clearing a tray is a tidying gesture; it must not be able to stop what you are listening to.

Both halves are fixed, because they cover different cases:

* **Dismissals no longer travel for `transport`-class notifications** — on *both* routes, the tray-clear
  (`NotificationClosed`) and an explicit dismiss action, which arrive through separate code paths and
  would each have needed the fix alone. Keyed on class rather than package, so it holds for any player.
  An unknown class also does not travel: a dismissal for something no longer in our own list is not worth
  guessing at.
* **Media bubbles are not posted at all**, which was the user's own suggestion and is right on its own
  terms — the popup already carries a media card with real transport controls and the panel capsule
  already names the track, so the bubble was pure duplication *and* could pause the music. Measured after:
  five transport notifications arrived, zero bubbles posted.

They are still stored, listed and flashed. Only the bubble is withheld — §6's demote-only-never-hide rule
is about the *list*, and conflating the two would hide something from the user's own history, which is the
thing that rule protects.

A per-package exclusion list reads from `~/.config/orbit/notify-excluded.json`, cached at startup because
it sits on the path of every notification. A real settings surface for it belongs with the other per-app
choices and is Barycentre's.

**Zoom and pan on the mirror view**, which completes #58. Zoom is a **view transform** rather than a
relayout, and that is the whole trick: Android inverts a view's transform when it dispatches touches, so
`ev.getX()` arrives in the untransformed view's space and `sx()`/`sy()` — the mapping the entire input
path rests on — needed no change at all. Resizing the view instead would have made every one of those
mappings subtly wrong, visible only as clicks landing somewhere else.

Two buttons rather than a pinch, because pinch is already taken twice: two fingers are a scroll wheel in
POINTER mode and real pass-through multi-touch in TOUCH mode. Stealing that to add zoom would break a
working laptop scroll for something a button does perfectly.

Stepping the zoom rescales the pan by the same factor, so whatever was in the middle stays there —
without it the picture lurches as it grows, because the translation that framed one corner at 2× frames
something else at 3×. Returning to 1× snaps the pan to exactly zero rather than near it. And **pan is a
joystick mode only while zoomed**: the stick's mode list is host-supplied, so pan appears at >1× and the
stick drops out of it by itself when the zoom comes back down.

### A joystick on the mirror view, and two backlog entries that were already fixed

**The joystick (#58).** `MirrorStick.kt`, bottom-right of the mirroring view. It exists because POINTER
mode *warps* — it puts the laptop's pointer wherever you tapped, which is fine for hitting a button and
useless for nudging a slider once a 1920-wide screen is scaled into a phone. This sends **relative**
motion, so precision comes from time rather than from touch accuracy.

Nothing new goes on the wire: it reuses `queueMouseMotion`, which already coalesces to one packet per
frame for the physical-mouse path, and `sendScroll`. That is also why it needed no laptop-side change.

Three decisions worth keeping:

* **Deflection, not travel.** A pad's output is how far the finger moved, so it stops when the finger
  stops; a stick's output is where the finger is *held*, which is what lets a 96 dp corner drive a
  pointer across a whole screen. It is also why the 14% dead zone is load-bearing rather than polite — a
  thumb resting on the knob reads a few pixels off centre, and the pointer would creep.
* **A squared response curve.** One stick has to place a pointer within a few pixels *and* cross 1920 of
  them; a linear response makes the first impossible at any gain that makes the second bearable.
* **The mode cycles on a tap in the knob's centre**, not a separate button — a second target in that
  corner is a second thing to hit by accident while reaching for the stick.

**Pan is deliberately absent.** The mirror view has no zoom: it always shows the whole laptop screen
scaled to fit, so there is nothing to pan. Pan is blocked on zoom rather than on this control, and a mode
that visibly did nothing would be worse than one that is missing. Scroll took its place — allowed by the
spec's own *"or aanythign else that if we find anything suitable"* — and needed nothing new either.

**Two entries in the "minutes each" list turn out to be already done**, which is worth recording because
it says something about the backlog rather than about the code:

* **#25, the mirror window title.** `tools/orbit-mirror-view.py` is a real `Gtk.ApplicationWindow` titled
  "Orbit — phone", written to replace `gtkwaylandsink` precisely because the sink accepts no input. The
  "Gst GTK Wayland Sink" title belonged to the path that replaced. One caveat kept: `pipeline.rs` still
  falls back to that sink when the viewer script is missing, and that window does show the sink's name —
  a degraded mode reached only by a broken install.
* **#28, triggering phone mirroring from the laptop.** The popup's Screen button does it, verified end to
  end at 720×1600@30 with frames flowing.

And **#11 needs a decision rather than code.** Its premise — "a `default` action, which currently has
none" — is stale: the action exists and is wired to `Activate`, so tapping the bubble sends the phone
notification's `contentIntent` and clears it there if the app asked for that, which is exactly what
tapping it on the phone does. The real objection is that you tapped something on the *laptop* and the
result appeared in your pocket. Making the click open Orbit's own popup instead is **not** a one-liner:
the daemon interface exposes no signals at all, so there is no daemon→Shell channel to raise a menu with.

### The strip light was green from another city

*"the gnome pop up shows teh esp32 strip status as active, but the phone doesnt. and the strip is
genuinely out of reach."* Both surfaces were reading the daemon honestly; one of them was reading the
wrong field.

`LightStatus.wled.reachable` is set from a **resolution** check, not a liveness one — the struct's own
comment says the UDP path does not need the HTTP endpoint, and UDP is fire-and-forget, so the field is
true for any address that resolves with nothing behind it. The document even said so in the same breath:

```
"reachable": true,
"reason": "192.168.1.30 resolves and can be sent realtime frames,
           but its HTTP server did not answer"
```

`curl` to that address from the office returns nothing at all. And on a foreign network it is worse than
uninformative, because `ORBIT_WLED` pins a *private* address, and a private address that exists on
someone else's LAN is not the strip.

Fixed additively rather than by redefining a field other callers use: `WledStatus` now carries
**`answered`**, meaning the HTTP server replied, and the popup's light reads that. `reachable` keeps its
meaning for the streaming path, with a doc comment that now says what it does and does not know.

The shape is worth naming because this is its third appearance: **a boolean named for a conclusion,
computed from weaker evidence.** `MirrorStatus` had no `running` field at all; `AudioOutStatus.streaming`
is false whenever nothing happens to be playing. Rule added to `GOTCHAS.md`: before a status field drives
an indicator, check what it is measured from, and prefer a nearby honest field to inference.

### The volume bar was broken, and the cause was one line

*"the laptop volume doesnt react well to touch and slide, it goes way up, like the ratio and all."*
Precisely diagnostic: it was a ratio taken against a width of one pixel.

```
.pointerInput(Unit) {
    width = size.width.toFloat().coerceAtLeast(1f)   // runs BEFORE the first layout
```

A `pointerInput` body runs when the node is **attached**, not when it is measured, so `size.width` was
0. Coerced to 1, every `x / width` was ≥ 1 and clamped to 1.0 — any touch slammed the level to maximum.
The `coerceAtLeast(1f)` that was meant to prevent a divide-by-zero is what turned an impossible state
into a plausible-looking wrong answer.

Rewritten, and three separate things were wrong:

* **The width is read inside the gesture**, at the press, by which time layout has certainly happened —
  and re-read on every movement, so a rotation mid-drag does not keep scaling against the old width.
* **One `awaitEachGesture` instead of two competing detectors.** `detectTapGestures` and
  `detectHorizontalDragGestures` were in separate `pointerInput` blocks watching the same pointer. Now
  the press *is* the tap and the drag is that gesture continuing, which also makes it feel immediate:
  the level moves on contact rather than once the system has decided the finger is dragging.
* **The touch area is 44 dp, the bar is 14 dp.** A 14 dp-tall target is a third of what everything else
  in this app uses, and that is the other half of "not reactive" — a thumb landing two millimetres high
  did nothing at all.

An unmeasured control now returns the *current* value rather than a position, so the worst case is a
press that does nothing instead of one that jumps to the top.

**And the wire is throttled.** `onChange` fires on every movement, which is what makes the bar track the
finger — but sending each one was sixty volume commands a second, each answered by a state packet the row
then had to reconcile. The drag felt like it was arguing with something because it was. The drawing now
follows the finger at display rate from the local value; the link gets one command per 70 ms, plus
always the final value on release. That last send is the one that must never be skipped — it is what
makes where you let go the level that sticks.

**First JVM tests in the Android module**, because this bug was invisible in the code and unmistakable on
the device, and the arithmetic is a pure function. `fractionFor` now has seven tests, including the
regression itself. One of them failed on the first run and **the test was wrong, not the code**: I had
asserted that an infinite x should clamp to maximum, but an infinite coordinate is a broken event rather
than a finger far to the right, and for a *volume* the safe answer to nonsense is to leave the level
alone. Corrected to match, with the reasoning recorded next to it.

Plain JUnit, no Robolectric or Compose test rule: what is worth testing is the mapping, not the
framework, and an Android-shaped test runtime to check a division costs minutes per run and buys nothing.

### Three-finger tap: recognised, then thrown away

*"the three finger touch doesnt really work in teh trackpad?"* It never fired, and the reason is a
mismatch the code could not see.

The scroll reference is the centroid of **two** fingers, captured when the second lands. A third finger
moves the centroid to a materially different point — and `pointerCount == 3` skipped the branch that
would have re-seated it. So the stillness test at POINTER_UP compared a three-finger centroid against a
two-finger reference, found them far apart, and concluded the gesture had moved. Every time.

The reference is now re-seated when a third finger lands, which also fixes something the neighbouring
comment warns about in its own case: without it, adding a finger mid-scroll jerks the page by a fraction
of the distance between the fingers.

Second fix in the same place: the tap window is now measured from the **last** finger to land rather than
the first. Three fingers arrive over tens of milliseconds, so timing a three-finger tap from first
contact spends most of the window before the gesture has formed.

### The percentages are gone

*"you may not show the percentage of the volume if the ui functionsa nd react well."* They existed
because the old bar was hard to read — a 5 dp line with a thumb on it — so a number had to say what the
graphic could not. A 14 dp bar whose fill *is* the level says it already, and the 38 dp column the number
reserved is 38 dp the bar now uses.

### The hint loop again, and reserving the height was not enough

The popup still widened on a long hint, and a wider popup moves the buttons **horizontally** out from
under the pointer just as effectively as a taller one moves them down — same loop, other axis. GNOME menus
size themselves to their content, and `line_wrap` alone still reports a natural width as wide as the
longest word-run.

The width is now pinned in CSS with `line_wrap_mode = WORD_CHAR` and `ellipsize = END` as the backstop.
With both dimensions fixed, no hint can change the menu's geometry at all. The general rule, now in
`GOTCHAS.md`: **the geometry of a menu must not be a function of what the pointer is over.**

### One bar instead of four

*"thicker bar, with liquid kind of filling, that there is no circle that we drag."*

`ui/Track.kt` is now the only bar this app drags: 14 dp, fill clipped by the pill so a low level reads as
a rounded sliver instead of a square stub inside a round track — that clipping is the "liquid" part, the
fill taking the shape of the vessel.

**Losing the thumb is a functional change, not a restyle.** A thumb is a *handle*: it declares that the
one place a drag may begin is a 14 dp circle, leaving the rest of the control dead. Without one the whole
bar is live, press anywhere and the level goes there — which is also what lets the bar be thick, because
it is the target now rather than decoration around the target. Tap-to-set needs
`detectTapGestures` and `detectHorizontalDragGestures` in **two separate `pointerInput` blocks**: in one
block the first detector consumes the down event and the second never sees a gesture, which is how "the
bar ignores taps" happens.

**Four call sites, not the three the backlog predicted** — Home's laptop volume, the strip's three bars,
and the per-source volume on Media. That last one is the one that mattered: it sat two rows from Home's
and had already drifted (`c.chip` against `c.track`), which is precisely the "both pages" in the
complaint.

The playhead deliberately keeps its thumb, and `offsetFraction`'s note was corrected to say so: a seek
bar's thumb is a **position readout**, not a grab handle, and removing it would take away the only thing
that says where in the track you are.

### The speaker taps to silence

New `SpeakerMuted` glyph, sharing its cone with `Speaker` so the two swap in place rather than reading as
two different controls.

**Level-based rather than a real mute, and the reason is a protocol limit worth stating:** the phone
reaches the laptop's volume through a remote-playback `VolumeProvider`, which carries a level and no mute
bit. So it drops to zero and **remembers where it was** — a mute you have to guess your way back from is
just "set to zero", and nobody thanks a control for that. The laptop's own D-Bus surface does have a real
mute (`SetMasterMute`, added yesterday) and the desktop popup uses it; giving the phone one means a new
session-protocol op, tracked as #62.


## 2026-08-26 — sleep-aware lighting, the notification flash, and four small closures

### The strip follows the laptop into sleep — `daemon/src/suspend.rs`

Asked for on 2026-08-23 and the last unbuilt item from that message. Built by reading HyperHDR's
`sources/suspend-handler/SuspendHandlerLinux.cpp`, which was worth doing twice over: it supplied one
thing that would have been missed, and it is *wrong* in one place worth departing from.

**Taken from it.** The signal is `PrepareForSleep(bool)` on `org.freedesktop.login1.Manager`, system
bus. And **resume is delayed** — HyperHDR waits three seconds before turning anything back on, because
on resume the Wi-Fi association has not completed and an immediate write goes into a dead interface.
That line is not padding and it is not obvious from first principles.

**Departed from it.** HyperHDR takes **no inhibitor**: it subscribes to the signal and queues its
shutdown asynchronously (`QUEUE_CALL_1`), with nothing making the kernel wait. Whether the lights
actually go out before the machine freezes is a race against the suspend path, and it gets worse the
faster the machine suspends. Losing it means the strip stays lit all night, which is the exact failure
the feature exists to prevent. So Orbit holds a logind **delay** inhibitor
(`Inhibit("sleep", …, "delay")`) and drops the fd when the off has been sent — a handshake rather than a
race. Confirmed held: `systemd-inhibit --list` shows `orbit / sleep / turning the LED strip off / delay`.
`delay` and not `block`: a block inhibitor prevents suspend outright, which would be a spectacular way
for a lighting feature to stop a laptop from sleeping.

The inhibitor is **re-acquired on resume**, because a delay lock is consumed by being released —
without that, the first suspend works and every later one is a race again.

Three further decisions, all in the module note:

* **The source is saved, not the power bit.** "Off, then on" restores a strip that had been following
  the screen to a plain static colour, which reads as the feature half-working.
* **A strip that was already off stays off.** Turning lights on in a dark room because a lid was lifted
  is worse than doing nothing.
* **Three restore attempts** rather than HyperHDR's single fixed wait. Retrying costs nothing when the
  first attempt works, and "the strip is dark after resume for no visible reason" is the failure it
  removes.

Still needs one real lid-close. Everything up to the signal is verified; the signal itself cannot be
spoofed by a non-root process, because the match rule includes logind as the sender.

### Notes: the phone was deleting what it promised to keep

*"the notes arent pushed to laptop in today's state."* Traced end to end, and the behaviour was worse
than the report.

Both directions of the mechanism worked. Laptop→phone: verified live, a note added with `orbitctl notes
add` appeared in the phone's shade. The create-from-the-shade path worked too, and there was a
phone-minted note (`p…`) sitting on the laptop to prove it.

The bug was in the phone's `"sync"` handler:

```kotlin
notes = LinkedHashMap()
for (n in incoming) if (n.id !in deleted) notes[n.id] = n
```

It **replaced** the phone's note map with whatever the laptop sent. So the failing case was not a note
that never left — it was a note that was *destroyed*. Write a note with the laptop away: it is saved
locally, and `onReply` even toasts *"Saved on the phone; it will sync when the laptop is back"*. On
reconnect the laptop sends its full set, which cannot contain that note, the replace drops it, and
`cancel` takes its notification out of the shade. The toast made the one promise the code could not keep.

The daemon was never at fault, and its own module note says why this had to break: the two sides *"merge
with the same rule [so] they converge without needing a leader"*. The daemon merged. This side did not —
so there was a leader after all, and it was the one without the new note.

**Fixed by merging on the phone with the daemon's rule**: a tombstone beats everything, otherwise the
later `updatedAt` wins. Anything local that the laptop lacks or has an older copy of is then pushed as
individual `put`s — reusing a path the daemon already merges and, checked rather than assumed, does not
answer with a sync of its own, so it cannot start the ping-pong the `reply` flag exists to prevent. It is
self-limiting: once the laptop has them its next sync includes them, and nothing is owed. No outbox, no
retry timer.

**Verified against the real phone, both behaviours, because the fix risks the opposite bug.**

* *A note the laptop has never heard of survives and travels.* Made the laptop forget a note with no
  tombstone (edited the store directly, daemon stopped) and restarted. Journal: `notes loaded count=1` →
  `published notes` → `note from the phone id=n1a03e68826c33ed`. The phone noticed and pushed it back.
* *A genuinely deleted note stays deleted.* This is the risk merging introduces, and the module note is
  blunt about the stakes — *"a deleted note that keeps coming back is worse than one that never deletes,
  because the user stops trusting the delete button."* Deleted properly, restarted the daemon: gone from
  the laptop, gone from the phone's shade, did not resurrect. Tombstones still win, which is exactly what
  they are for.

### The phone's screen passphrase could be set once and never changed

*"i set it once in phone, and press set? adn then run the commadn and enter that one? but it says
wrong?"* The phone was right at every step and the button had lied.

`OrbitScreenGuard.setPassphrase(ctx, current, new)` refuses to replace an existing passphrase without
the current one, which is correct. The screen calling it **always passed `current = null`**, so after
the first time every press returned *"a passphrase is already set; give the current one to change it"*
— into a `bodySmall` line under the buttons.

So: type a new passphrase, press Set, believe it took, hand that passphrase to the laptop, and the
laptop is told the answer is wrong, because the **old** passphrase is still in force. And the Allow /
Block buttons read the same field, so they were being handed a *replacement* passphrase and failing for
the same reason.

Diagnosed by measurement rather than by reading. The phone's stored state was correct — salt and key
present, `allow_remote: true` — so the configuration was not the problem. A deliberately wrong
passphrase produced a clean denial (`the phone refused … reason=the passphrase answer was wrong`), which
proved the challenge path works: matching iterations (210 000), SHA-256, 32-byte key on both sides. And
the phone logged **`failures=4`**, which is what showed the user's own attempts had already failed the
same way rather than something breaking today.

Fixed on the phone: when a passphrase exists the screen now shows *current* and *change it to* as two
fields, "Set" becomes "Change" and requires both, Allow/Block use the current one, each button is
disabled until it has what it needs, and the result line is `bodyMedium` — because every one of those
lines is either a confirmation or the reason something was refused, and the refusal being quieter than
the thing it refused is what made this invisible for weeks.

Written up in `GOTCHAS.md`, since the general shapes are reusable: a refusal rendered smaller than its
cause will be missed, and a button that needs a secret has to say *which* secret when the screen holds
two.

### Two fixes from the first real look at the new popup

**The stack was showing the laptop twice.** Orbit publishes the laptop's media to the phone as a media
session so the phone can control this machine — so reading the phone's sessions back includes this
laptop's own playback under Orbit's name. Once both sources were merged, every laptop track appeared as
itself *and* as its own reflection. *"controlling phoen media is great, but re looking at self's is
not."* Filtered on `package: dev.orbit.companion` rather than on the `"· on your laptop"` artist suffix,
because the suffix is a label someone may reword and the package is what the thing is.

**The hover hint was a flicker loop**, and a recognisable one. Showing the row grew the menu, which
pushed the controls down, which slid the hovered button out from under the pointer, which hid the row,
which pulled the button back — flickering while the cursor sat perfectly still. The pointer never moved;
the layout moved under it.

Fixed the way the user suggested: the row is now permanent and only its text changes, with an idle line
when nothing is hovered. The height therefore must not depend on the text either, so hints are capped at
110 characters — two lines at this width — and every description was rewritten to fit rather than being
truncated with an ellipsis. The reserved height and the cap are two halves of one guarantee; neither
works alone. Written up in `GOTCHAS.md`, because any hover affordance that resizes its own container
does this.

### Sound to the phone was arriving and being thrown away

Reported: the Sound button shows On, and *"the laptop sound comes from alptop one."* Two separate
things, and only one was a bug.

**The laptop still playing is by design.** Sending sound to the phone captures the sink's **monitor**,
which is a tap on what is mixed rather than a redirect of what is amplified. So it duplicates. That is
also what makes muting possible without breaking it — see below.

**The bug was the phone throwing the audio away.** Measured against a 25 s continuous tone:
**765 frames played, 587 dropped — 43%.** The delay figure read 32-37 ms the whole time, exactly on
target, which is what hid it: the rule was hitting its latency goal by discarding nearly half the sound.

Three faults, each found by measuring rather than reading, and the second and third were mine:

1. **`TARGET_MS = 30` was below the floor.** `queued` is `written - playbackHeadPosition`, and this
   file's own comment records that **1280 frames of that is device path, not queue**. At 30 ms the
   allowance is 1440 frames, so real slack was 1440 - 1280 = **160 frames** — a sixth of one 20 ms
   packet. Every packet arriving while the previous was still in flight was over the line. Restored to
   60 ms, and the floor is now *computed* from the device path plus one wire period rather than left to
   a comment, so the knob can be turned for jitter without shredding audio again.
2. **A 100 ms buffer against 260 ms of jitter.** Also already written down in the file: jitter on this
   network was measured at up to 260 ms. Five periods of buffer cannot absorb that, and it showed —
   165 underruns in 20 s. Deepened to 15 periods, and `PERFORMANCE_MODE_LOW_LATENCY` dropped: that flag
   puts the track on the fast mixer path, which comes with a small fixed buffer, and it is the right ask
   for a game synthesising its own audio and the wrong one for playing another machine's sound across a
   jittery link where the buffer is the entire defence.
3. **Then a deadlock I introduced.** With the deeper buffer, audio stopped entirely, and the
   instrumented rule said why: `queued=3840 target=2880 written=3840 head=0 state=3` — PLAYING, fed, and
   permanently silent. A deep-buffer `AudioTrack` does not start when `play()` is called; it starts when
   the buffer reaches its **start threshold, which defaults to the whole buffer**. The rule caps
   occupancy far below that, so it refused to feed the track enough to ever start, the head stayed at 0,
   `queued` only grew, and every packet was dropped. Fixed by setting the threshold explicitly to the
   same floor the rule uses, plus a guard that never starves the start — because over-buffering by a few
   packets is inaudible and silence is not.

The drop rule also gained a rate-limited log line, because the *reports* live on the write path: a
permanently-full queue was completely silent in the log, which is exactly how this went undiagnosed.

**The target now adapts.** A fixed number cannot suit both links: 0.13 ms of jitter over USB tethering,
up to 260 ms over this Wi-Fi. It starts at 60 ms and every underrun raises it by one period, upward only
within a session, capped by the buffer. Lowering it again on a quiet spell would re-starve the track at
the next hiccup, and oscillating latency is more noticeable than latency.

**Measured after:** 934 played, **2 dropped (0.2%)**, 6 underruns, the target self-tuning 60 → 180 ms and
settling at ~300 ms of delay. That delay is the price of this link's jitter, and it is now a measured
consequence rather than an accident.

**And a mute for the laptop**, since duplication is the design: `SetMasterMute` in the daemon and the
speaker glyph on the popup's volume row, which mutes **without touching the level** — deliberately
separate from `DeskMediaMasterVolume`, which unmutes as a side effect because setting a level on a muted
sink changes a number nobody can hear. The glyph carries the state and reflects the level in three steps.
The symmetric case — muting the *phone* while its audio plays here — is `BACKLOG.md` #62.

### The Screen button was gated, and said the wrong thing about it

*"tappign screen doesnt do anything. is it supposed to?"* It was supposed to, and it could not: the
phone guards its own screen with its own passphrase, and this laptop had never been told it —
`MirrorStatus.phone_passphrase_known` was `false`. `orbitctl mirror phone` prompts for it interactively
and remembers it from then on, which is why the CLI path works and the button did not.

My tile reported that as *"The phone declined"*. It had not: nobody had asked it. Now the button is
greyed with the actionable reason in its hover text — run `orbitctl mirror phone` once. Same treatment
for Code when no code is waiting, which is a state rather than a fault.

Descriptions are held on the button and read live rather than captured at build time, because a control
that cannot work has to be able to explain why, and the why is only known after a poll.

### The media card was invisible, and is now a stack over both devices

Asked for: *"at the place of volume, should it not be the media player and i wanted tab wise volume…
also we will have multiple cards stacked if possibel for different media, with quick control by
traversing through them."*

**First, a bug that had hidden the whole card.** `refresh()` read
`Array.isArray(list) ? list : []` against `MediaSessions`, which returns
`{active_key, sessions: [...]}` and once returned a bare array. After the daemon changed shape every
session silently became zero, `_current` was null, and the row hid itself — no crash, no log line, just
absent. It went unnoticed while two YouTube tabs and a phone session were live, and the panel capsule's
now-playing line added two days earlier was reading the same empty list, so **that never worked either**.
Both shapes are accepted now, because tolerance costs one `??` and the alternative is this exact failure
the next time either side moves.

**Then the stack.** One card per source, over *both* devices: phone sessions and every laptop player —
and `DeskMedia.players` is one entry per browser **tab**, which is what makes per-tab volume possible,
since each tab carries its own id and its own volume. `‹ Laptop · 2/4 ›` with arrows, per-card transport,
and a per-card volume slider.

Normalising the two sources into one card shape is where the real work was, because they describe the
same things in different units:

* volume as an **index out of `volume_max`** (3 of 15, Android's stream volume) versus a **0.0–1.0
  fraction** (PipeWire and MPRIS). Cards carry the fraction and remember the phone's step count, so a
  write converts back — sending a fraction to the phone would land as step 0 or 1 and mute it.
* **microseconds** (MPRIS) versus **milliseconds** (the phone).
* `status: "Playing"` versus `playing: true`.
* Commands differ too: the laptop's takes no value argument and has a separate `DeskMediaSeek` with an
  int64, so one shared call would have had to lie about one of them.

**The selection is pinned by key, not by index.** Sessions come and go; an index would silently move the
selection to whatever slid into that slot. And it is pinned at all because "whichever is playing" — the
old meaning of `_current` — changes under you as playback state changes, which is the same complaint the
phone's source list had two days ago.

### Hover descriptions, and three status lights

*"can we have a very short description of what the button does… the text of description will only be
shown on hover, not else."* One dim line at the top, written by whatever the pointer is over, hidden at
rest — which is exactly why the descriptions could come back after being cut for taking too much room.
A caption under every button is the list layout returning in disguise, and a five-button row has no space
for five sentences.

Driven by `notify::hover` rather than enter/leave events, so it reads the hover state St.Button is
already keeping for its own styling instead of adding a second notion of the same thing that could
disagree. Keyboard focus counts as hover, because someone tabbing through the grid needs the description
more, not less. The label is cleared as well as hidden: a stale string in a hidden actor is still
measured, so a long one left behind would change the popup's width permanently.

And three lights on the right edge of the status line — phone, strip, room, the user's own order.
*"not hte animated one as i think that is not achievable in gnome popup like this"* — correct, and for a
better reason than they gave: a rotating arc would be an animation running whenever the menu is open,
plus a Clutter timeline per light to tear down.

Three states, not two: `true`, `false`, and **`null` for unknown** — which is not a shade of "bad".
Unknown means nothing asked or nothing answered where an answer was not expected; false means asked,
somewhere it should have answered, and silence. Collapsing them is how an indicator starts lying the
moment you leave the house — the same rule the phone's rings already follow. Unknown draws as a hollow
ring rather than a dim grey dot so it can never read as a faint "fine". Green and red are deliberately
**not** the accent colour: the accent means *on*, which is a different statement from *reachable*.

The two microcontrollers are polled whether or not the menu is open, unlike everything else in the Deck,
because the lights exist to answer "is that device there" before you go looking — and the panel is
visible all the time.

### The Deck: the popup rebuilt as a grid

*"do you see the difference of compactness? i dont want to omuch text and a list, i want grid with
proper alignment… yours is too descriptive ot having to omuch space."* Side-by-side screenshots of
`roomcontrol`'s popup and mine. The complaint was exact and the reference was already on disk, so it was
read rather than eyeballed.

**The look comes from one line in `roomcontrol`'s stylesheet**, worth quoting because it is the whole
technique: *"Geometry and a hairline edge only. No background, no hover, no radius, no colours — all of
that comes from the `.popup-menu-item` class on the buttons themselves."* That is why the reference looks
native instead of imitating native, and why its strip toggle is pink on this machine — that is the
user's own accent colour, not a colour anyone chose. So `:checked` here uses `-st-accent-color` /
`-st-accent-fg-color`, confirmed supported in Shell 50's theme. Hardcoding a blue would have looked
right on exactly one desktop.

Two traps came with it, both already learned by whoever wrote the reference: `popup-menu-item` and **not**
`.button` (which carries a solid grey fill whose hover is the same grey four percent lighter, and reads
as dead), and menu-item labels ellipsize by default — which is how the reference once showed
"Lights & F…".

**What actually changed is density, not styling.** A row per control spends the popup's whole height on
six controls; a row of buttons spends one row on five. So:

* Three status rows — daemon, peer, link — became **one** dim line joined by middle dots.
* Six switch rows became **three button rows**: lights and fan, fan speed, scenes.
* Twelve captioned tiles became **one four-button Phone row** for the daily four, and the other eight —
  announce, refresh, the display toggles, tray, lock-on-leave, remote control — went behind a single
  collapsed **Settings** row, along with Limitations and the TLS fingerprint. Per the user: anything not
  touched daily is Barycentre's, and until Barycentre exists one collapsed row is the honest stand-in.
  The fingerprint is read once ever and was costing three wrapped lines every day.

**Order is media, volume, lights, then the rest**, as asked — the order they are reached for.

**Two daemon methods had to exist for this and did not.** Both are small and both were genuinely
missing, not merely unexposed:

* `LightBrightness` — there was no way to set strip brightness over D-Bus at all. The phone reaches it
  through the session protocol's `strip` command and `orbitctl` could not do it either.
* `MasterVolume` — the *setter* has been on the bus since the phone's volume panel was built and the
  getter never was. A slider initialised from nothing sits at zero and jumps the volume the moment it is
  touched, which is worse than having no slider.

**Three unit-and-field errors, caught by testing the calls rather than trusting their names.**
`DeskMediaMasterVolume` takes a 0.0–1.0 fraction, not a percentage — `orbitctl` divides by 100 before
calling, which is the tell, and sending 48 would clamp to full volume instantly. `DeskMedia` carries no
master volume at all. And `LightStatus` nests the device's numbers under a per-backend object
(`wled.brightness`), because the top level describes *which backend answered*.

And the `setToggleState` trap from the previous entry applies to the strip switch here too, with the
same guard: it re-emits `toggled`, so drawing a reading would command the device to match the reading it
came from.

### The house, and eleven other things, are on the laptop now

*"there are a lot of things i cannot use right now as they are still cli. so please work on makign the
computer sifcde control."*

I audited `orbitctl`'s verb list against what the GNOME popup exposed. **The entire D-Bus surface was
already there** — 100-plus methods, everything the CLI can do — and the popup exposed almost none of it:
six tiles, four of which only toggled the extension's own display settings. So none of this needed daemon
work. It needed a surface.

**A room section** (`extension/lib/room.js`). Three relays as switches, fan speed 0–4, the strip's source
selector, and room profiles by name. Four decisions in it worth keeping:

* **Absolute, never toggle.** Relays go out as `relay-on`/`relay-off`, never the bare `relay` kind, which
  is a toggle. A switch that draws a known position must not send a command whose meaning depends on what
  the device currently believes — one use of the wall switch would invert every tap afterwards.
* **The stagger belongs to the daemon.** The firmware needs relay changes spaced out and the daemon
  enforces that. There is deliberately no delay here; two staggers would make the second tap of a pair
  feel dead. Instead a switch shows as *pending, named* — "waiting for Main light" — until a fresh
  reading confirms it, so a queued command looks queued.
* **Confirmed by reading, not by return value.** `EspCommand` returning true means the daemon accepted
  it, which with the stagger can be over a second before the wall changes.
* **Only while the popup is open.** Every read here is a request the microcontroller answers over the
  same serial line its own sampler uses.

**Six new live tiles**, a new tile kind whose state comes from the daemon: find phone, copy OTP, sound to
phone, phone screen, GNOME tray, lock on leave, remote control. `sync()` stays a cheap GSettings pass;
`syncLive()` does the D-Bus round trips and runs only while the menu is open.

Details that came from reading each status document rather than assuming:

* **OTP is read before it is taken.** `OtpTake` *consumes* the code, so a speculative call destroys the
  one thing wanted. The result is reported by length, never by value — this menu can be open on a shared
  screen.
* **Audio-out reads `requested`, not `streaming`.** Digitally silent frames are deliberately not sent, so
  `streaming` is false whenever nothing is playing — a tile driven by it would switch itself off between
  songs.
* **Proximity distinguishes enabled from armed.** Armed means the phone has been seen and a departure
  would now count; "On" alone would hide the case where it is watching nothing.
* **Remote control re-enables as `relative`**, the weaker of the two grants, for the one switch that
  hands another device control of this desktop. It was previously only settable *and only checkable*
  from the command line.
* **A stale tile was deleted.** `profiles` had said "not yet — Phase 4" for weeks after profiles started
  working. Nothing makes an out-of-date "unavailable" reason wrong in a way anyone notices.

**Two mistakes caught before install, one by a new check.**

`MirrorStatus` was the obvious method for "is a mirror running" and is the wrong one: it describes the
*offer* — announcing, granted, denied, guard state — and has no `running` field. Reading one yields
`undefined` and a tile that says "Off" for ever, including while a mirror is on screen. The live answer
is a `Streams` entry whose `kind` is `mirror-in`.

And `extension/check.sh` is new, because `daemon.js` carries a warning I then walked straight into: a
backtick inside its XML template literal **silently terminates the string**. The result is still valid
JavaScript, so `node --check` passes while every method after that point vanishes from the interface —
failing later as `FooRemote is not a function`, which reads like an extension bug. I introduced 22 of
them across two edits. The script strips-checks that, parses the XML as a document to prove it is not
truncated, and cross-references every `call('X')` in the extension against the declarations. On its
first run it caught `InputStatus` and `InputEnable` being called and never declared — a runtime
TypeError that would have shipped.

### The sleep hook's first real test failed, and the cause was two levels down

The user suspended the machine: **the strip went off correctly**, and on wake screen-following did not
come back. *"hyperhdr could do it, if the laptop was suspended when hyperhdr was running, it used to
refetch the window automtically once the laptop wakes up."*

**The proximate cause** was the lock screen. All three resume attempts were refused with
`Session creation inhibited`, which in Mutter has one source — the lock inhibiting remote access, which
also *terminates* any live session. With `lock-delay 0` the session locks the instant the machine wakes,
so +3 s, +6 s and +9 s all landed inside it. The log said "expected while Wi-Fi reassociates", which was
my assumption written down as fact; it now reports the error verbatim and says only what it is waiting
for.

**The root cause was mine, and worse.** `main.rs` already runs a 20-second supervisor that restarts the
engine whenever the persisted preference says lighting is wanted and nothing is running. It would have
restored this resume by itself, twenty seconds after the unlock. It did nothing because the sleep path
had turned it off: the off went through `apply_source(…, "off")`, which persists *intent* —
`ambient.json` to `{"enabled": false}`, `lights.json` to `{"wanted": "off"}` — and the supervisor's own
comment says the persisted preference is the authority so that *"supervision can never fight the user"*.
A sleeping laptop had been made indistinguishable from a user switching the lighting off.

That also meant the phone would show the chosen source as `off` after every suspend, silently replacing
a choice nobody made.

**Both fixed, and recovery now has three independent chances.**

* `sleep_off()` stops the engine and cuts power and **touches no preference file**. The general rule,
  now in `GOTCHAS.md`: an automatic action must not write to the store that records what the user asked
  for.
* An unlock watcher — `org.gnome.ScreenSaver`'s `ActiveChanged` on the session bus, which is the half of
  HyperHDR's `SuspendHandlerLinux.cpp` skipped the first time. It rebuilds three seconds after the
  screen comes back, both for a source still owed from a resume *and* for the plain lock-and-return case,
  which had been quietly killing screen-following on every lock with nothing to bring it back.
* The supervisor that was there all along.

Verified by fault injection rather than argument: killing the `gst-launch-1.0` grabber outright, the
engine was back **11.4 s** later unaided. The suspend and unlock edges still need a person — neither
`PrepareForSleep` nor `ActiveChanged` can be spoofed by a non-root process, since the match rules name
their senders.

### The notification flash is wired — and it was not one line

`docs/BACKLOG.md` #1 called this "one line, in a file the agent that built the rest was not allowed to
touch". The call site is one line. What was missing was a *policy*, and both of the first answers to it
were wrong — found by testing against the real phone, not by reading.

**Wrong answer 1: which classes flash.** The first cut excluded class `other` (no category declared,
default importance) as bulk noise. A test notification landed in exactly that bucket, and so does most
of what real apps send — `classify` already puts *ongoing* and *progress* notifications in their own
classes, so what is left in `other` is an app that chose to interrupt and never filled in a category
field. Excluding it would have made the whole feature look broken while behaving as designed. It now
flashes dimly. Still excluded: `progress`, `transport`, `system`, `promo`, `other-low`.

**Wrong answer 2: what counts as a new event.** The first gate was "is this key already in `live`",
which is in-memory. The phone resends its whole shade on every reconnect — **28 notifications in one
second, measured** — so after any daemon restart the entire shade would have strobed. And it fails the
other way too: Android reuses one key for a whole message thread, so that gate flashes for the first
message of a conversation and then never again.

The fix reuses the answer that already existed. `DesktopNotifier` has a *persisted* content-hash record
that stops those 28 re-announcing themselves; `would_announce()` exposes the same question. The rule is
now **the strip flashes exactly when a bubble appears**, which is coherent and observable. Calls are the
one exception, because the call plugin presents them so no bubble is posted, and a ringing call reposts
every second as its duration ticks — there, first sight of the key is the event.

Measured after the fix: **0 flashes** across a restart's 28-notification resync; a flash for a new
notification; a flash for a changed one on the same key.

Colours carry information rather than just marking an arrival: call green, alarm/error red, message
blue, reminder amber, social violet, high-importance white, plain `other` dim grey. A successful flash
now logs, so "did the strip flash?" is answerable — and `Ok(false)` (the preference is off) is
distinguished from an error, because "the strip did not flash" has two very different causes.

### Keyboard moves the screen instead of covering it

Reported twice — Media's search box and the Trackpad's type-to-laptop field — and it was one cause, as
predicted. The sizing was half wrong, though: `TrackpadActivity` **already** had `adjustResize`, with a
comment explaining why it was added. What no part of the app had was anything consuming the inset —
**zero `imePadding()` calls in the entire Android source**. The window is edge-to-edge
(`setDecorFitsSystemWindows(false)`), so the platform reports the keyboard and leaves it to the app to
make room; nothing did, so the keyboard drew over whatever was there.

Fixed at the window root in `MainActivity`, not per screen: `OrbitApp` returns early for the
full-screen trackpad and that path has a text field too, so one place that cannot be forgotten beats
three that can. `adjustResize` added to `MainActivity` as well — neither half works alone, since
without it the window pans instead of resizing and fights the padding rather than feeding it.

### Three small closures

* **The two useless commands are gone** — `ping-laptop` and `what-is-playing`, out of
  `~/.config/orbit/commands.json` (backed up beside it). `lock` is all that remains, which is itself
  worth noticing: the run-commands list is now thin enough that #18's quick-action grid is the better
  home for this kind of thing.
* **Note previews** — `collapsedPreview()` in `OrbitNotes.kt`. The reported bug was that a three-line
  note looked like a one-line note; writing the fix surfaced a second one, that a note *starting* with a
  blank line showed an **empty** notification. The ellipsis appears only when more text actually
  follows, never on a genuinely one-line note, because a long single line is already truncated by
  Android and that is a different thing being said with the same glyph.
* **Dead code in `ui/Lights.kt`** — `Brightness()` and `Toggle()` deleted (120 lines), and **five**
  unused imports rather than the two the backlog claimed. Two refusals worth recording. `AC_BUTTONS` and
  `AcGrid` were **kept** and annotated: that table is a hardware fact verified three ways against the
  real handset, the AC screen is parked rather than cancelled, and deleting verified data to silence a
  lint would mean re-deriving it from the remote when the IR LED is replaced. And `getValue`/`setValue`
  looked unused to a grep but are not — 16 `by` delegations need them, and removing them would not have
  compiled.

### Three media bugs, and two of them were duplicated facts rather than gaps

**The source list stops moving.** *"the list of source playing kind of shuffles themselves based on teh
playing media. but i want to keep their position fixed once they are in the list."* The daemon's order is
derived from playback state — the one thing that changes while you are looking at the list — so pausing
Firefox moved it under your thumb and the next tap hit VLC. `rememberFirstSeenOrder` assigns each id a
slot on first sight and never reassigns it; an id that leaves keeps its slot, so a restarted player comes
back where it was rather than at the end. Fixed **inside `SourcePicker`** rather than at its one call
site, so a second caller cannot reintroduce it. Deliberately not fixed in the daemon: its order is
correct for what it is for, since `DeskPlayers.pick` needs to know which player to put on the card. This
is presentation, and only this list has it.

**Album art on the compact card.** The backlog called this "a wiring gap on one surface". It was a
**duplicated claim**. Both cards carried their own comment saying `deskmedia` sends no art field — true
when written, made false when the browser extension began publishing per-tab artwork — and only the
large card's copy was ever corrected. So the art appeared there and never on Home. `ArtTile` is now
`internal` and drawn at 44dp on Home and 76dp in Media, which is one fact in one place.

**The capsule says what is playing.** The backlog said the data was already on the island's feed. It was
on the feed and **not being fetched**: `_mediaSection.refresh()` only ran while the popup was open, so a
capsule reading it would have seen nothing all day. Media is now polled regardless, with `_apply()` gated
on the menu being open — so with the popup closed it costs one D-Bus call and no label rebuild, no cover
decode and no position ticker. Three constraints, each from what the panel actually is:

* **Playing only.** A paused title sitting in the panel for an hour is worse than the peer name it
  replaced.
* **24 characters, hard.** The capsule label deliberately never ellipsizes, so an untruncated track title
  shoves the clock along on every track change.
* **A `♪` prefix**, so a track title does not read as the name of a paired device.

The peer name and the media line are held as *separate* fields on the island, which is not tidiness: the
poll calls `setState` before it refreshes media, so one shared field would have the poll blanking the
title and the refresh restoring it — a capsule flickering between two texts on a ten-second timer.

**Needs a logout.** Changed extension JS is not re-imported by disable/enable. `BUILD_STAMP` bumped to
`2026-08-26T18:55` so the journal can prove which build is running.

### Schedules were already built, on the ESP

Not code, but it changes what a backlog item *is*, so it belongs here. The user pointed out that the
ESP8266 already schedules, and it does: ten EEPROM slots behind a signature guard, NTP with a
`MIN_VALID_EPOCH` gate, day-of-week bitmask, one-time flag, chains of up to four actions, 27 action ids,
and per-slot fire bookkeeping so a skipped minute neither double-fires nor loses the alarm. Four
endpoints exist; the daemon already reads them. The "alarms are read-only" policy in
`integration/esp.rs` cited EEPROM wear (not a real constraint at 100 bytes per edit) and the daemon's
real clock (true, and beside the point — the ESP fires with the laptop off). Reversed, with the
clock-versus-condition split that keeps it one kind of schedule rather than two. Full reasoning in
`BACKLOG.md` §0c.


## Ambient lighting stops mid-session — FIXED and verified on hardware 2026-08-21

Reported: "the led lights were reacting well to sound but in middle of playing it suddenly went back to
normal glowing and even if i play pause the song playing on laptop it doesn't go back to that
sound reactive mode."

So the engine stops and does not come back on its own, and nothing about the audio restarts it. Not
diagnosed yet, and **not diagnosable away from the hardware** — the strip is only reachable at home.

**Cause found and fixed.** The run loop did `if !ok { break }` — a *single* failed write ended the session
permanently. Against a strip that stalls about one request in three, that gave the engine an expected life
of roughly three frames. Nothing restarted it either, which is why play/pause appeared to do nothing: the
engine holds no reconnect and audio going quiet and loud again does not re-enter the loop. It now tolerates
up to 30 consecutive failures (~3 s at 10 fps) and logs when the strip starts answering again.

**Verified on the hardware, and testing found the first fix was only half of it.**

Tolerating write failures was necessary but not sufficient, and two things only a real test could show:

1. **The threshold was in the wrong unit.** 30 consecutive failures was sized against "about 10 frames a
   second"; the engine actually runs at **20** (measured: 400 frames per 20 seconds), so it was 1.5 seconds
   of tolerance, not three. It is now a wall-clock `WRITE_GRACE` of 15 seconds, because a frame count
   silently changes meaning whenever the frame rate does and nobody reasons in frames anyway.
2. **Nothing ever restarted it.** This was the larger half and the user's actual complaint — "even if i play
   pause the song playing on laptop it doesnt go back to that sound reactive mode". The engine holds no
   reconnect and audio going quiet and loud again does not re-enter its loop. A supervisor now sits above
   the engine in `main.rs`, retrying every 20s whenever the persisted preference says on and the engine is
   not running. The preference is the authority, so an explicit `ambient off` is never fought.

Method worth reusing: the failure was **induced**, not waited for — `iptables -I OUTPUT -d <strip> -j DROP`
makes local sends fail with EPERM immediately, so an outage of any length can be produced on demand. Two
earlier runs looked like passes and were not: one because the strip happened to be healthy for the whole
test, one because an 8-second outage sat inside the grace period. The proof is the third run — a 75-second
blackhole ended the session, and **22 seconds after the strip returned it was running again with nothing
touched by hand**.

The two facts the fix was built on:

- The strip's Wi-Fi is genuinely unreliable: over three consecutive requests, two answered in 0.67 s and
  0.12 s and the third timed out at 6 s, with LAN ping RTT peaking at 1055 ms. Roughly one request in
  three stalls.
- The *probe* was made resilient to that (three attempts, negative result cached briefly), but the
  **running** engine was not. A mid-stream write failure is the obvious suspect and has not been ruled in
  or out.

Also unfixed and separate: `ambient off` immediately followed by `ambient on` fails with "ambient audio is
already running", because `stop()` sets a flag and the loop only exits on the sidecar's next line. A
couple of seconds' wait works.

## Accepted limitations — not bugs, will not be fixed

- **DRM video is black when mirroring.** YouTube full screen shows nothing on the phone. This is
  Widevine's protected output path doing exactly its job; any mirror that could capture it would be a
  broken DRM implementation. The user reached the same conclusion: "i guess that's security of streaming
  platform, so it's okay."
- **Clipboard phone → laptop cannot be automatic.** Android 13 forbids a background app from reading the
  clipboard. The only routes to a focus-less read are being the default keyboard or stealing input focus
  with an overlay, both rejected deliberately. It is one tap, best via "Send to laptop" in the text
  selection toolbar.
- **Answer and hang up need ADB.** Injecting the key events a headset sends requires a privilege no
  Android app may hold, so call control does not work without a cable. The audio path over Bluetooth is
  separate and does not need one.
- **Call audio routing was removed**, not parked. The user tried it and asked for it to go: "the control
  to revert the call to speaker or phone or laptop doesn't work well, we can drop it. the native phone
  control are fine."

### Super+V floating clipboard picker — BUILT 2026-08-23, NOT yet confirmed on screen

A GNOME-level shortcut that opens a clipboard-history popup at the pointer, keyboard- or mouse-driven,
where picking an entry puts it on the clipboard ready for the user's own Ctrl+V. Code is written, deployed
and loads cleanly; the **shortcut is confirmed registered**, but nobody has yet seen the popup — read
"What is verified" below before believing any of it works.

**What was built** — `extension/lib/clippicker.js` (new, ~470 lines), wired from `extension.js`, two new
gschema keys, two prefs rows, one stylesheet block. **No Rust at all**, and that is the main design finding:

* *List history* → the existing `ClipboardHistory()` D-Bus method, exactly as `clipboardmenu.js` uses it.
  The `Entry` shape was re-confirmed against the running daemon rather than assumed:
  `{"text","at","source","pinned","image"}`, with `html` omitted when absent.
* *Set clipboard to entry N* → **no daemon surface at all, deliberately.** The Shell writes the selection
  itself. Everything the flicker investigation above established says the daemon is the wrong end for this:
  `wl-paste` costs one focus transition, `wl-copy` two, and a background Wayland client cannot own the
  selection at all. Inside gnome-shell none of that applies, because the Shell *is* the compositor. So a
  new D-Bus method would have been strictly worse than the free option. This is the whole reason the
  feature lives in the extension.
* Image entries put the **bytes** on the clipboard via `St.Clipboard.set_content`, loaded from the path in
  `ImageInfo` — not the `[image 800x450 jpeg, 27 KB]` label, which is only what the row *displays*.

**Three implementation decisions worth not re-litigating:**

1. **It is a `PopupMenu` + `PopupMenuManager`, not hand-rolled chrome.** That buys, correctly: a modal grab
   pushed on open and *popped on close*, Escape, click-outside, Up/Down via `global.focus_manager`, Enter,
   and `set_child_above_sibling` on open — which is also the blur-my-shell answer, since our actor lands in
   `uiGroup` above the blur rather than beside it. Hand-rolling a modal would have re-implemented all of it
   and coexisted worse with the three actor-patching extensions (§5.4).
2. **The pointer position is carried by a 1×1 transparent anchor actor.** BoxPointer then does the work:
   it finds the monitor with `findMonitorForActor`, clamps horizontally to *that monitor's work area* and
   flips above the pointer when there is no room below. So the dual-monitor requirement (eDP-1 + HDMI-1,
   lid shut at home) is met without this file knowing anything about monitors. What BoxPointer does **not**
   do is shrink an over-tall box, so the row count is also capped against the work-area height
   (`_rowBudget`), with the remainder counted in a footer line the way the panel submenu already does.
   `opacity: 0` on the anchor, not `visible: false` — BoxPointer skips repositioning entirely for an
   unmapped source actor and the popup would open at (0, 0).
3. **A conflict means Orbit declines the key, and says so.** Mutter keeps one binding per combination:
   registering a second logs "Overwriting existing binding" and then one of the two silently stops firing,
   with neither side told. So the GSettings keybinding schemas are scanned *before* registering (including
   the relocatable `custom-keybinding` paths — this machine has three, ulauncher on Alt+Space among them),
   and a match means no grab, a `log()`, a `Main.notify`, and a panel-menu row that states the reason and
   still opens the picker on click. Every schema is looked up through `SettingsSchemaSource` first, because
   `new Gio.Settings({schema_id})` on an uninstalled schema **aborts the process** rather than throwing.
   The scan cannot see a binding another *extension* registered from a literal accelerator — nothing
   exposes those — so "bound" means "nothing in GSettings claims it", not "the key definitely reaches us".

**The iteration loop — this is the reusable finding.** GOTCHAS says an extension iteration costs a logout.
It does not have to any more:

* **`gnome-shell --nested` is gone in GNOME 50. The flag is now `--devkit`.** `dbus-run-session -- gnome-shell
  --wayland --devkit --wayland-display=orbit-n1` starts a real nested Shell in a window, on its own session
  bus, in ~14 s, and it loads the installed extension — the journal shows
  `Orbit: enable() — build 2026-08-23T16:40`. Without `--devkit` mutter picks the native backend and dies
  with "Failed to take control of the session: EBUSY". `tools/clean-profile.sh` was therefore not needed:
  the nested shell loads the same enabled set, which is a *better* coexistence test.
* Its env is published on its own bus at `org.gnome.Mutter.Devkit` → `Env` (`WAYLAND_DISPLAY`, its own
  `DISPLAY`, its own `XAUTHORITY`), which is how you reach it from outside.
* Start `orbitd` with `DBUS_SESSION_BUS_ADDRESS` set to that bus and the extension finds it — verified,
  `Orbit: daemon appeared` / `RegisterShellBridge -> true`. Its TLS/UDP/1799 listeners collide with the
  real daemon and log "Address already in use"; harmless for D-Bus work, but note it also restores ambient
  lighting and virtual input, so it fights the real daemon over WLED. Kill it promptly.
* A driver script is at `/tmp/.../scratchpad/nested.sh` (start/stop/bus). **Do not `pkill -f` a pattern
  that appears in your own command line** — it kills the calling shell. That cost three attempts.

**What is verified, precisely:**

* The extension loads in the nested Shell with no JS error, on GNOME Shell 50.4 with the real enabled
  extension set (blur-my-shell, just-perfection, desktop-cube, dash-to-dock, user-theme, WhiteSur-Dark).
* `Orbit: clipboard picker bound to Super+V` — the grab succeeded, and the conflict scan correctly found
  nothing (Super+V really is free on this machine; the three custom shortcuts are Alt+Space, MyComputer
  and Mail).
* The daemon side: `ClipboardHistory()` returns the shape the picker parses, confirmed by pushing entries
  and reading them back on both the real and the nested bus. The probe entry was cleared afterwards; the
  real daemon's history is back to `[]`.
* All JS passes `node --check`; the schema compiles; `tools/install-extension.sh` has deployed it.

**What is NOT verified — assume nothing here works until a human looks:**

* **Nobody has seen the popup.** Synthetic input never reached the nested Shell: `xdotool key super+v`
  through its own Xwayland (`DISPLAY=:2` plus its `XAUTHORITY`) produced no observable effect, and
  `org.gnome.Shell.Screenshot` on the nested bus refuses with "Screenshot is not allowed", so there is no
  image either. The untried route is `org.gnome.Mutter.RemoteDesktop.CreateSession` +
  `NotifyKeyboardKeysym` on the nested bus — that is the next thing to attempt, and it would also let a
  pick be driven and read back with `WAYLAND_DISPLAY=orbit-n1 wl-paste`.
* Therefore unverified: that the popup appears at the pointer, the work-area clamping, the row-budget cap,
  Up/Down/Enter/Escape, digit picks, click-outside, that the grab releases cleanly, that a picked entry
  actually lands on the clipboard, and that blur-my-shell does not paint over it.
* `_pickText` read-back logging exists exactly so the last of those is answerable from the journal rather
  than by assumption: a successful pick prints `Orbit: clipboard picker set N chars, verified`, and a
  write that did not take prints a mismatch and raises a notification.

**To activate it (user action required):** the code is already deployed. Changed extension JS needs a
**logout** — disable/enable does not re-import a module (trap 1 in `tools/install-extension.sh`), so the
running Shell is still executing the pre-Super+V build. After logging back in, `Super+V` should open it;
`journalctl --user -b | grep 'clipboard picker'` says whether the grab was taken and why not if it was not.
Nothing else to enable — `clip-picker` defaults on, and the list works even with clipboard *capture* off,
because the phone can fill the history.

**Left undone / known limits:**

* The `html` flavour of an entry is dropped: the picker offers plain text only. Offering two flavours from
  the Shell needs one `MetaSelectionSource` per MIME type and `St.Clipboard.set_content` takes a single
  type, so this is a real piece of work, not an oversight.
* Picking does not move the entry to the top of the history. Deliberate — reordering on read would make the
  digit keys mean something different every time — but worth revisiting if the user expects MRU order.
* `ROW_PX = 46` is a conservative constant, not a measurement of the live theme. Over-estimating shows one
  row fewer than fits; under-estimating would push rows off screen, which is why it errs high.
* No Rust was added or touched, so `cargo test` was not run for this work — the daemon is being edited by
  another agent concurrently and a failure there would not have been mine to report.

### A joystick in place of the arrow-key row — BUILT 2026-08-21. Spec below is SUPERSEDED, kept for history.

**Read this first.** The design below was revised twice by the user during the build and the built behaviour
differs from it in three ways. Anyone treating the text below as the spec will get it wrong:

1. **Only two rings are drawn at rest** — the dead zone and the arrow ring. The Home/End and Ctrl+ rings
   bloom on touch and collapse on release. The resting footprint is 144dp; expanded is 240dp.
2. **The arrows are buttons.** A tap fires once, immediately. A sustained press repeats. **The dwell rule
   described below is gone** — it was replaced by a *settle* threshold (4dp per 512ms, i.e. 8dp/s) because
   at a 128ms dwell a slow crossing typed six stray arrows before its Home.
3. **The rings bloom into the joystick's own reserved blank area, not over the pad.** The user asked for
   both "rings appear over the trackpad" and "centred in its card", and those are in tension — a circle
   growing from a fixed centre needs equal room on all sides, and overlapping the pad is what made it sit
   low. Centring won, at the cost of 48dp of pad height. **This is still open to reversal** if the user
   prefers the pad height.

Also built and not in the text below: a commit pulses outward with a strong haptic while a cancel drains
inward with none, the cancel becomes visible after 1024ms *while the finger is still down* (the window is
when the cancel is shown, never a deadline after which the outer key fires), and the latched-out arrow ring
dims to 0.05 so "why did no arrow fire" answers itself.

The user's spec, close to verbatim: moving the joystick left presses Left and **holding** that position holds
the key; same in the other three directions. Pushing **beyond** the normal ring left or right presses
**Home** or **End** once — and that must *not* also hold Left or Right. Beyond top or bottom presses
**Page Up** or **Page Down**. If space allows, a ring beyond *those* fires the **Ctrl+** variants. The
centre pressed once does nothing; pressed **twice** it presses Enter. And: "if we swipe far but come back
and release on middle of joystick in okayish time, the activity should be cancelled."

**Four rings, then, measured from the centre:** dead zone · arrows (repeat while held) · Home/End/PgUp/PgDn ·
Ctrl+ those.

Two things make this harder than it looks, and both are the reason it is worth writing down rather than
discovering during the build:

**1. Sliding out must not fire the ring it passes through.** A finger travelling to the outer ring crosses
the arrow ring on the way, so a naive implementation types a stray Left before every Home. Two rules fix
it together: an arrow only fires after a short **dwell** in its ring, so passing through is silent; and the
ring is **latched on entry to the outermost ring reached** — once the gesture has been in ring 2, ring 1 is
dead for the rest of that gesture even if the finger comes back through it. That second rule is what the
user meant by "this activity should not trigger holding the left or right".

**2. Cancelling implies the outer rings fire on release, not on crossing.** You cannot un-press a key that
has already been sent, so if returning to the centre is to cancel, the outer rings must commit on **release**
while the arrow ring commits **immediately and repeats** — they are deliberately different, because an arrow
wants to be responsive and a Ctrl+End does not want to be an accident. The cancel window ("okayish time")
should be generous; somewhere around a second from leaving the outer ring to releasing in the centre.

Everything needed already exists on the wire: `tapKeySym` sends any keysym, and the Ctrl+ combinations are
two `key` ops with `pressed` true/false around the arrow — the same critical path the buttons use, so
ordering is guaranteed and a release can never be dropped.

**Where it goes:** `TrackpadPad` now owns every gesture rule and both send paths, so the joystick belongs
there as a sibling of the pad rather than in any host — which means the standalone activity, the app's
Trackpad tab and the full-screen mode all get it at once.

Deferred only to avoid two agents editing the trackpad surfaces at the same time, not because of doubt about
the design.

#### The joystick's animation

Asked for on 2026-08-21: "when comes in focus, like pressed, it pops up showing a cool animation (like you
know how iOS with Siri does) and sliding on it show a cool animation and so does releasing it."

The interesting constraint is that this joystick's animation can carry **information** rather than only
decoration, and that is what should shape it — the gesture already needs to tell the user which of four
rings the finger is in, and whether a release committed or cancelled. So:

**On press — bloom.** The base grows out from under the finger with a soft violet radial glow, spring-eased.
This is the Siri-ish moment and it is purely welcoming, which is fine: it is also the only point in the
gesture where nothing is at stake yet.

**While sliding — the ring lights up.** The ring the finger currently occupies illuminates, and the outer
rings sit dim behind it. That is not decoration: rings 2 and 3 fire on *release*, so without a visible
indication the user cannot know what they are about to send. It also makes the latch rule visible — once
the gesture has committed to an outer ring, the arrow ring should visibly go dark and stay dark, so "why
did no arrow fire" answers itself.

**On release — two clearly different endings.** A commit gives a short confirming pulse outward from the
ring that fired. A **cancel** must look nothing like it: the glow drains inward and fades with no pulse.
The cancel gesture is invisible otherwise — you would have no way to tell a successful cancel from a
Ctrl+End you did not want.

Three engineering constraints, all of which come from things already measured in this project:

- **No cost to input latency.** The trackpad's entire value is that injection is ~5 ms end to end. The
  animation must be driven from the touch events already arriving plus one `invalidate()` when something
  actually changed — never a separate animator ticking against the touch handler, and never a blur.
  A `RadialGradient` shader must be cached and only rebuilt when its radius changes, since allocating one
  per frame is the classic way a custom View starts dropping frames.
- **16 ms multiples and spring easing**, matching `extension/lib/island.js`, so the phone and the desktop
  agree about how Orbit moves.
- **Reduced motion degrades to a still form, never to nothing.** The island's rule applies here with more
  force than usual, because the ring indication is load-bearing: with animation off, the active ring must
  still be *drawn* highlighted — it simply appears rather than blooming.

### Shift+Enter on the joystick centre — specified 2026-08-21, not built

The user wants Shift+Enter reachable without opening the keyboard, either from the joystick centre or
from the text-entry ("send after typing") flow. Their words: *"a button of shift plus enter. in the
joystick it will be double tap for shift plus enter, triple for normal enter"*.

So on the joystick's dead-zone centre:

| gesture | sends |
|---|---|
| single tap | nothing (it is the cancel target — unchanged) |
| double tap | **Shift+Enter** |
| triple tap | **Enter** |

**This reassigns an existing binding.** Double-tap centre is Enter today, so double-tap becomes
Shift+Enter and Enter moves out to triple. Worth confirming with the user before building, for one
reason: in most applications Enter is the frequent action (send, confirm) and Shift+Enter the occasional
one (newline), so this puts the common case behind the longer gesture. That may well be deliberate — in a
chat client a newline is the thing you cannot otherwise reach, and Enter is already a corner-adjacent key
— but it is the kind of mapping that is annoying to discover is backwards after it ships.

Implementation notes for whoever picks this up:

* A triple tap means the double-tap handler can no longer fire on the second tap; it has to wait out the
  multi-tap window to know whether a third is coming. That inserts a deliberate delay into Shift+Enter
  which was not there for Enter, and the window has to be long enough for a real third tap but short
  enough not to feel broken. Measure it rather than guessing.
* Shift here should go through the same latch-aware path the joystick's Ctrl+ ring uses
  (`val bracket = !isLatched(KS_SHIFT_L)`), so a Shift the user has *already* latched from the extra-keys
  row is neither pressed twice nor released underneath them.
* `KS_SHIFT_L` (0xFFE1) already exists in `TrackpadPad`.

### No media timeline — diagnosed 2026-08-21, BUILT 2026-08-22

The phone shows no playhead or progress bar for laptop media. **Not a bug in the daemon or the phone** —
both behave correctly on the data available. Firefox's MPRIS implementation simply does not provide it,
measured against the live session while a YouTube video was playing:

```
Metadata:  mpris:trackid, xesam:title, xesam:album, xesam:artist, xesam:url    <- no mpris:length
Position = 0                                                                  <- while Playing
CanSeek  = true
PlaybackStatus = "Playing"
```

So there is no duration to draw a proportion against and no playhead to place. `ui/NowPlaying.kt` already
handles this deliberately and says so: a progress bar with no duration has no proportion to draw, so it is
absent rather than dimmed — unlike every other unavailable control there, which is dimmed.

Note the contradiction Firefox ships: `CanSeek = true` while `Position` is pinned at 0. It claims the seek
capability and withholds the information that would make seeking meaningful. Anything that trusts
`CanSeek` alone will offer a draggable bar that cannot be positioned.

**The fix was the browser extension, and it is built** — `browser/`, with the receiving routes in
`daemon/src/automation/mod.rs` and the merge in `plugin::deskmedia::merge_browser_tabs`. It reads
`video.currentTime` and `video.duration` from the page, which is the real state rather than whatever the
browser elected to publish over D-Bus. As predicted, one data source filled `position_us`, `length_us` and
`art` together: the fields and the phone-side rendering already existed and were starved, not missing.

Measured after building it, on a locally served 95-second clip: `length_us` 95000000 agreeing with
`ffprobe` to the microsecond, a live `position_us`, two tabs of one Firefox process as two independent
players with volumes 0.8 and 0.4, and a seek to 70.0s landing at 70.15s.

Two honest corrections to the diagnosis above, from that measurement:

* **Firefox's MPRIS is not uniformly empty.** When a page publishes a complete `navigator.mediaSession`,
  Firefox 153 does mirror `mpris:length`, a non-zero `Position` and an `mpris:artUrl` into MPRIS. The
  starvation is site-dependent; the YouTube measurement above stands, but "Firefox publishes nothing"
  would be too strong.
* **`mpris:artUrl`, when it exists, is a `file://` path inside Firefox's own profile directory**, which
  the phone cannot fetch. So the extension's `http(s)` URL is better regardless.

What survives both corrections is the part MPRIS cannot do at any site: **one instance per browser
process, so per-tab players and per-tab volume are impossible without the extension.** Verified — MPRIS
`Volume` read 1.0 while the tab was actually at 0.3.

The extension is *not permanently installed*: release Firefox refuses unsigned add-ons, and the signed-XPI
route needs the user's addons.mozilla.org account. Today it is a temporary load that is lost on restart.
See `browser/README.md` #installing.

### The Lights tab — BUILT 2026-08-22

Was read-only; is now a control surface. `daemon/src/plugin/lights.rs` (new) carries the ESP8266's three
relays, the four-speed fan, the three-mode dimmer and the twelve AC infrared buttons, plus the LED strip's
power and brightness. `OrbitRoom.kt` is the phone half and `ui/Lights.kt` the screen.

**Both reasons it used to be read-only had gone, and neither by accident:**

1. The old screen talked to the ESP *directly over HTTP*, which is precisely the "second client" that
   would defeat the relay stagger's brownout guard — so it could only make calls the firmware classifies
   as `Actuation::None`. Everything now goes through the daemon, into the one queue that knows about the
   stagger.
2. `/api/state` used to answer 404. It answers `{"src":"measured","relays":[1,0,1],"fan":2,...}` now, so
   absolute control ("turn the light on") is meaningful where before only a blind toggle was possible.

Routing through the daemon also means it works anywhere the phone can reach the *laptop* rather than only
on the ESP's own Wi-Fi, and it keeps the daemon as the ESP's sole client — which matters because the ESP
has no authentication of any kind, so the auth boundary is the paired TLS session.

**Verified on hardware:** the tab renders real state (Main light on, Night light off, Fan power on, fan at
step 2, "measured on the device") matching the daemon snapshot exactly, and a full actuation round trip on
the strip — tap → daemon → `on=True → False → True`.

**Not verified:** the mains actuators (relays, fan, dimmer, AC). Same code path as the strip, differing
only in target device, but toggling someone's ceiling light to prove a UI works is not a test worth
running unasked. Needs one tap each from the user.

**Two things worth knowing for the next screen:**

* `Orbit.colors.accentText` **is** the accent colour (`0xFFA78BFA` in dark, identical to `accent`). It
  means "text in the accent colour" for use on an ordinary background. Painted *on* accent it is
  invisible — it rendered the fan's selected step as a blank purple block and made the toggle knobs
  disappear. Anything drawn on `accent` needs a fixed ink; this file uses `OnAccent = 0xFF17151B`, the
  same remedy the joystick's centre label already uses for the same reason.
* `Modifier.padding` on an already-sized `Box` shrinks its content rather than moving the box, so it
  cannot be used to make a toggle knob travel. `absoluteOffset` can.

### The clipboard flicker on the LAPTOP — fixed 2026-08-23

**Fixed.** Kept at length because two rounds of diagnosis were wrong before this one, and because the
mechanism is a genuinely surprising property of GNOME's Wayland clipboard that will matter to anything
else that touches the selection.

**The two earlier misdiagnoses.** First a full investigation proved the flicker was Samsung's "Copied to
clipboard." toast on the *phone*, with frame captures and a SurfaceFlinger trace. That work is sound and
its conclusion is true — the toast exists and cannot be suppressed — but it was not what the user was
reporting. Their correction: *"the clipboard flicker was on laptop not on android."* Second, the dock:
ruled out by the user, who turned `intellihide` off and still saw it. What actually blinks is the focused
window's own chrome — *"the window also flickers, like the components of vs blinks"*.

**The mechanism, measured.** The flicker detector was a GTK window watching its own `is-active` and
printing every transition — a stand-in for VS Code, since a focus change is exactly what makes an Electron
app repaint its chrome. With that running:

* **Every `wl-paste` invocation costs one focus transition. Every `wl-copy` costs two.** Controls either
  side of each call showed none. This is not incidental: wl-clipboard has to create a surface and be given
  the seat's focus, because GNOME hands the selection only to a focused client. wl-clipboard 2.2.1;
  `--watch` is not available here at all ("Watch mode requires a compositor that supports the data-control
  protocol"), so the clipboard-manager pattern of one long-lived watcher is not on the table.
* So the flicker on **every** local copy was `ClipboardPlugin::local_html`, which runs `wl-paste
  --list-types` and then `wl-paste --type text/html` on each captured copy to see whether there is an HTML
  flavour worth forwarding. Two blips per copy, every copy — the thing the user was actually seeing.
* And a second, larger cascade behind it, which is the part the previous note had right for the wrong
  reason: copy on the laptop → the extension captures it → we forward it to the phone → the phone puts it
  on its own clipboard → the phone's watcher reports it *back*, now with an HTML flavour → `ingest_rich`
  saw text it had not stored with that exact HTML, so the dedup missed it → and we rewrote **this**
  laptop's clipboard with the text it already held. That rewrite spawned a fresh `orbit-clip-rich.py`,
  which mapped a window to claim the selection, then a verification read, then a `wl-copy` fallback. Up to
  seven focus transitions, arriving anywhere from a second to a minute after the copy.
* **Mutter will not let a background Wayland client own the selection, and will not let one re-offer.**
  `wl_data_device.set_selection` carries a serial and Mutter ignores any request whose serial is not newer
  than the current owner's; a client with no recent input event has no such serial. Measured directly: a
  GTK client that mapped a window, claimed, hid the window and then called `set_content` again had the
  second offer silently dropped — `set_content` returned true, `is_local` read true, and `wl-paste`
  returned the *previous* owner's content. Taking the selection back after `wl-copy` stole it failed the
  same way.

  This kills the fix the previous note proposed. "One long-lived holder that maps once and thereafter
  updates its offer" cannot work on Wayland: every new claim needs a new focus event, so every copy would
  flicker exactly as before.

**What actually works: be an X11 client.** An X11 selection owner needs only a window to *exist* — not to
be mapped, not to be focused — and Mutter's XWayland selection bridge republishes the X11 CLIPBOARD
selection to Wayland clients with every target intact, `text/html` included. So the holder now asks for
`GDK_BACKEND=x11,wayland` — GDK tries the list in order, so a session with no XWayland still gets the old
flickering-but-working path rather than no clipboard — and on X11 it never creates a window at all. Measured with the daemon stopped so nothing else
could touch the clipboard: **three successive offers from one holder, including taking the selection back
after `wl-copy` had it, produced zero focus transitions**, and a single `wl-paste` in the same run produced
one, as calibration. Reads work the same way, which is what let `local_html` stop shelling out to
`wl-paste`.

**What changed:**

* `tools/orbit-clip-rich.py` is now a long-lived holder driven by JSON lines on stdin — `offer` (text,
  optionally html), `read`, `ping`, `quit` — instead of a one-shot process per copy. It forces the X11
  backend, keeps the old map-a-window Wayland path as a fallback for a session without XWayland, and exits
  when its stdin closes, which is what makes a persistent holder safe.
* `daemon/src/plugin/clipboard.rs` keeps one holder (`HolderProc`), restarts it if it stops answering, and
  routes the rich write, the plain write and the HTML read through it. `wl-copy`/`wl-paste` remain as
  fallbacks, documented as costing a flicker.
* Echo suppression: rich content that is our own laptop copy coming back from the phone enriches the
  history entry that is already there and **does not touch the desktop clipboard**. Rewriting the
  clipboard with what it already holds was pure cost, and visible cost.

**Two other bugs found while measuring, both real:**

* The helper used `Gtk.Application` with a fixed application id, which is single-instance over D-Bus. Any
  leftover holder owned the name, so every later invocation handed its arguments to that one and exited —
  printing `{"ok": false}` while doing nothing. Every rich clipboard write had been failing for as long as
  one stale holder lingered, which is why the log is full of "the desktop clipboard has the plain text
  only". It uses `Gtk.init` and a plain main loop now.
* A helper whose claim failed never noticed the clipboard moving on, so it stayed resident for ever: one
  ~100 MB python process per failed copy. One had been alive for 28 minutes holding nothing. The holder
  now dies with the daemon's pipe, and there is a test for exactly that.

**Verified:** both flavours paste (`wl-paste`, and `text/html` present in `--list-types`), re-offer,
plain-only offer, reading another client's selection, taking the selection back from `wl-copy`, bad JSON
and unknown ops answered rather than crashing, and the holder exiting on EOF — 22 checks in a driver
script, plus 13 new tests in `cargo test`.

**Still flickers, deliberately:** `image_from_local_clipboard` and the image write still use
`wl-paste`/`wl-copy`. Those run only when the user explicitly asks to send or receive a clipboard image,
and images are not something the X11 text holder handles. The `wl-copy`/`wl-paste` fallbacks flicker too,
by definition, and are only reached when python, GTK or XWayland is missing.

**Not to be confused with:** the phone-side Samsung toast, which is real, separate, unsuppressible, and
triggered by the `setPrimaryClip` that is the feature. See the note above; the user has been told and it is
their call whether to trade automatic clipboard sync for silence.

### A local settings page, reached from the GNOME popup — specified 2026-08-22, not built

The user's words:

> i want a setting to be accessible where i can handle a lot of variables that might require change later.
> but showing them in the gnome pop up is not the best thing, so we will have a button there in the pop up
> that redirects us to a local page, which contains buttons selectors or any settings or any variables to
> enter.

So: **one button in the popup, and everything else on a page.** The popup stays a status surface — which is
what `island.js` already argues it is — and the long tail of tunables lives somewhere with room for them.

**The infrastructure already exists and should be reused, not rebuilt.** The daemon serves the automation
API over HTTP on `127.0.0.1:1799` (`integration::http`'s server half, and `automation::Api`). A settings
page is another route on that server, not a new process, a new port, or a framework. The existing server is
deliberately tiny — "a `match` on `(method, path)` is enough for a dozen routes and is easier to audit than
a macro" — and a settings page is a handful more routes.

**The security position is already established and must not be weakened.** From the manifest's own
limitations: *"the automation API binds to loopback only and must never be exposed without something
authenticating in front of it."* A settings page that writes real configuration is a bigger prize than a
read API, so: loopback only, and the existing `X-Orbit-Token` header stays the gate for anything that
mutates. Opening it to the LAN "for convenience from the phone" would hand room control to anyone on the
Wi-Fi.

**What it should cover**, gathered from settings that already exist and are currently reachable only by
CLI or by editing JSON:

* Everything in `~/.config/orbit/`: `ambient.json`, `call-duck.json`, `commands.json`, `input.json`,
  `photos.json`, `profiles.json`, `screenguard.json`, `volumekeys.json`. Every one of these is a real
  setting a user might want to change and none has a UI.
* The tunables currently living as constants: announce intervals, the LAN connect timeout, the transient
  label durations, ambient's write grace, the solicit rate limit.
* Device addresses that are currently environment variables — `ORBIT_ESP_HOST`, `ORBIT_WLED`.

**This is a dependency, not just an item.** The phone's More tab and its Settings screen are also on the
list, and if settings live on a local page then both of those become *links to it* rather than a second
hand-built settings UI. Building the phone's settings screen first would mean building it twice. Do the
page first.

### The light indicators flicker when the fan changes — ROOT CAUSE FOUND 2026-08-23, mitigated

The user: *"when i decrease teh fan i dont knwo why but the data starts to glitch, teh light status starts
toggling (with no chagne to relay, just the indicator)"*.

**They were exactly right that the relay never moves — the *measurement* is what lies.** And the fan is a
trigger, not the cause: it happens spontaneously too.

**Measured, not reasoned.** Polling the ESP's own `/api/state` at 12 Hz for 28 s with the room untouched:
**9 of 293 readings (3.1%) came back `[0,0,0]`** — every relay off at once — while the truth was `[1,0,1]`
throughout. Every single bad reading was all-three-off; never partial, never a false *on*. `age_ms` was
17–88 ms on the bad ones, so the Arduino genuinely *sent* a fresh line claiming all-off. The corruption is
upstream of the NodeMCU.

**The cause, in `ARDUINO_v1.5.ino`.** `optoStates[i]` is not a level — it is *"did I see a LOW pulse from
this optocoupler within the last `OFF_THRESHOLD` (100 ms)"*, because the optocoupler pulses at twice mains
frequency while the line is live. `getOptoState()` sits **inside** the `loopIntervalTime` (50 ms) gate, so
there are only **two** sampling opportunities per threshold window, and all three relays are tested against
the same `now`. Starve the sampler by one extra cycle and *every relay that was on flips to false
together*.

Starving it is easy: a 96-byte state line at 9600 baud blocks ~33 ms once the AVR's 64-byte TX buffer
fills; `Serial.readStringUntil('\n')` blocks for its **default 1000 ms timeout** if a line arrives without
its terminator; an IR send blocks for tens of ms. A fan change does the first two inside one cycle —
command in, `reportState(true)` forced straight out, `changeFanSpeed()` → `clearSpeed()` → two
`updateShiftRegister()` calls — which is why it bursts there and why the user noticed it there.

**The nastiest property, found by A/B and worth remembering: reading the state is what corrupts the
state.** With a second poller running, the raw rate rose to **67 of 327 (20.5%)** and individual glitches
lasted **1.2–2.3 seconds** instead of 90–190 ms. Every `/api/state` makes the NodeMCU talk to the Arduino
over the same 9600 baud line that starves the sampler, so polling harder makes it worse.

**That killed the obvious fix.** The first filter re-read after 400 ms and required agreement — sized
against the 90–190 ms figure. Because glitches stretch under load, the confirming read landed *inside* the
same glitch and agreed with it: rate only fell 20.5% → 6.1%. Any filter that answers a suspect read by
issuing another read feeds the thing it is trying to survive.

**What is deployed now** (`daemon/src/integration/esp.rs`), built on the defect being one-directional — a
stalled sampler can only fabricate an *off*, since an "on" needs a real pulse:

* A relay reading **on** publishes immediately, and retires any pending candidate.
* A relay **we commanded** off within `COMMAND_TRUST` (4 s) publishes immediately — the user's own button
  press must not wait. `Command::relays_touched()` deliberately grants a **fan command nothing**: it drives
  `relayState[3..5]`, not the measured relays, and it is the worst case.
* Any other off is held until the **next scheduled read agrees** — no extra request, so the feedback loop
  is not fed. Costs one poll (~2 s) on an uncommanded off, e.g. the wall switch. A late truth beats a fast
  lie. `fan`/`dim` always pass straight through — they come from `relayState[]`, and the fan read correctly
  through every glitch.

Honest bound: **this is mitigation, not a cure.** A glitch spanning two consecutive polls still surfaces.

**The real fix is written and needs a flash: `firmware/arduino/ARDUINO_v1.6/`.** It hoists `getOptoState()`
out of the 50 ms gate (three `digitalRead`s — it was never worth rate-limiting) so sampling runs at loop
speed with thousands of samples of margin instead of two, and adds `Serial.setTimeout(20)` so a truncated
line cannot block for a second. `OFF_THRESHOLD` stays at 100 ms deliberately — it is the right figure for
the physics and was never the problem; raising it would have slowed genuine off-detection to hide a
scheduling bug. **The Arduino is flashed over USB by hand, so this is a "needs you" item.**
`Esp::suppressed_readings()` is how to tell whether the daemon filter is still earning its place: after
v1.6 it should stop climbing.

### Super+V picker — two corrections from first real use, 2026-08-23

The picker shipped earlier the same day and the user found both faults immediately, which is worth noting
in itself: the build reported click-outside dismissal as working *because the code asked a PopupMenuManager
for it*, and nobody had been able to drive the popup to check.

**1. It would not dismiss on an outside click.** *"the super plus v opens a pop up. it should disappear if
we press outside of it. rightnow it sticks."*

`PopupMenuManager` does give this for free — but its owner here is the 1×1 `reactive: false` anchor actor
that exists so BoxPointer has something to measure for monitor/work-area clamping. **A non-reactive actor
cannot receive button events**, so the manager never saw the dismissing click. Escape kept working
throughout, because key events reach the focused row instead — which is exactly why a code read did not
catch it, and why "the manager handles input" was true in general and false in this arrangement.

Fixed by watching `global.stage` for `captured-event` while open and closing on a `BUTTON_PRESS` /
`TOUCH_BEGIN` whose source is not inside the menu actor. Deliberately at the stage rather than by making
the anchor reactive: the anchor keeps doing its one job, and this does not depend on which actor the Shell
chose to push the modal grab onto.

**2. Enter now pastes, not just copies.** *"the enter key should paste teh text in focus not just copy it"*.

This reverses an explicit earlier decision — the original comment said *"deliberately not a paste: injecting
Ctrl+V is a separate and much more fragile thing"*. The reasoning that makes it acceptable now is the
**ordering**: putting the entry on the clipboard is the contract and still fails loudly, and the paste is a
convenience layered on top. If the injection misfires the entry is on the clipboard for a manual paste, so
the fallback is the old behaviour rather than a broken one.

Three details that are load-bearing:

* **The paste must happen after the close, not in the pick.** While the popup is up we hold a modal grab
  and the application has no key focus, so an injected Ctrl+V lands on the grab and does nothing. It is
  fired from the `open-state-changed` close handler, after `PASTE_DELAY_MS` (90 ms) — one hop for two
  races, focus restoration and the clipboard write reaching the Wayland selection.
* **The focused window is captured at pick time**, before the close, because that is the last moment it is
  still the application rather than us.
* **Ctrl+V is not universal**, and this is the honest limit. Terminals bind Ctrl+Shift+V, since Ctrl+V is a
  control character to a shell, so the captured window's `wm_class` picks between the two against a
  `TERMINALS` substring list. A terminal missing from that list pastes nothing rather than doing something
  wrong — cost of an omission is small, fix is one string.

A virtual keyboard device (`Clutter.Seat.create_virtual_device`) is the only way to inject, and it exists
only inside the Shell — the same privilege argument that put the clipboard *write* here rather than in the
daemon. It is created once and cached, since one per pick leaks a device per pick, and dropped in
`destroy()`.

**Verified:** every Clutter symbol on the new path exists with the expected value, checked against the real
`Clutter-18` typelib (`GI_TYPELIB_PATH=/usr/lib64/mutter-18 LD_LIBRARY_PATH=/usr/lib64/mutter-18 gjs`):
`KeyState.PRESSED=1`, `RELEASED=0`, `InputDeviceType.KEYBOARD_DEVICE=1`, `KEY_Control_L=65507`,
`KEY_Shift_L=65505`, `KEY_v=118`, `EventType.BUTTON_PRESS=6`, `TOUCH_BEGIN=9`, and
`Actor.contains` / `Seat.create_virtual_device` / `VirtualInputDevice.notify_keyval` all present. That
retires the only real risk a code read cannot cover, since a wrong enum name here would fail at paste time
rather than at load. The install script's syntax check passes and the file is deployed.

**Still unverified, and needs a logout first** (changed extension JS is not re-imported by
disable/enable): that the popup appears at the pointer, that the outside click now dismisses it, and that
a picked entry actually lands in the focused application. Nobody has yet seen this popup with their own
eyes.

### Arduino OTA — the reset problem solved in software, 2026-08-23

The bridge (`NODEMCU_v1.6/avrbridge.h`) works: armed over HTTP, a TCP connect on port 3333 shuttles bytes
to the Arduino, verified `to_arduino: 2` / `to_client: 13` in both directions. What blocked it was purely
**getting the Arduino into its bootloader**, and the hardware route turned out not to be available: a 3.3 V
ESP pin through the Pro Mini's DTR capacitor can only pull a 5 V board's RESET down to 1.7 V, which is
above the reset threshold. Measured, repeatable, and unfixable in software. See `GOTCHAS.md`.

**The answer is that the Arduino resets itself.** `ARDUINO_v1.6` answers `{"bootloader":1337}` on the
serial line that already exists by jumping into its own boot section. No reset wire is involved at all, so
no transistor and no rewiring is needed — the cost is one USB flash to install it, which was already
happening for the optocoupler fix.

**A jump, not a watchdog reset**, and the reasoning matters because the usual trick is wrong here in *both*
directions depending on which bootloader the board carries. ATmegaBOOT built with `WATCHDOG_MODS` clears
the watchdog and then does `if (!(ch & _BV(EXTRF))) app_start()` — it skips the bootloader unless the reset
was *external*, so a watchdog reset runs straight past it. Built without `WATCHDOG_MODS` it never disables
the watchdog, so a 15 ms timeout re-fires long before the ~1 s sync window elapses: an infinite reset loop
recoverable only with an ISP programmer. Jumping bypasses the `EXTRF` check because it is not a reset.

**The failure mode is benign by design.** If avrdude never connects, the bootloader times out and jumps to
0x0000 — the reset vector — so crt0 re-runs and the sketch starts normally. Nothing hangs. The visible cost
is the same as any reset: the shift register returns to defaults, so the lights and fan switch off.

The reset pulse on D2 is still fired before the bridge opens, deliberately. It is a no-op today, but it
costs nothing and becomes the *better* path if a transistor pull-down is ever fitted — because it works on
an Arduino running any firmware, including one whose sketch is too broken to answer a serial command. That
is worth keeping as a way back.

**One unknown, and it is one constant.** `BOOTLOADER_BYTE_ADDR` is `0x7800`, correct for a 2 KB ATmegaBOOT
section — the Arduino IDE's "Pro or Pro Mini" default, which uploads at 57600. A board carrying optiboot
has a 512-byte section at `0x7E00`. **The upload speed the IDE reports identifies which**: 57600 →
ATmegaBOOT, the value is right; 115200 → optiboot, change it. Getting it wrong jumps into the middle of the
boot section and hangs until a power cycle.

**Sequence for the one USB flash:** flash `ARDUINO_v1.6` (optocoupler fix + bootloader entry), note the
upload speed, and from then on: `curl "http://192.168.1.20/api/avrBridge?on=1"` then
`avrdude -c arduino -p atmega328p -P net:192.168.1.20:3333 -b 57600 -U flash:w:sketch.hex:i`.

---

## 2026-08-27 — Barycentre becomes the control centre, and a POST that needed no token

### The page, and what is now on it

*"well the ui is okay but wasnt it an entire control centre with a lot of settings?"* — it was one status
panel and a relay row. Four sections went in, all of them things that previously existed only as `curl`:

* **Schedules.** The ESP8266 already keeps ten alarm slots in EEPROM and fires them itself, which is why
  they were never reimplemented laptop-side: *"esp one is simpler, adn on computer it can go xomplex"*.
  Barycentre now writes and clears them — weekday chips, an action list, a one-shot flag — and reads back
  what the device actually stored rather than what was sent. `/esp/clock` is on the page too, because a
  schedule is meaningless if the device's clock never synced and nothing else said so.
* **Saved looks.** A native `<input type=color>` rather than another row of hardcoded swatches: the
  platform's picker is genuinely continuous, keyboard reachable and remembers recent choices, and a canvas
  wheel would have been more code and worse at all three. A look is a name plus colour plus brightness;
  the swatch *is* the button, so a saved look is recognisable without reading its name.
* **Which apps reach this desktop.** Every package the laptop has actually received a notification from,
  with a switch each. This is the *"we can have a settign page to select app to exclude or incluide"* ask.
  Media notifications stay withheld regardless — dismissing one stops the phone's player, which is the bug
  that started the whole thread.
* **This desktop.** The extension's own GSettings keys, which is the last of the *"if you fin dnaythign
  else, you can move them yo barycentre"* material. Known limitations moved in behind a `<details>`.

### A colour cannot win against a stream

Applying a saved look reported success and the wall stayed dark. Screen-following and the music modes write
every LED about twenty times a second over realtime UDP and the last packet wins, so a colour written
underneath one survives about 50 ms. The brightness stuck — nothing streams brightness — which is what made
it look like a half-working feature rather than a losing race.

So an explicit colour request now takes the strip first, and *says so* (`switched_from`) rather than doing it
quietly. A **timed** colour does not: that is a flash, it puts itself back, and it must not evict a stream it
is only borrowing from. Verified both arms: `duration=600` left the source on `screen`, an untimed colour
reported `switched_from: "screen"` and moved it to `static`.

The first attempt at this fix did nothing at all, and is worth recording because it failed silently. It read
`source_report()["strip_source"]["source"]` — but `strip_source` is a wrapper the *snapshot* adds, not a key
at that level, so the lookup returned `None`, `switched_from` came back `null`, and everything looked like it
had been considered. The engine's own `ambient.is_running()` is the authority and cannot be reshaped out from
under the call site.

### A POST that inherited a GET's exemption

The auth gate asked `is_public(path)` and nothing else. That was fine while every public path was read-only —
and it stopped being fine the moment a route had a public GET and a mutating POST at the *same* path.
`/desk/prefs` was the third such route, after `/notifications/excluded` and `/lock`.

Found with one `curl`, not by reading:

```
POST /desk/prefs?key=show-battery&value=false     with no header at all
{"key":"show-battery","ok":true,"value":false}    and the key really changed
```

`POST /lock` was reachable the same way, and that one enables and disables lock-on-leave.

The allowlist grants a **read**, not a path. The gate is now a pure `Api::gate(method, path) -> Gate`, split
out precisely so it can be tested — constructing an `Api` needs every plugin and a live WLED, and this bug
was invisible in the code and obvious in one request. Six tests cover it, including that an unknown path
fails closed and that anything which is not GET or HEAD counts as mutating. Live after the fix: those three
POSTs return 401, their GETs still return 200.

`is_public`'s own doc comment now says it grants the GET, because the next person to add a row there is the
person who needs to know.

### Writing GSettings from the daemon

The extension's preferences are GSettings keys under a schema that is **not** installed system-wide, so every
call needs `--schemadir`; the installed extension's copy is preferred over the repo's because that is the
schema the running Shell actually loaded and is therefore the one whose values it is watching.

Shelling out to `gsettings` rather than talking to dconf over D-Bus: `gsettings set` already validates against
the schema's own ranges and refuses an out-of-range value with a non-zero exit, and the alternative is
reimplementing GVariant for four types. It is safe because of the shape rather than because of trust —
`Command` gets an argument vector and never a shell string, the key must match a `KEYS` entry verbatim, and
the value is rendered from an already-parsed `bool`/`i64`. A caller cannot reach `gsettings` with a string of
their own choosing.

Two details that matter more than they look:

* **Written keys are read back before being reported.** The schema can bound a value tighter than the
  whitelist does, and a silent clamp reported as the number that was typed is the kind of lie that makes a
  settings page untrustworthy.
* **These apply immediately** — the extension holds `changed::` watchers on all of them — which is the
  opposite of changed extension *JS*, and the page says so. It is the one part of the extension a web page
  can genuinely control without a logout.

`clip-picker-hotkey` is deliberately absent. Rebinding an accelerator from a text box, with no conflict scan
and no way to show what already owns the combination, is worse than the extension's own prefs dialog; it
belongs with the shortcut remapper (#60).

### Test residue cleared

Two schedules written to the ESP during testing (07:30 weekdays "Main light on", 23:15 daily "Main light
off") would have fired on the user's morning. Cleared — all ten slots read back `en:0`. The "Warm evening"
preset deleted and the strip returned to `screen`, which is where it was found.

394 daemon tests pass.

### Three tiles that were dead on tap

Adding power tiles to the quick-settings grid meant reading `_onTap`, and its switch handles `toggle`,
`action` and `unavailable` — **not `live`**, the kind added earlier the same day for the CLI-only
switches. So the tray, lock-on-leave and remote-control tiles drew, read their state from the daemon on
every menu open, showed `On · phone here` and similar, and did **nothing whatsoever** when tapped.

Same shape as the volume bar caching a zero width: the visible half was right, so nothing looked wrong.

Fixed, and with it a second thing that would have shipped broken: `unavailable` was a static *kind*, so a
`live` tile that learned at read time it could not work would still have fired. The guard is now on
`tile.live.unavailable`, ahead of the kind switch — which is what stops the Hibernate tile calling
`Hibernate()` on a machine that cannot.

### The power ladder, and the answer logind actually gives

Five new tiles: Lock, Do not disturb, Sleep, Hibernate, Shut down. Not six — light and fan were already
in the popup's room row and "Orbit Node on/off" is the strip source selector, so those would have been
second controls for the same things.

All five deliberately bypass orbitd. These are the desktop's own business, the daemon has no such
methods, and routing them through it would buy a hop and a second place to be wrong. Lock goes through
`org.gnome.ScreenSaver` — the interface the proximity lock already uses, so the two cannot diverge. DND
is GNOME's real switch, `org.gnome.desktop.notifications show-banners` inverted, so turning it on here
also turns it on in the calendar popover; there is no key called "dnd" anywhere.

`CanHibernate` returns **`na`** on this laptop, not `no`, and the difference is the whole tile. logind
answers with one of four words: `yes`, `challenge` (allowed, polkit will prompt), `no` (refused by
policy), `na` (the machine cannot). Swap here is zram — 15.5 GiB of it — and zram lives in the memory
hibernation would have to write out, so there is nowhere to put it. Reporting that as a policy refusal
would have sent anyone reading it to polkit for a swap problem. The tile is greyed and says exactly why,
per §3.2, rather than being hidden.

Shut down goes through `org.gnome.SessionManager.Shutdown()` **because** that raises GNOME's own
confirmation dialog with its countdown. logind's `PowerOff` goes straight down, and on a two-column grid
where the neighbouring tile is Refresh, that difference is whether a mis-tap is recoverable.

All four interfaces confirmed reachable before install: `SessionManager`, `ScreenSaver`, `CanSuspend`
→ `yes`, `CanHibernate` → `na`. `check.sh` passes — 58 methods declared, 50 called, none missing.
Installed as `BUILD_STAMP = '2026-08-27T21:10-power'`; **a logout is owed** for this and for the earlier
notes submenu.

### The byte counter was answering a different question

`orbitctl streams` printed `45 MiB` and `pipeline=running`, and that was read as health. It is not the
same claim for every stream, and the difference is which pump moves the bytes:

* `mirror-out`, `audio-out` — the pump reads the child's **stdout** and writes the socket, so the count
  sits past every element. A climbing figure does mean media is leaving.
* `webcam`, `mirror-in`, `audio-in` — the pump writes the child's **stdin**. A climbing figure means the
  pipeline is *accepting* input and says nothing whatsoever about the far side.

That second case is how the virtual camera reported 440 KiB/s and `pipeline=running` for weeks while
`videorate` held every frame and exactly one reached `/dev/video9`.

So `StreamKind::counts_output()` now states which side each kind's counter is on, `Status` carries
`bytes_are_output` and a composed `health` sentence, and `orbitctl streams` prints `45 MiB in` — with the
caveat in words and the check that would actually settle it:

```
webcam     1280x720@30  45 MiB in  pipeline=running
    45 MiB have been accepted *into* the pipeline. What reaches the far end is not measured — a
    pipeline can accept input and emit nothing, which is exactly how the virtual camera looked
    healthy while delivering one frame.
    To verify: grab two frames a second apart and compare them.
      ffmpeg -f v4l2 -i /dev/video9 -frames:v 1 -y a.png \
        && sleep 1 && ffmpeg -f v4l2 -i /dev/video9 -frames:v 1 -y b.png \
        && md5sum a.png b.png
```

Audio is the one stdin-fed kind that already had a real end-to-end signal — `AudioLevel` measures the
samples, so 1.536 Mbps of digital zeros from a phone call is distinguishable from music — and where that
exists it is reported instead of the caveat.

**What was attempted and does not work here, so nobody repeats it:** an exact output-side buffer count
via GStreamer. `identity silent=false` printed nothing on this build, and `GST_DEBUG=identity:5` produced
zero lines while `GST_DEBUG=5` produced 20,998 — so the element's per-buffer logging is not available.
v4l2loopback has no frame counter in sysfs either (`buffers` is an allocation count, and `/dev/video9` is
OBS's device, not Orbit's). What remains is a v4l2 grab from the daemon or a GStreamer tracer, both real
work. Until then the status says the output is unmeasured, which is the property that stops it *hiding*
the next bug even though it does not catch it.

Seven tests, including one asserting a webcam stream can never render without the caveat, and one
checking that a dead pipeline says so before mentioning any byte count at all — bytes moved before a
pipeline died are not health either. 401 daemon tests pass.

### Keyboard shortcuts, in GNOME's list rather than Orbit's

*"keybord shortcut remapper (or like option from native setting that i currently use)"* — the
parenthesis picks the design. Orbit populates `org.gnome.settings-daemon.plugins.media-keys
custom-keybindings`, so the shortcuts are real GNOME shortcuts: they show up in Settings → Keyboard,
they fire whether or not orbitd is running, and they can be edited or deleted there as well as in
Barycentre. Nothing in the Shell grabs a key.

Twenty-one actions, all **absolute** — `esp relay 1 on`, never `flip`. A key is pressed blind, with no
idea what state the house is in, and half of them will be pressed twice because a keyboard reports
nothing back; `flip` on a key is a light that is on or off depending on how many times somebody leant on
it. A test asserts no action contains `flip`, and another asserts none contains `discard`, `shutdown`,
`selftest`, `clear`, `rm` or `delete` — a mis-pressed key should not be able to do anything expensive.

**Most of the module is about not destroying shortcuts it did not create.** `custom-keybindings` is a
shared list and this laptop already had three entries in it — ulauncher on `<Alt>space`, a file-manager
key, a Gmail key — none of which Orbit knows anything about. So:

* an entry is Orbit's **only** if its `name` starts with `Orbit: `. Nothing else is written to, renamed
  or removed, whatever its command says;
* a new entry takes the lowest `customN` **not present in the list**. Counting the list would have
  handed back `custom2` on a list of `[custom0, custom2]` and silently overwritten a live entry;
* the list is always rewritten from the list just read, plus or minus exactly one path — never rebuilt
  from Orbit's own idea of what should be in it.

Verified against the real GSettings, and the last check is the one that matters:

```
BEFORE  [custom0, custom1, custom2]
<Alt>space           → 409, "already bound to \"ulauncher-toggle\""
l                    → 400, "would stop that key working everywhere else … Add a modifier — <Super>l"
<Super>              → 400, "a combination of modifiers alone is not a shortcut"
delete custom0       → 403, "was not created by Orbit, so Orbit will not delete it"
bind light-off       → custom3, '/home/rohi-s/.local/bin/orbitctl esp relay 1 off'
remap light-off      → same path, replaced: "<Super><Shift>k"   (moved, not duplicated)
AFTER   [custom0, custom1, custom2]  — ulauncher-toggle, Open File Manager, Open Gmail
```

Two details worth keeping:

* **A bare printable key is refused.** Binding `l` to "lights off" takes the letter L away from every
  text field on the machine, and undoing it means finding this module. Same class of harm as the Slow
  Keys incident. Dedicated media and launch keys are allowed alone, because doing nothing else is the
  entire reason a keyboard has them.
* **The command is stored as an absolute path.** gnome-settings-daemon runs it with the session's
  environment, and `~/.local/bin` is on the *shell's* PATH via a profile script a D-Bus-activated
  service never sourced. A bare `orbitctl` would silently do nothing on the key press, which is
  indistinguishable from the shortcut not being registered at all.

The key is typed, not captured, and that is not laziness: a browser cannot see `<Super>` — the
compositor takes it first — so a capture box would silently refuse the modifier most of these want.

Conflict scanning covers the shared custom-keybindings list only, and says so. That is the one place a
duplicate is *certainly* broken, because gnome-settings-daemon matches one of two identical entries with
no way to tell which. GNOME's own fixed bindings live across a dozen schemas, and reporting some while
silently missing others would be worse than stating the limit.

**One thing nobody has done yet: pressed one of these keys.** Everything up to the GSettings write is
verified and the stored command line was run by hand, but whether gnome-settings-daemon actually fires
it needs a person at the keyboard.

413 daemon tests pass.

### Same tab, and the mechanism that was already there

`watch.rs` had said for weeks that same-tab *"means tracking that tab and replacing it, which is a
genuinely different mechanism per browser"*, and served a new tab instead. That was true and it was
looking in the wrong place: the browser extension already holds a long poll for per-tab media commands,
and a `navigate` command down that channel is the whole feature.

The division of labour is the part worth keeping. **The daemon does not track the tab.** It queues an
intent with `tab_id: 0`; the extension — the only side that can see a tab close, via `tabs.onRemoved` —
decides whether to reuse the tab it remembers or open one. A daemon-side tab id would go stale the
moment somebody closed the tab, and would then navigate whatever tab inherited the number.

When the extension is not reporting there is nothing to queue to, so `xdg-open` runs and the reply says
a new tab was opened. A queued `navigate` that nothing is polling for is not a reused tab; it is
silence. So `same_tab` in every reply is now **what happened**, not the request echoed back — on D-Bus,
on the phone protocol (`sameTabHonoured`, which used to be a hardcoded `false`), and in `orbitctl watch`,
whose status line now reads `available via the firefox extension` or `a new tab will be opened — the
Orbit browser extension is not reporting`.

Verified by standing in for the extension over the loopback API:

```
report zero media tabs        → {"ok":true,"tabs":0}
orbitctl watch                → same tab : available via the firefox extension
hold the long poll open, then WatchPlay("dQw4w9WgXcQ", true):
  → {"ok":true,"same_tab":true,"url":"https://www.youtube.com/watch?v=dQw4w9WgXcQ"}
  → {"action":"navigate","tab_id":0,"text":"https://www.youtube.com/watch?v=dQw4w9WgXcQ",...}
```

`xdg-open` did not run, which is the point.

The command queue gained a `text: Option<String>` — an `Option` so the field is *absent* from every
other command's JSON rather than every pause carrying `text: ""`.

**The extension re-validates the URL** (https, and youtube.com / youtu.be / m.youtube.com only). Not
distrust of the daemon, which already builds the URL from a validated video id and runs it past
`safe_to_open`: it keeps the extension's authority as narrow as its README claims. The honest new claim
is "report media, collect media commands, and navigate my own tab to a YouTube watch page" — not
"navigate anywhere the loopback socket says".

**Not verified: the extension actually navigating.** Release Firefox refuses unsigned extensions, so it
loads as a temporary add-on that has to be re-loaded by hand every run, and it was not loaded. The
daemon half is verified end to end; the browser half is `tabs.update` / `tabs.create` behind an
`onRemoved` listener and a URL check, and needs somebody to load the add-on and press play.

---

## 2026-08-29 — a card that jumped away, a volume bar that was never drawn, and a red that was pink

### Pausing what you were listening to handed the card to something else

*"if multiple player were played, but they are paused, and then if i play another and then pauses it, the
player auto switches to some other player. but it should stay with the recently paused media or the one i
tap on."*

`DeskPlayers.pick` ended its fallback chain at `list.firstOrNull { it.status == "Paused" }`. That reads
like "the paused one" and is fine with one paused source. With three, the laptop's order among *equally*
paused players is whatever MPRIS enumeration produced — stable, and unrelated to what you last touched.
So the instant a playing source paused it stopped outranking the others, and the card fell through to
whichever paused player happened to be first in the list.

The chain is now four rungs, and each is load-bearing:

1. **the tap** — an explicit choice outranks even something else starting to play;
2. **anything playing** — sound coming out of the laptop is what the card should point at;
3. **whatever played last, if it is still *paused* and still listed** — the new rung;
4. **the first paused source** — a cold start, where nothing has played yet.

Rung 3 is a tiebreak, not a pin: a source that starts playing still wins, and a tap wins over both. The
memory (`DeskPlayers.lastPlaying`) is deliberately **not cleared when the player pauses** — being paused
is exactly when it matters. `noteWhatIsPlaying` leaves it alone when nothing in the new list is playing,
and a test asserts that, because clearing it there would undo the whole fix one packet after it worked.

`OrbitDeskMedia` — the notification-shade remote — applies the same rungs to the same packets, because
the two showing the same track is the property that makes them one feature rather than two. It *reads*
`DeskPlayers.lastPlaying` rather than tracking its own copy, and which handler sees a packet first does
not matter: if the shade runs first the value is one packet old, and one packet old is still the source
that was playing.

Eleven JVM tests, including the contrast case — with no memory the pick really does return Firefox — and
that a **Stopped** source is never resurrected by the memory, since a remote for something with nothing
loaded is a surface for nothing.

### The single-player case had no volume bar at all

*"also if single player is there, there is no media player volume bar."*

`SourcePicker` opened with `if (lines.size < 2) return`, and its own header explained why: *"With one
source the big card is the choice, so the list collapses away entirely and nothing is lost."*

That was true when a row offered only **selection**. It stopped being true when the row also started
carrying the source's own volume — because a volume is not a choice between alternatives, it is the only
place that level can be reached. Collapsing the list took the control away with it, and one player is the
common case, so the bar was missing almost always.

At one source the chooser is now gone and the bar stays: no heading, no tap target, no selection outline.
Still conditional on the source actually reporting a level — an absent one means the player has no volume
of its own, and a bar would invent one, which is the rule the multi-source rows already followed.

### The red swatch was pink, and the colour order was innocent

*"the led strip color selected from the phone doesnt reflect truly, the red color from the palette
appeared to be pink. the grb is not configured well."*

The colour order was not the problem. Three things were checked before anything was changed:

* `firmware/orbitnode/ORBITNODE_v0.1/config.h:77` already records `LED_COLOR_ORDER GRB` with the note
  *"verified — red displays as red"* — measured against this strip;
* `Light::set_color` hands the bytes straight to `Wled::set_all` with no correction of any kind. The
  gamma and linear-light work is confined to the **screen-following** path (`ScreenGrid`), which a static
  colour never touches;
* the swatch labelled `red` in `StripScreens.kt` was `Triple(255, 32, 64)` — `#FF2040`.

`#FF2040` is pink. The strip was faithfully reproducing exactly what it was sent.

Why it survived review: at 44 dp against a dark background, 64 counts of blue and 32 of green are
invisible and the square reads as red. Washed across ninety-nine LEDs it is unmistakably pink. **A swatch
has to be judged at the size it will actually be seen, and that size is a wall.** Now `(255, 0, 0)`.

Worth noting the neighbour: `magenta` is `(255, 0, 160)`, which is a rose rather than a magenta. Left
alone, because unlike red it is plausibly a deliberate choice — flagged for the user rather than changed.

### Letterboxed video left the top and bottom LEDs dark

*"the strip screen, left and right edges are fine, but top and bottom - if there is black there, but the
video is playing, then the strip should pick the colors, right? … for this issue, i had set in my hyperhdr
to consider the top and bottom edge as thick, and thin on side edges."*

**The premise turned out to be worth checking, and it changed the fix.** Orbit already uses the user's own
HyperHDR band depths — `HORIZ_EDGE_DEPTH_PCT = 15`, `VERT_EDGE_DEPTH_PCT = 5`, read out of
`~/.config/HyperHDR/db/hyperhdr.db` (`ledConfig.classic.hdepth: 15, vdepth: 5`). So the thick-top/thin-side
asymmetry was not missing; it was already there. And the same database says:

```
blackborderdetector: { "enable": false, "mode": "default", "threshold": 5, ... }
```

HyperHDR's black-border detector was **off**. So HyperHDR had this blind spot too — the thick top band
reduced it rather than curing it, which is presumably why it was set thick in the first place.

The arithmetic says why 15% is not enough. The capture is a 96×54 grid. A 2.35:1 film in a 16:9 window
puts a bar of about 12% of the height top and bottom — 6 to 7 of the 54 rows. The top band is 15% deep,
which is 8 rows. So **roughly four fifths of what the top LEDs averaged was letterbox**, while the side
LEDs' 5% band never leaves the picture and stayed correct. Exactly the reported asymmetry, and no depth
number fixes it without also changing what a full-screen picture looks like.

So the fix is HyperHDR's *other* feature, ported: detect the bars and exclude them, then let the existing
band depths measure from the **picture** edge. `BlackBorderDetector::process` (the `default` mode, which is
the mode the user's database selects) is ~40 lines and its shape is preserved deliberately — scan inward
from each edge up to 33%, probing **three** points per step rather than one, because a single probe down
the centre is fooled by any dark object in the middle of the frame.

Cropping rather than deepening the band is the right shape for three reasons: it adapts to 2.35:1, 21:9,
4:3 pillarboxing and full-screen with no number to tune; it leaves a full-screen picture — which is not
broken — completely unchanged; and everything downstream (`led_region`, the splits, the linear-light
averaging) receives a smaller grid and keeps its existing, tested geometry.

Three details that are the difference between working and looking like it works:

* **`unknown` never uncrops.** A fade to black, a dark scene, an unlit desktop all read as "every probe
  was black". Treating that as "the bars are gone" would uncrop mid-film and re-crop a second later,
  every time the picture went dark. The tracker ignores such frames entirely — the cheap way to buy what
  HyperHDR's `unknownFrameCnt` buys.
* **The hold is a duration, not a frame count.** HyperHDR's `borderFrameCnt` default of 50 is under a
  second at its 60 fps. This capture runs at 4.6 fps against an idle desktop and ~30 while something
  animates, so 50 frames would be anywhere from 1.7 to 11 seconds — a control whose behaviour depends on
  how busy the screen is. 1200 ms instead.
* **One cell of slack comes off every border.** HyperHDR calls it `blurRemoveCnt`; the reason is stronger
  here, because 1920×1080 is scaled to 96×54 with `bilinear2`, so the boundary row between bar and
  picture is a *blend* of the two. Sampling it drags a dark smear into the average — the very washed-out
  look this exists to remove.

Two independent guards stop a dark scene collapsing the sampled region: the detector scans at most 33% in
from each edge, and `ScreenGrid::cropped` separately refuses to leave less than a third of either
dimension — which is what holds if a stale border survives a resolution change.

Fourteen tests. The headline one measures the bug and the fix in the same function: a top LED reads under
60 before cropping and matches the full-screen reference after, while a side LED is identical in both.
That comparison is against a full-screen frame of the same colour rather than against the fill value,
because `region_color` averages in linear light and re-applies gamma, so a uniform `[200,50,20]` patch
correctly comes out `[177,22,6]` — **the first version of that test asserted the fill and failed, and the
test was wrong, not the code.**

A border change is logged at info, on change only, because this is the one part of screen following that
cannot be checked by eye: a wall that looks right and a wall that is right for the wrong reason are
indistinguishable. Playing a letterboxed video should produce exactly one line.

427 daemon tests pass.

### Strip calibration, and the anti-flicker deadband

Taken from HyperHDR's `color.channelAdjustment` and its `antiFlickeringFilter`, after a survey of what
else was worth lifting. Two findings shaped the scope, both from reading the user's own
`~/.config/HyperHDR/db/hyperhdr.db` rather than HyperHDR's source:

* **every one of these knobs is at identity in their database** (`red: [255,0,0]`, `saturationGain: 1`,
  `temperatureSetting: "disabled"`). So nothing here reproduces a setting they had — it is a capability
  they had and never used. Which makes the *defaults* the most important part: switching to this code must
  change nothing at all. A test asserts exact identity across ten colours, and `is_identity()` is a real
  check rather than a comment, because screen following runs this 99 times a frame at up to 30 fps and the
  overwhelmingly common case is that nobody has configured anything.
* **`antiFlickeringFilter` is enabled in their database**, and it applies here for the reason HyperHDR
  itself gives: it disables the filter for drivers with deeper than 8-bit output because they "do not need
  it", and Orbit's wire is 8 bits per channel over realtime UDP.

**Two things surveyed and closed rather than built**, which is the more useful half of the exercise:

* `imageToLedMappingType: "advanced"` is nothing. `ImageToLedManager::mappingTypeToInt` only distinguishes
  `unicolor_mean` (one colour for the whole strip) from everything else, and "everything else" is the
  per-LED region average Orbit already does. The same near-no-op that `mappingTypeToInt` turned out to be
  during the #23 colour-richness work.
* `powerLimit` is only a *warning* in HyperHDR that the device's own limiter is switched on. The Orbit Node
  firmware already runs FastLED's limiter at 4500 mA (`config.h:88`), matching the WLED install it
  replaced. Worth recording the tradeoff it implies: a full-white frame really does come out dimmer than
  requested, deliberately, because a brownout does not just dim the strip — it resets the C3 holding the
  Wi-Fi link.
* `y_limit: 0.03` is **inert in their setup**. `InfiniteHybridRgbInterpolator.cpp:245` sets the luminance
  slew limit to 0, and `HybridRgbInterpolator` is the interpolator type their config selects. So it is a
  possible future improvement, not something they were getting from HyperHDR and losing here.

The stage order is the design, and it is documented in the module rather than implied:
saturation → luminance → white point → per-channel white/black level → darkness floor. Gamma is
deliberately **absent**: it is already applied upstream in `ScreenGrid::mean`, in linear light, and doing
it again here would double it.

Three decisions worth keeping:

* **A colour temperature is normalised.** `custom` divides by its largest channel, so `[255,255,255]` and
  `[128,128,128]` mean the same white point. Otherwise "temperature" is a brightness control wearing a
  disguise, and brightness is the field above it.
* **Hue is never touched.** Saturation and value are scaled in HSV and the hue is passed through: a bias
  light whose hue has drifted from the screen is worse than one that is merely too pale, and hue is the
  thing the eye actually checks against the picture.
* **The deadband is per-pixel, not per-channel.** Committing one channel while holding another shifts the
  hue of a pixel that was only meant to get slightly brighter — a worse artefact than the shimmer it is
  there to remove.

It all lands in `Wled::send_frame`, which is the single funnel every realtime frame passes through
whatever produced it — static colour, both music modes, screen following. Doing it at each producer would
be four copies of one stage and four chances for one to drift. Note what is *not* affected: `clear()`
sends no frame at all, and the suspend handler turns the strip off over HTTP, so a darkness floor cannot
keep the strip lit when something has actually asked for off — it only lifts genuinely dark content.

`POST /light/calibration` **merges** into what is stored rather than replacing it, so a slider does not
have to know or resend the other eight settings — a page that POSTed the whole object would silently
revert anything changed from `orbitctl` or the phone since it loaded. Verified live: every guard refuses
(`white_r=300`, `saturation=9`, `temperature=lukewarm`, `floor=2`, `anti_flicker=maybe`), three separate
single-knob writes accumulated without disturbing each other, the file persisted, and
`/light/calibration/reset` returned exact identity.

Editable in Barycentre — the tenth section. Seventeen tests. 444 daemon tests pass.

### The laptop as the phone's audio device, finally visible

`docs/BACKLOG.md` §0b had untangled three features filed under one name, and only one of them works.
This is that one — and the whole job was Orbit *knowing about it*, because the audio path had been
finished and verified back in August with configuration rather than code: a WirePlumber drop-in adding the
`hfp_hf`/`hsp_hs` roles and mSBC that WirePlumber does not enable by default. There was no status, no
control, and no mention of it anywhere in any UI.

Deliberately **not** the route-switching control (speaker / earpiece / laptop) that was built and removed
on 2026-08-21 — *"doesn't work well… the native phone control are fine."* Different mechanism. And
deliberately not app-level call capture, which Android forbids outright. What makes hands-free work where
those fail is that the routing is the **phone's own**, not an app's.

**The one interesting decision was how to identify "the phone".** Not by name, not by a stored address:
by the profile it advertises. A paired device offering `Handsfree Audio Gateway` (`0000111f`) is a phone;
a headset offers the hands-free *unit* UUID (`0000111e`) instead. Matching the wrong one of that pair
finds every headset and never the phone, so it is worth a test of its own. Measured against this laptop's
four paired devices:

```
de:ad:be:ef:00:01  Rohit Kumar's A03    Handsfree Audio Gateway → 1
de:ad:be:ef:00:00  ACwO DwOTS 111                               → 0
de:ad:be:ef:00:02  Epic S1                                      → 0
```

Exact rather than heuristic, and it survives the phone being renamed or replaced. `ORBIT_PHONE_BT` pins
an address for the case that stops being true — two phones paired at once — and a *connected* gateway
beats a merely paired one, so the answer is the phone actually in use.

**The status distinguishes four different falses, because each needs a different action:** this laptop's
Bluetooth is off; nothing is paired as a gateway (and Orbit does not pair, because pairing needs a
confirmation on both screens); paired but not connected; or — the subtle one — connected with the audio
card sitting in its `off` profile. That last case reads as `Connected: true` over BlueZ and carries no
sound whatsoever, so it gets its own sentence pointing at the WirePlumber drop-in.

Verified against the real phone rather than inferred:

```
before          paired, not connected
connect         "Rohit Kumar's A03 connected" — 9.4 s
after           connected, card bluez_card.F0_65_AE_BA_C7_AF, profile audio-gateway
disconnect      clean; a second disconnect → "was already disconnected"
```

Two things that measurement changed. The profile is **`audio-gateway`**, not the `handsfree_head_unit`
my comment had guessed — that is what the field reads when the laptop is the *unit* rather than the
receiver, a different arrangement. And the 20 s D-Bus timeout now has a number behind it instead of a
guess: 9.4 s for a real connect from idle, so 20 is roughly double the observed success. The popup tile
says "this can take about ten seconds" before calling, because a button that looks dead for nine seconds
reads as broken.

`Device1.Connect` rather than `ConnectProfile`, so BlueZ brings up every profile both ends agreed on —
media *and* call audio. Naming one profile would work and would quietly exclude the other.

Surfaced in four places: `GET /btaudio` plus connect/disconnect routes, `orbitctl btaudio` (alias
`handsfree`), a Barycentre section, and a quick-settings tile. 8 tests; 452 daemon tests pass. The tile
needs a logout — `BUILD_STAMP = '2026-08-29T23:05-btaudio'`.

### A notification that does not blank the wall, and a fourth music mode

**#42 — the ripple.** The notification flash set all 99 LEDs to one colour, which is right when nothing
else is using the strip and destructive when the strip is a bias light: the picture you were watching
disappears for half a second to tell you a message arrived. Now, *while something is streaming*, it is a
ripple along the top edge — two fronts leaving centre 45 and travelling to 30 and 60. `Light::flash`
still washes the whole strip when nothing is streaming, and that remains correct.

Distance is measured as `|i - centre|`, so one expression drives both directions and they cannot drift
out of symmetry — a test asserts the mirrored pixels are byte-identical at four phases. The envelope
fades to nothing as the phase reaches 1, so the ripple *ends*; cut off mid-brightness it would read as a
dropped frame.

It needed something that did not exist: a flash **phase**. `Light` now stores the start as well as the
end, and the phase comes from elapsed time rather than a frame counter — the screen source runs 4.6 fps
against an idle desktop and about 30 while something animates, so counting frames would make the ripple
travel at a speed set by what happened to be on screen. Applied in the screen engine and in both music
modes, which meant exposing `halves_frame`/`edge_vu_frame` so the audio loop can build a frame, ripple
it, and send pixels — only in the flash branch, so the common case still takes the cheaper path.

**#43 — frequency-positioned brightness**, as a fourth mode (`music-spectrum`, "Music — by frequency").
The request: *"right now entire half shows same color, but instead we can do something like that we will
lit entire strip but not with high brightness, the brightness will be on focused area based on the hertz,
that determines the position."*

The three bands already **are** the RGB triple this module passes around — low in red, mid in green, high
in blue — so the spectral centroid is `(mid*0.5 + high) / total` and needs no new capture work. The whole
strip sits at an 18% floor in its channel's band colour, and a gaussian bump rides that centroid: bass
lights the 32 bottom pixels, mids the two side edges, treble the 31 along the top. The whole strip
participates, which is what "lit entire strip but not with high brightness" asks for.

Three decisions worth keeping:

* **Silence returns no centroid at all**, not 0.5. Defaulting to the middle would park a bright spot at
  mid-height through every quiet passage, which reads as the mode being stuck.
* **Heights come from the layout's own edge iterators**, never an index range: the two vertical edges run
  in *opposite* index directions and a range would silently invert one of them — the trap `led_region`
  documents at length. A test walks both edges and asserts each climbs.
* **The stereo split is reused, not re-derived.** `Layout::left_side` is the authority. That split was
  once wrong by 8 pixels and was visible the moment anything was panned; two modes computing it
  separately is how that comes back.

`Mode::Spectrum`'s persisted byte is appended as 3 rather than inserted, because renumbering the existing
modes would silently change what a saved preference means.

15 tests between the two. 466 daemon tests pass. Both need eyes — and #43 needs audio playing — which is
the honest state of anything whose whole output is how a wall looks.

### Wake word, on the laptop, with the media problem measured rather than assumed

The request was a wake word — *"that thing is the actual thing that makes it reliable, right?"* — and it
is buildable, just not where it was first asked for. `docs/PROJECT_PLAN.md` §9a.1 judged FFT plus
wake-word detection together to be beyond the ESP32-C3's single 160 MHz core, and pre-authorised exactly
this retreat: *"move the wake word to the laptop and have the node stream on a transient/threshold
trigger instead."*

So the split is: the node contributes the one thing genuinely free there — it already computes an
envelope and a noise gate every frame (`firmware/.../audio.h`, `floor = agcPeak / 12 + 4`), so "sound
rose above the room's floor" costs nothing new — and everything needing a model happens on the laptop.

`tools/orbit-wake.py`, a resident sidecar in the same shape as `orbit-transcribe.py`: raw 16 kHz mono
PCM in on stdin, one JSON line out per event, runnable by hand when something looks wrong.
`onnxruntime 1.26.0` was already installed, so the only new dependency is openWakeWord itself.

**The media requirement, and where it actually stands.** Asked for directly: *"can we also ignore the
sounds of phone playing or laptop playing media … but yes even if they are playiung, my own voice
shoul dbe audible to it."*

A level gate cannot do this — it knows loud from quiet, so a film holds the gate open permanently. What
makes it possible is that openWakeWord ships **Silero VAD** and takes it as a constructor threshold, so
the wake-word models are only consulted on frames that contain *speech*: music raises the level and not
the VAD, a voice over music raises both. Measured, with espeak-ng's formant synthesis — which the
project's own notes record as *harder* than a real voice, so these are floors rather than ceilings:

```
"hey jarvis", clean                          → FIRES, score 0.7314
6 s of chord + sweep (music proxy)           → silent
"turn off the desk light please"             → silent          (correct rejection)
"hey jarvis" over music at half voice level  → FIRES, 0.8344 / 0.8585
"hey jarvis" over music AT voice level       → SILENT          ← the honest limit
```

So it works up to roughly equal loudness and fails at it. That boundary is where acoustic echo
cancellation would earn its place, and it is genuinely available in principle — the laptop knows exactly
what it is playing — but the mic is in the room across a network, so the reference has to be
time-aligned first. Recorded as the next thing to do if the limit is ever hit in practice, not promised
as included.

**Three decisions worth keeping:**

* **The threshold is 0.6, not openWakeWord's suggested 0.5.** A false wake costs a Whisper run and,
  with escalation wired up, a model call. A missed wake costs saying two words again.
* **A 2 s refractory after each detection.** One spoken wake word otherwise produces a burst across
  consecutive overlapping frames, and each one would start a capture.
* **One detection reported, not every model over threshold.** With several wake words loaded, two firing
  on one utterance is still one wake, and the daemon must not start two captures.

**"Hey Orbit" is not available prebuilt.** The shipped models are `alexa`, `hey_jarvis`, `hey_marvin`,
`hey_mycroft`, `timer`, `weather`. A custom word needs a training run through openWakeWord's `train.py`
on synthetic TTS data, so the plumbing is built against a prebuilt word and the custom model is a
swap-in later — the sidecar already accepts an absolute path for exactly that, so it will need no code
change.

**The user's tiering instinct has a free win in it** and it is worth recording before it is built:
`intent.rs` already refuses below 0.99 confidence for hardware intents, so **the escalation trigger
already exists**. No complexity classifier is needed — the fast path answers "turn off the light" in
~2 s, and its own refusal is the signal to escalate. The 15–25 s is then only ever paid on queries that
genuinely need it.

---

## 2026-08-30 — the wake word, wired up, and a green light that was lying

### The daemon side of the wake word

`voice/wake.rs` plus `tools/orbit-wake.py`, with `orbitctl wake on | off | mute | unmute | words …`.

**The pump lives in Rust, and that is the design rather than an implementation detail.** Capture is
`pw-record`, detection is the sidecar, and the daemon copies bytes between them instead of letting a
shell pipe do it. Three things fall out of that:

* **The hard mute is a mechanism, not a promise.** Muting stops the pump *and* kills `pw-record`, so no
  audio is read at all. A switch that merely discarded frames would be a claim — and this is a
  microphone in a room. It was asked for as the condition of accepting an always-listening posture, so
  it had better be real.
* **The source is swappable.** When the node streams PCM, only the producer half changes; the detector,
  the debounce and everything downstream are untouched.
* **A dead sidecar is noticed.** A shell pipe would carry on with a producer writing into nothing.

`enabled` and `muted` are separate on purpose: the first is a preference set once, the second is "not
right now". Conflating them would mean un-muting silently forgot whether wake listening had ever been
wanted.

### The listening glow

Asked for as *"a reaction for the wake word for the moments its listening, like the lights glowing in
animation"*. A breathing blue-white pulse on the top edge, composited into the ambient frame for exactly
the reason the notification ripple is: on this backend the last frame sent wins, so anything issued as
its own command is overwritten inside 50 ms.

Same 30–60 span as the ripple, deliberately — one region becomes "the strip talking to you", so a glance
at the top edge answers both *did something arrive* and *is it listening* without learning two places.
When both are live the **ripple is composited last and wins**: a message arriving is news, "still
listening" is not. A test asserts that ordering.

The breath is a raised sine that never reaches zero — 0.35 at the trough — because a glow that goes fully
dark mid-cycle reads as a flicker or a dropped frame rather than as attention. A test walks 24 steps of
the cycle and asserts the centre never goes dark.

It is deliberately **not** gated on the `notify_flash` preference. Somebody who turned notification
flashes off has not thereby asked for the indicator that a room microphone is open to be hidden.

### TTS was already there

`VoiceEngine::say` has used `espeak-ng` all along, gated on `speak`. So the wake path replies by calling
the same `listen` the push-to-talk path calls — no second reply route. Two code paths answering the same
words differently is precisely the drift this project keeps recording, so `woken()` does the glow and
delegates everything else.

### The green light that was lying

The first end-to-end test found nothing, and the cause was not the code: **the system microphone is
muted** (`Mute: yes`, input volume 5%), so `pw-record` runs happily and delivers peak 0, rms 0 for ever.
The code correctly did nothing. The *status* said `listening`.

That is the same failure this codebase has already paid for twice — the byte counter that could not see a
stalled pipeline, and `AudioLevel` existing because "bytes flowing with every frame silent" is the normal
symptom of an opted-out app. So the pump now counts consecutive all-zero bytes and after 3 seconds
reports:

```
the microphone is delivering digital silence, so nothing can ever be heard. It is probably
muted: check `pactl get-source-mute @DEFAULT_SOURCE@` and its input volume.
```

**Exactly zero, not "below a threshold"** — the same distinction `AudioLevel::SILENT` makes, and for the
same reason: a muted source produces bit-exact zeros, while a quiet room produces a noise floor of a few
counts. A threshold would report a working microphone in a silent room as broken. Checked on the bytes
rather than by asking PipeWire, so the node's stream inherits the guard for free.

Logged once per session rather than per chunk — that branch is reached twelve times a second.

**Left as found:** the microphone is still muted, and wake listening is back off. Verifying the acoustic
path needs the microphone, and quietly unmuting somebody's microphone is not a liberty worth taking for a
test. `pactl set-source-mute @DEFAULT_SOURCE@ 0` then `orbitctl wake on` is the whole test.

478 daemon tests pass.

### The microphone had never worked, and two bugs were hiding each other

Flashed the node three times to get here. The headline: **the INMP441 has never delivered a single
sample in this firmware's life**, and the reason was three lines in `pollAudio`.

`readBytes` was asked for a whole 256-sample frame — 1024 bytes, 16 ms of audio at 16 kHz — against the
2 ms timeout the file sets to protect the render loop. The Arduino I2S wrapper **discards a short read
while still consuming the bytes it dequeued from DMA** (`ESP_I2S.cpp`: `I2S_ERROR_CHECK_RETURN(…, 0)`,
and `*bytes_read = 0` on error). This loop drives 99 LEDs and runs far faster than 16 ms, so every
single read found a partial buffer, returned zero, and threw those samples away. Forever.

Measured before the fix, in a room with somebody talking in it: `level: 0`, `dropped_samples: 0`,
`sent_bytes: 0`. After — 32-sample reads (2 ms, which the 2 ms timeout can actually satisfy), up to
eight per pass, envelopes accumulating across reads instead of demanding one big one: **`level: 152`**.

**This was invisible because the music modes never used it.** `audio.h`'s own header describes "source
mode — the laptop captures its own output, computes the FFT, and sends" the bands. So sound-reactive
lighting has always been driven by the laptop's audio over the wire; the node's own microphone was
dead code with a status field saying `mic: true`, which is what `i2sMic.begin()` returning success
means and nothing more.

### The optimiser deleted the ring buffer

Before any of that, a 16 KB capture ring was declared, written in `pollAudio` and read in the TCP
sender — and **was not in the binary at all**. Verified twice, because the first result was too strange
to believe: `nm` showed no symbol named `micRing` and none larger than 3,880 bytes, and **doubling
`MIC_RING_SAMPLES` changed the reported RAM figure by exactly zero**. Everything around it survived —
`micHead`, `micTail`, `micStreaming`, `pollMicStream`, `handleOrbitMic` — so the build looked completely
healthy while the one thing carrying the audio did not exist.

`__attribute__((used))` fixed it: RAM went 49,692 → 66,076, exactly +16,384, and `_ZL7micRing` appeared
at `0x4000`. That is the worst shape a bug can take on a device that is awkward to flash — it compiles,
links, uploads, and does nothing.

### `availableForWrite()` cannot be trusted here either

The sender gated its write on `micClient.availableForWrite()`, and nothing was ever sent: `sent_bytes:
0` while `dropped_samples` climbed past 215,000 with the microphone plainly working. Same class of stub
as the I2S wrapper's `available()`, which returns a constant unconditionally. Removed the gate, attempt
a bounded write, believe the return value — **and 896 bytes arrived end to end into a plain `nc`
listener.**

### Where this actually stands

Working and verified on hardware: the microphone captures (`level` tracks the room), the ring fills, the
control route starts and stops streaming, the node connects back to whoever asked, the daemon's listener
accepts it, and audio crosses the network.

**Not yet working: the stream stops after the first chunk.** `tcp_connected` goes false with
`sent_bytes` stuck at 896 — so `write` returns 0 on subsequent passes and the four-second stall timeout
closes the socket. Next thing to try is `micClient.flush()` after a write and treating a 0 return as
backpressure rather than as a stall, since the stall detector currently cannot tell "the peer is slow"
from "the socket is half-open".

Three OTA flashes, all first-attempt successes with the pixel stream stopped first, per the documented
lottery. 480 daemon tests pass. Strip returned to `screen`, wake listening off, node not streaming.

### The microphone stream, finished — UDP, and two leaks

TCP was abandoned. `WiFiClient::write` returned 0 on every pass after the first, so exactly 896 bytes
ever crossed before the stall timeout closed the socket, and `availableForWrite()` could not be trusted
to explain why. The original reason for choosing TCP was `docs/GOTCHAS.md`'s 16.7% packet loss — which
turned out to be measured against `192.168.1.105`, **not the strip**. The strip is `.112` and measures
0% loss with the pixel stream running.

UDP with a 4-byte big-endian sequence number, 512 samples (32 ms) per datagram, 1028 bytes on the wire.
The tradeoff is stated rather than hidden: a lost datagram is a 32 ms hole, which openWakeWord absorbs,
where a dead socket is total failure. Result on the first flash: **60 datagrams, 1.9 s of audio, zero
gaps, sequence contiguous** — and later **8.6 MB sent with `dropped_samples: 0`**, so the sender keeps
up comfortably.

**Two bugs found by measurement, both of which made the system look broken in misleading ways.**

*The gap counter was lying.* It counted any sequence mismatch, and reported ~5% loss on a link that was
mostly delivering datagrams **out of order** — `expected=10126 got=10125` is the previous datagram
arriving late, with no audio missing at all. Loss (`seq > expected`) and reordering (`seq < expected`)
are now counted separately, the expectation only ever advances forwards so one late datagram cannot make
every subsequent one look lost, and it is reported as a ratio because 20 lost of 40 matters and 20 of
40,000 does not.

*The receiver task leaked its socket.* `node_stream` spawned a task owning the `UdpSocket` and nothing
cancelled it. When a session ended the task lived on **holding port 1800**, so every retry failed with
`Address already in use` and the listener never recovered — while the node cheerfully reported
`sent_bytes: 748384, dropped_samples: 0`, streaming into a port nothing was reading. Diagnosed by binding
1800 and 1801 side by side and watching 1800 refuse.

A manual `abort()` at the end of the function was not enough, because `run_once` has several
`return Err(...)` paths and none of them reach it. Both spawned tasks are now held in an `AbortOnDrop`
guard, so every exit path releases them.

Also: `tell_node` retries three times. `docs/GOTCHAS.md` records that the C3 "cannot assemble a response
while keeping up" with the pixel stream and that roughly one request in three stalls; observed exactly
that, with `/api/status` answering from a shell while this call failed. `Light::wled_reachable_with_retries`
already exists for the same reason and takes the same approach.

**State now: the chain is complete and stable.** Node captures (`level` tracks the room), streams over
UDP with no drops, the daemon binds cleanly, strips headers, counts loss honestly and feeds the detector,
and `state: listening` holds without dropping out. The one thing never verified is a **real human voice**
— espeak's formant synthesis scored only 0.73 clean, and through speakers across a room it does not fire
at all, which is a fact about the test signal rather than about the pipeline.

480 daemon tests pass. Four OTA flashes this session, all first-attempt with the pixel stream stopped
first.

### Voice commands for the relays — and three bugs the first attempt hid

Asked for: *"can you add and test comamdns for relay night light as that is an bette rindicator for me."*
Reasonable — a relay clicking is unambiguous feedback in a way a strip colour is not. There were **no
relay intents at all** before this; the existing `lights.*` intents are about the LED strip.

Four added — night light and main light, on and off — all `Risk::Hardware`, all **absolute**
(`SetRelay`, never `ToggleRelay`). A voice command is issued blind: the speaker cannot see the relay's
state and the ESP reports none, so "night light on" said twice must leave it on. Verified against the
real relay: on, off, and off again all acted, with the second "off" leaving it off.

Getting there took three fixes, and each was invisible until something measured it.

**1. `distance("light", "night") == 1`.** The fuzzy budget for a five-letter anchor is 1, so the word
"light" satisfied the "night" anchor — and *every* "…light on" phrase matched `relay.night.on` at a full
1.0. The existing `best_light_does_not_become_desk_light` test caught it immediately: a known
mis-transcription would have fired a mains relay. Anchors one edit apart are unavoidable in English, so
the rule is now that **a token exactly matching an anchor in one group cannot fuzzy-match a different
group of the same intent**. "light" is spoken for by the `light`/`lamp` group, so it can no longer stand
in for `night`.

**2. A tie was refusing the more specific reading.** "turn off the night light" scores 1.0 for
`relay.night.off` (three groups) and 1.0 for `lights.off` (two groups) — equal, and a tie is a refusal.
The matcher now carries `hit` alongside the score as a specificity measure and breaks a score tie on it:
the reading that accounts for more of the sentence wins. Equal score *and* equal specificity still
refuses, which is the case where choosing really would be a coin flip.

**3. The capture guard was checked after `try_recv`, not before.** Two wake words 2.2 s apart both
started captures; the second overwrote the first's parked request, and the first's timeout handler then
cleared *whatever was parked* — taking the second with it. Both failed with "the audio stream did not
deliver a full capture in time". Now the guard is checked first, and a timing-out request only clears its
own parked entry, matched by id.

**And the deadlock before that, worth recording together.** `woken()` was awaited inside the pump loop.
That was correct while it opened its own recorder; the moment it started taking audio *from* the pump it
deadlocked — the handler waiting for audio the pump would deliver, the pump waiting for the handler to
return. The symptom was `wake word accepted` followed by complete silence, no outcome logged at all,
because every early-return path built a `Result_` and handed it to a caller that discarded it. Outcomes
are now logged unconditionally, and the handler is spawned.

487 daemon tests pass, 20 of them on intent matching.

**Measured, on a real voice:** wake scores 0.66, 0.85, 0.91, 0.96, **0.97, 0.99** — far above the 0.6
threshold and far above espeak's 0.73, exactly as predicted. The wake word is not the weak link.

### Voice, made reliable — three tiers, and the bugs that were making it random

The user's verdict on the first working version was *"i find this system to be unreliable"*, with an
instruction: read how other projects do it. That was the right call, and the references
(`wyoming-faster-whisper`, Rhasspy's approach) supplied the architecture — but **the three bugs that
were actually causing the unreliability were mine, and only surfaced once natural sentences were being
tested.**

**The pipeline is now three tiers, cheapest first.** Exact phrases hit a Vosk phrase grammar (~100 ms).
Familiar wordings hit the anchor matcher (~50 ms). Anything else escalates to a local 3B model (~2 s).
The escalation point needed no new signal: `intent.rs` already refused when it was not confident, and
that refusal *is* "try harder".

Taken from the references directly: the Vosk phrase grammar with its `[unk]` token, so out-of-vocabulary
audio can be represented as "none of these" rather than forced to a best guess; `initial_prompt` biasing
and `beam_size=5` for the Whisper fallback, whose own note calls biasing *"the cheapest accuracy win
available"*; and GBNF-constrained output from the local model, so malformed answers are unrepresentable.
Without the grammar it produced `relay.main.off (none)` and `lights.colour(0)` — plausible text no
parser should have to guess at.

#### The three bugs

**`distance("can", "fan") == 1`.** The fuzzy budget for a three-letter anchor was one edit, so *"**can**
you turn on the lights"* matched `fan.speed` at a full 100%, and *"**too** dark"* supplied the number 2
through the `weak_number` homophone table. A polite request to switch a light on was one step from
spinning up the fan — and because it *matched*, it never escalated to the model either. Short anchors are
now exact-match, with genuine measured confusions like `fun`→`fan` listed explicitly in the anchor array
instead. That is strictly better than a distance budget: it keeps the rescue and drops the collateral.

**`distance("please", "release") == 2`**, inside the budget for a seven-letter target. So *"kill the
ceiling light **please**"* matched `lights.off` at 100% and released the LED strip. Dropped that anchor —
nobody says "release the lights" — and added a filler-word filter, because natural sentences are mostly
made of words like "please", "would", "could", which can only ever hurt a hits-over-groups score.

**`weak_number` in prose.** Mapping "to"/"too"→2 and "for"→4 is right for a terse "fan speed to", which
is what Whisper does with "fan speed two". It is a menace in a sentence: *"it's **too** dark"* carries a
2 and *"wait **for** a moment"* carries a 4. Now consulted only for utterances of five tokens or fewer.

#### The capture bug, which was the real "sometimes it hears me, sometimes not"

Found by building `orbitctl trace` — a live view of the pipeline — and reading it, which should have been
the first thing built rather than the last. It showed:

```
recorded 1.2s   gain 18.3x   heard ""      ✗ nothing was said
recorded 5.0s   gain 30.0x   heard ""      ✗ nothing was said
```

`gain 30.0x` is the ceiling: those captures were essentially silence. The cause is that the capture
begins the instant the wake word is *detected*, while the speaker is still finishing saying it. Two
things then compounded: the noise floor was learned from the tail of "…jarvis", so it was set to the
level of a human voice and the actual command could never exceed 2.5x it; and `speech_seen` was set by
that same tail, so the natural pause before the command looked like the speaker stopping and the capture
closed after about a second. Whether it worked depended on how long the user paused — exactly the
reported symptom.

The first ~480 ms of every capture is now ignored entirely: not measured for the floor, not counted as
speech, not able to end anything. Plus a minimum of 350 ms of cumulative speech before silence may close
a capture, so a blip cannot.

#### Levelling, which had its own two rounds

The microphone faces a wall and is heard by reflection, so the signal is quiet and variable. Peak
normalisation set the gain from the single loudest sample, producing **4.1x to 17.9x for the same voice
in the same room** — and the 4.1x captures were the failures. Now: a one-pole high-pass at 90 Hz (a
wall-facing microphone hears generous rumble and DC, none of it speech), then levelling by the **95th
percentile frame RMS**, with the limiter ceiling taken from the 99.5th percentile of samples rather than
the maximum.

Both of those percentiles were arrived at by failing first. A peak-based ceiling let one 30,000-count
knock clamp the gain to 1.04x, reintroducing exactly the transient sensitivity being removed. Selecting
speech frames "within 6 dB of the loudest" then failed the other way, because the high-pass smears an
impulse into a decaying tail that raises a run of frames.

#### A model choice reversed by better evidence

`tiny` was chosen over `base` after timing both on an **espeak-synthesised** phrase where they produced
identical output and tiny was 0.6 s faster. On real room audio: tiny returned *"He is the alms"* where
base returned *"Hey Jarvis."* Small Whisper models degrade far faster as the signal worsens, and base was
not even slower on the real clip because `vad_filter` trims what it decodes. Reverted. The lesson is the
one this project keeps relearning: measure on the real signal, not a clean stand-in.

#### Everything else

`orbitctl trace` renders the whole pipeline live — wake score, capture duration and why it stopped, gain
applied, what was heard and by which engine, and what was done or why it was refused. It also surfaces
lost audio datagrams and a microphone delivering silence.

`orbitctl match "<phrase>"` is a dry run: matching is pure, so a phrase can be checked without switching
off the night light to find out.

The natural-language model is warmed at startup, because the first inference is ~17 s against ~2 s
afterwards — paid on demand it lands on the user's first real command and looks exactly like the feature
not working. Requests to it carry an id and replies echo it, after a client timeout on that cold first
inference left an unread reply in the pipe and desynchronised every answer afterwards by one.

513 daemon tests pass.

### Send-tab, without giving the extension a bigger key

`orbitctl send-tab` sends the page you are looking at to the phone. It reuses the link plugin rather
than adding a second route to the phone: a tab is a URL, and that path is built and tested.

**The design question was permissions, not plumbing.** The obvious implementation is
`tabs.query({active: true})` in the background page — which needs the `tabs` permission, and that would
take the extension from *"report media, collect media commands"* to *"read the address of every tab you
have open"*, permanently, for a feature that only ever needs the one in front of you. The browser
README's security section makes a specific claim about what this extension can do, and quietly widening
it would make that claim false.

So the **content script** reports its own `location.href` when its page has focus. A script already
running on a page needs no permission to read that page, and it only ever speaks for itself. It rides
along on the existing media report — which mattered, because `report()` returns `null` on a page with no
`<video>`, and the tab worth sending to a phone is usually an article rather than a video, so it had to
be a separate message.

Everything else follows the existing rules: the native host rebuilds the field from its allowlist rather
than forwarding it, and the daemon re-checks for `http(s)` at the last point before a URL becomes a link
on somebody's phone. Verified by standing in for the extension — a `file:///etc/passwd` "active tab" is
refused and the previous good one is kept, and the report expires on `BROWSER_TTL`, so a browser that
has stopped reporting cannot have its current tab guessed at.

**Not verified end to end**: Firefox loads this extension as a temporary add-on that must be re-loaded
by hand each run, so the browser half needs somebody to load it and press the key. The daemon half is
verified.

### The voice module grows a voice, a memory, and a conversation

The brief was *"only the foundation is laid down, there is a lot to work on"*, with four answers: build
all of it as one push, duck other audio and add a speakers toggle, pick a sensible default when
ambiguous, and keep a capped FIFO history for training.

**It talks back, through Piper.** `espeak-ng` was wired in from the start and is exactly why replies were
switched **off** by default — a formant synthesiser announcing "night light on" sounds like a fault
report, so the only way to know it had heard you was to watch a light, which is most of what made a
working system feel unreliable. Piper is local and about **seven times faster than real time** here
(0.15 s to produce 1.1 s of speech). Replies are now on by default.

**Ducking the right thing.** The reply shares the sink with the music, so lowering the *sink* — which is
what the call-duck does, correctly, for a case where the audible thing is on the phone — would quieten
the reply too. This ducks the individual sink **inputs** instead, reads them *before* playback so the
reply's own stream cannot duck itself, and restores each one to what it actually was rather than to a
remembered constant. That last rule is the lesson `plugin/call.rs` records at length.

**A speakers toggle**, as asked: answer into the room even when a headset is connected, with the default
still following the laptop's own output. Separate from ducking because they answer different questions —
"how loud" and "where".

**It answers questions.** There were fifteen things it could do and exactly one question it could
answer, which is a strange shape for something you talk to. Five more: which lights are on, what the fan
is doing, what is playing, what the strip is doing, the time. The light answer reads the ESP's
**measured** relay state, so it is right even when somebody used the wall switch — a stale comment
elsewhere in the tree still claims the ESP reports no relay state, and it does.

**Asking a question was performing it.** "is the main light on" contains *main*, *light* and *on*, so it
matched `relay.main.on` at a full 100% and **switched the light on instead of answering**. Asking after
the state of something is the one phrasing guaranteed to contain every word needed to change it. An
interrogative utterance is now matched against `query.*` intents only. The reverse is deliberately not
imposed: "battery" carries no question word and is a perfectly good way to ask.

**It keeps listening.** After a successful command the window stays open ~6 s with no wake word, up to
four turns, and gives up after 2.5 s of quiet — the giving-up is what separates a follow-up window from
simply always listening. The glow stays up throughout so the window is visible, and wake detections stay
suppressed for the whole exchange so the reply cannot re-trigger it.

**Ambiguity: a narrower default than was asked for, deliberately.** *Which* light is resolved — "the
light" means the main one, and the reply says *"say night light if you meant the other one"*, because
naming the choice is what makes guessing acceptable. *On versus off* is **not** resolved. While building
it, "kill the ceiling light" tied `relay.main.on` against `relay.main.off` and the preference cheerfully
chose **on** — a request to switch something off switching it on. Guessing the noun is a sensible
default; guessing the verb on a mains relay is not. "kill", "cut" and "douse" now mean off, which was the
real fix for that sentence.

Three existing safety tests were updated rather than the code, each with a note saying why: they encoded
"refuse when ambiguous", which is the policy that changed. The test on "the best light" now pins the
property that actually matters — a mis-transcription can only ever reach the *main* light, never the
night light and never anything numeric, and the reply names its choice.

**A capped FIFO history**, transcripts only. Every accuracy fix so far was found by reading real
utterances; without a record the next one has to be reproduced live before it can be diagnosed. 200
entries, oldest dropped on write so the file cannot grow past the cap even if the daemon is killed
between appends. **No audio** — the recording is still deleted the moment it is transcribed, and a
history file is not a reason to change that; a test asserts the entry carries no audio field.

**A Barycentre voice panel** — listen on/off, hard mute, answer out loud, duck, always-speakers, the
wake-word list (several can be loaded at once), and the recent history with what was heard, what it
resolved to and which engine produced it.

530 daemon tests pass.

---

## 2026-08-31 — the accuracy drop after streaming: a fabricated score, not a bad model

Reported after the previous day's latency work: *"the speed is improved by a lot, but the accuracy
dropped."* The obvious suspect was the trade the streaming path makes — Vosk small (40 MB) is a less
accurate model than Whisper base, and `listen_from_wake` now acts on Vosk's text whenever the anchor
matcher scores it at or above `STREAM_TRUST_SCORE = 0.9`. That suspect was wrong, or at least was not
the interesting half.

### What was actually broken

`match_intent` resolves a tie through `TIE_PREFERENCE` — "the light" plainly means the main one — and
it did so by calling `synthesise(pick, None)` and returning the result verbatim. `synthesise` hardcodes
`score: 1.0`, which is honest for the tier it was written for: the natural-language model either
identifies a command or says `none`, so there is no fuzziness to report. Reused on the tie path it
relabelled a **fuzzy two-of-three match, resolved only by preference**, as a perfect one.

Every consumer of that score then believed it. The one that matters is the streaming fast path:
0.67 became 1.00, 1.00 cleared 0.9, and a guess about *which light* fired a mains relay with no second
opinion. It had already happened, once, in the only `engine="stream"` line in the journal:

    orbitd::voice: transcribed engine="stream" heard="in you turn on the night nightly" score="1.00"

The user said "can you turn on the night light". Vosk wrote "in you turn on the night nightly".
"night" hit the night group; "nightly" reached nothing (`distance("nightly", "light") == 3` against a
budget of 1); so `relay.night.on` and `relay.main.on` both scored 0.67 on `{light, on}` with equal
specificity, the preference table chose the main light because it is first, and **the ceiling light came
on instead of the night light.** The logged `score="1.00"` is why it looked like a clean success.

The measurement that made this visible: 21 real transcripts pulled out of the journal, run through
`VoiceMatch`, every single one of which came back at score 1.0. A fuzzy matcher that reports 1.0 for
every input is not measuring anything — and `STREAM_TRUST_SCORE` was therefore gating nothing. The
reason is structural: the four relay intents have three anchor groups each, so a degraded transcript
lands on two of three, which either ties with its sibling (same action → fabricated 1.0) or refuses
(different action → "ambiguous"). There is almost no path to a reported score between 0.6 and 1.0.

### The fix

One line: carry the real score through the tie resolution rather than `synthesise`'s 1.0. It fixes both
halves at once — the audit trail stops claiming certainty it never had, and 0.67 falls below
`STREAM_TRUST_SCORE`, so a tie-broken guess now pays Whisper's 1.9 s instead of switching mains. A
command that genuinely hit all its anchors still scores 1.0 and stays fast, so nothing that was working
got slower. Of those 21 transcripts, 15 still score 1.0 and keep the fast path; the 6 that drop to 0.67
are exactly the degraded ones ("turn on the light light", "can you turn on the beam light", "and want
you to turn on both the lights").

**`STREAM_TRUST_SCORE` was left at 0.9.** It was never the wrong number; it was being fed fabricated
inputs. Raising it now would only cost speed on commands that are genuinely unambiguous.

### Anchors: "nightly" and "lite"

Added to the *light* group of the two night-relay intents only:

* **"nightly"** — "night light" spoken at normal speed elides into one word and both recognisers write
  it down that way. This is what makes the production failure above come out right: the night intent
  now accounts for all three concepts, wins outright at a genuine 1.0, and is fast again. Safe because
  `distance("nightly", "night") == 2` against a five-letter target, so it cannot drift back into the
  night group and let one token satisfy two concepts.
* **"lite"** — the plain homophone of "light".

**"lite" was briefly added to every light group and reverted**, which is the part worth keeping:
`distance("lite", "nite") == 1`, so any intent that lists "lite" without also owning "nite" gains a
fuzzy route from "nite" — and then "nite off" scores 1.0 for `lights.off` against 0.67 for
`relay.night.off`, so a mis-transcribed *night light* command releases the LED strip instead. In the
night intents the existing `spoken_for` rule contains it completely, because "nite" is an exact anchor
of the group above. Five tests pin all of this, including the reverted collision.

**"beam" was considered and rejected.** "can you turn on the beam light" is a real observed
mis-transcription of "main", but /b/ and /m/ are not near-homophones, and the phrase already resolves to
`relay.main.on` — now honestly, at 0.67, which sends it to Whisper. That is the right answer for a
transcript that degraded, rather than a new anchor.

### `orbitctl mic record` — hearing what the microphone hears

`MicRecord` had no client. `orbitctl mic record [secs] [--keep]` prompts, captures, prints the levels
with a plain-English verdict keyed on SNR / gain / clipping, plays the raw capture and then the levelled
one, and deletes both unless `--keep` is passed — saying so, because everywhere else in this codebase a
recording is deleted the moment it has been transcribed and an unannounced exception is a surprise.

**The measured answer, and it is not comfortable.** Two captures of the room, agreeing closely:

| | capture 1 (3.7 s) | capture 2 (3.0 s) |
|---|---|---|
| peak | 3.5% of full scale | 3.4% |
| speech band | 1.7% | 1.7% |
| noise floor | 0.4% | 0.5% |
| SNR | **11.4 dB** | **11.3 dB** |
| gain needed | **14x** | **17x** |
| clipped | 0 | 0 |

Nothing was clipped, which is the one unfixable fault, so the INMP441 is not being overdriven — it is
being *under*driven by more than an order of magnitude, and 14-17x of digital gain amplifies the room
along with the voice. Neither capture had anyone speaking, so the 11 dB figure is music-against-room and
not speech-against-room; the gain figure does not depend on that and is the solid finding.

### `tools/orbit-asr-compare.py`

New. One WAV, both recognisers, side by side, with the streaming decoder's realtime factor — because
comparing two recognisers on two different recordings tells you nothing, and RTF is the figure that
decides whether a bigger streaming model is admissible at all.

### The bigger Vosk model: measured and rejected

`vosk-model-en-us-0.22-lgraph` (128 MB zipped, 205 MB on disk) downloaded to `~/orbit-references/` and
measured against the 40 MB small model on identical audio, same process, same load, three runs each:

| | small 0.15 | lgraph 0.22 |
|---|---|---|
| RTF on a 5.81 s command | **0.64x** | **3.03x** |
| decode time | 3.7 s | 17.6 s |
| model load | 1.5 s | 4.4 s |
| peak RSS | 200 MB | 465 MB |

**Rejected on speed, not memory.** 465 MB was affordable; an RTF of 3.03x is disqualifying. Streaming is
only fast because the decoder keeps up with the speaker — at 3x realtime a 4 s command finishes decoding
about 8 s after the speech ends, which is four times worse than the Whisper fallback it was meant to
avoid. The machine was loaded during the run (load average 15 on 8 cores), which inflates both columns,
but the *ratio* is the answer: lgraph costs ~4.7x the small model's decode, so even at the 0.45x the
small model reaches on an idle machine, lgraph lands near 2.1x realtime. There is no headroom.

Accuracy gain, on the same five files: one improvement ("it's too bright **in** here" against the small
model's "and here"), one neutral change, and on the only real-room recording — the user saying "Hey
Jarvis" — both models produced garbage ("the economy's he" against "economists hey") where Whisper base
got it exactly right. A model that is 4.7x slower to be no better on real room audio is not the fix.

### A log line that was hiding the evidence

`"the streamed transcript was not confident enough; asking Whisper"` was at `debug!`, so it never
reached the journal. After a full day of real use there was exactly **one** line about streaming
recognition in the log and no way to tell whether the fast path fires on nine commands in ten or one in
ten — which is precisely the number `STREAM_TRUST_SCORE` should be tuned against. Promoted to `info!`.

542 daemon tests pass.

---

## 2026-08-31 — mute the source end, both directions (BACKLOG #62)

*"if we are playing audio on phone from the laptop, like its laptops audio, so mute speakers of laptop"*,
and then the half that made it a design item: *"it should be for the phone to laptop routing as well."*

Whichever machine is the **source** of a forwarded audio stream should be silenceable from the surface
that started the forwarding, because both ends playing at once is an echo in a room rather than a feature.
The laptop half already existed (`SetMasterMute`, and the speaker glyph on the Deck's volume row). This
finishes the other three corners.

### The protocol op, and why there is only one of it

`daemon/src/protocol/mute.rs` — `{op: "mute", scope: "master", muted: bool}`, and **the identical body
goes both ways**:

```
phone  --> deskmedia { op: "mute", scope: "master", muted: true }    mute the laptop
laptop --> media     { op: "mute", scope: "master", muted: true }    mute the phone
```

One op rather than two because they are the same request pointed the other way, and the parser is shared
by both directions. Three decisions inside it are worth naming:

* **It is not `volume: 0`.** That was the existing behaviour on the phone's own volume row, and it had no
  choice: the laptop's level reaches the phone as a remote-playback `VolumeProvider`, which carries a
  level and **no mute bit**. So the glyph set the level to zero and *remembered where it had been* — and
  paid for that every time something else moved the level in between, because the remembered number was
  then wrong and "unmute" put the volume somewhere nobody had asked for. Both ends already had a real
  mute underneath (PipeWire's sink mute; Android's `AudioManager` stream mute). The protocol was the only
  part that could not say it.
* **`muted` is absolute, never a toggle**, and a missing `muted` is *refused* rather than defaulted. Same
  rule as the relays and for the same reason: the Deck, the popup's media row, the phone's volume row and
  `orbitctl` can all be looking at this at once, and a toggle resolves to whichever packet arrived last.
  Either default for a missing flag is a guess that makes noise or silence without being asked.
* **`scope` is `master` and only `master`.** A *player's* mute would have to be synthesised from its
  level — MPRIS has a `Volume` and no mute, and an Android session's `PlaybackInfo` is the same — which is
  exactly the fake this op exists to replace. So a per-player scope is refused *with the reason*, rather
  than quietly given the fake version. The field is on the wire anyway so a later scope is an addition
  rather than a breaking change. `master`, `system` and `output` are all accepted, because `deskmedia`'s
  older `volume` op already took all three and an op narrower than its neighbour is a trap for the next
  client author.

### What was built on each side

**Laptop → phone.** `MediaPlugin::set_mute` picks the phone that owns the *active* session (falling back
to whichever phone is connected — there is still a music stream to mute with nothing playing) and sends
the op. `SetPhoneMute` on D-Bus answers `{ok, device, muted}`, where `ok` means the request *reached* a
phone and **not** that Android honoured it; a refusal arrives later as `phone_audio[device].error` in
`MediaSessions`, which `orbitctl media` prints and the popup shows. Collapsing that into one boolean would
have made a refused mute indistinguishable from a working one. The phone's own output rides along on its
`state` packet as `music_muted` / `music_volume` / `music_volume_max` / `music_mute_error`.

**On the phone (`OrbitMedia.kt`).** `handleInbound` now routes two ops rather than assuming `command`.
The mute reads `isStreamMute(STREAM_MUSIC)` **before** writing, and issues
`adjustStreamVolume(…, ADJUST_MUTE)` only when the state actually differs — see GOTCHAS: that call is
reference counted per client and the count is not readable, so an absolute op has to make a repeat a
no-op or two mutes would need two unmutes.

**On the phone's own volume row (`ui/Home.kt`).** The speaker glyph is a real mute now. The level stays
where it is, which is the visible difference from the old behaviour. `DeskPlayers.masterMuted` holds the
laptop's answer as `Boolean?` — and the third state is load bearing: `null` is "the laptop did not say",
which is an older daemon or a sink `wpctl` cannot read, and it must not render as "not muted". The row
falls back to the level test there. `settleMute` holds this phone's own tap over the laptop's reply for
1300 ms, the same window and the same settle-or-expire rule the volume slider uses; the failure it
prevents is nastier on a boolean, because a glyph that flips to unmuted for one round trip and back reads
as the tap having failed and then somehow worked.

**In the popup (`extension/lib/media.js`).** The speaker at the head of the media card's volume row is a
button, and it mutes **the phone**. On a *laptop* card it stays inert on purpose rather than by omission:
a laptop card is one MPRIS player, and a player has a level and no mute bit — this laptop's real mute is
one section away on the Deck, where it already worked. The glyph draws from `phone_audio[mute_target]`, so
it shows the state of the phone the button will actually hit rather than re-deriving the daemon's
target-selection rule a second time and drifting from it.

### The design constraint that was preserved, deliberately

**Muting is not part of routing, and must not become part of it.** Sending this laptop's sound to the
phone captures the sink's **monitor**, which keeps working while the speakers are muted, because a monitor
taps what is mixed rather than what is amplified; the phone's `AudioPlaybackCapture` behaves the same way.
So muting one end leaves the other playing — which is the property that makes any of this useful, and the
reason these are **two switches and not one**. Nothing mutes anything automatically. Someone who wants
both ends audible is not making a mistake.

### Tests

7 in `protocol/mute.rs` (round trip, the absent-scope default, all three master spellings, a refused
player scope, a refused missing flag, a refused quoted boolean, another op not mistaken for a mute).
**570 daemon tests pass.** On the phone, two new JVM suites mirroring them: `OrbitMediaMuteTest` is the
Rust parser's cases case-for-case, because two parsers for one op that drift are the nastiest kind of bug
— a body honoured on the laptop and refused on the phone works on one link and not the next, and nothing
in either log says the shapes disagree. `DeskPlayersMuteTest` pins the optimistic hold.

### Not verified

**The phone was not reachable during this work** — no `adb` device and no live session — so the APK was
built but not installed, and nothing in the phone→laptop direction has been exercised against real
Android. Specifically untested on hardware: whether this device's build refuses a `STREAM_MUSIC` mute with
a `SecurityException` (the `music_mute_error` path exists for exactly that and has never fired), and
whether the popup's glyph draws the right state from a real `phone_audio`. The daemon path was exercised
as far as it goes with no phone connected. Nothing was verified by listening: the user was in an office.

---

## 2026-08-31 (evening) — #69, `Whisper-Hindi2Hinglish-Swift` evaluated

Measurement only; nothing in `daemon/` was changed. Full table in `docs/HINDI.md` §A, harness in
`tools/eval-hinglish-asr.py`, converted model at `~/orbit-references/ct2-hinglish-swift-int8` (78 MB
int8, from a 283 MB fp32 checkpoint via `ct2-transformers-converter`).

**The candidate does what it claims.** 14 of 16 Hinglish utterances came back verbatim in romanised
Latin Hinglish — `Phone ki battery kitne percent hai?`, `Pankha band kar do.` — at whisper-base cost
(2068 ms median vs 1999 ms for stock `base`), *less* memory (903 vs 1048 MB peak RSS), and no English
regression (4/4 controls at 100%). Recommended as a **replacement for the Whisper fallback**.

**The mechanism that decided it was not accuracy.** Whisper `base` does not transcribe Hinglish, it
*translates* it, and it does so confidently and sometimes backwards: `मेन लाइट बंद कर दो` — turn the
main light **off** — came back as *"Turn on the main light."* and matched `relay.main.on` at **100%**.
A mains relay firing opposite to the instruction at the matcher's top score, with nothing positioned to
catch it. Seven of sixteen Hinglish utterances produced a wrong intent that would have fired. Swift
produces one, and fails by *refusing* instead. That comparison, not the WER, is the argument.

**The first guess that was wrong.** #69 assumed Latin output would let the existing English anchors
match Hinglish directly. Half true: the script is right, the *words* are still Hindi. `pankha band kar
do` fails because `pankha` exists only as `पंखा` and `band` is not an off-anchor. The remaining work is
ordinary ASCII anchor additions (§A4) — which is still the win, because ASCII anchors avoid every
Devanagari trap the previous session paid for. Simulated as a pre-matcher lexicon, Swift goes from 11 to
17 of 20 correct.

**And #69's framing oversold the benefit, which is worth recording.** Whisper cannot stream, so this
does not reach the ~0.4 s anchor path: a Hinglish command goes from ~2.2 s through Qwen to ~2.1 s
through Swift. A wash on latency; what improves is a deterministic matcher with a score in the audit
trail instead of a 3B model's judgement. The real fast-path win is transliterating the **Vosk** Hindi
lane (already 57 ms to finalise, already the right words, wrong script) — filed as #69e.

**Two things found by accident.** (1) `step` reaches `stop` by edit distance, so `strip ko neela kar do`
matched `media.pause` at 100% in *all three* recogniser columns — an English misfire too, filed as #69a.
(2) The harness's own bug: `orbitctl match` prints `(67%)` normally but `(100%, number 3)` for
slot-carrying intents, and a regex requiring `%)` scored every fan-speed command as a refusal. Worth
remembering when parsing that output anywhere else.

**`Prime` was not measured, and that was the right call**, not a shortcut. It is a whisper-large-v3
fine-tune — 6.17 GB fp32 across two shards, 1.55B params, 20x Swift — so the download exceeded the
budget and the conversion needs ~6.5 GB resident against ~3.2 GB free with the wake-word trainer
running. The machine was already carrying 10.8 GB of swap.

**Caveat on everything above:** all 20 corpus utterances are Piper-synthesised. The only real audio is
the three English `room-*.wav` ESP-mic captures, and that is exactly where Swift did worst — `Hello.`
and `off.` for 20–25 s clips where Vosk found the actual command. Stock `base` was no better (empty
string), so it is a Whisper-family weakness on long noisy captures, not something the fine-tune
introduced. Real-voice Hinglish remains unmeasured.

---

## 2026-08-31 (home) — #63, the keyboard light: an override on one edge, not a mode

Asked for in the user's words: *"a switch of like keyboard lightening, that does this, lights up the down
edge of the strip regardless of the mode (screen or anything) that will help me see my keyboard in
darkness, even if i land on dark page of screen"*.

The distinction that decided the whole design is in that sentence: **regardless of the mode**. Every other
thing the strip can do is a source — one drives the strip and the others are off. This is not one of
those, so it is not in the source list, and no source knows it exists. It is applied in
`Wled::send_frame`, the one funnel every realtime frame passes through, *after* calibration and after the
anti-flicker deadband. `integration/keylight.rs` holds what it is; `wled.rs` holds where the bottom edge
is and how the override composites.

### The geometry, which was the real work

The top edge already had constants (`TOP_EDGE_START`/`LEN`/`CENTRE`, 30–60 centre 45) and they are one
range. The bottom edge is **two**, and that is the whole difficulty. The strip enters the frame on the
bottom edge 12 LEDs in from the bottom-right corner and leaves it at the bottom-left, so walking the
bottom physically left to right the indices are `79..=98` then `0..=11` — 32 pixels that are adjacent on
the desk and at opposite ends of the index space. Hence `bottom_edge(n) -> Vec<usize>` rather than a
start/len pair, returned in physical left-to-right order.

That fact was already written down three times — `led_region`'s bottom walk, `BOTTOM_MID_SPLIT`'s stereo
split, and a literal `(79..99).chain(0..12)` inside an existing test — so this is the fourth statement of
it and the new tests pin all four together. `every_keyboard_light_index_is_one_led_region_calls_the_bottom`
is the one that matters: it asserts both directions, that every index the light claims is in the frame's
lower band *and* that no index outside it is. A wrong range here lights the wrong edge of the monitor,
which is invisible in the code and obvious in the room.

Also refused rather than guessed: on a strip that is not 99 LEDs, `bottom_edge` returns empty and the
light does nothing at all. Same refusal `led_region` and `ripple_over` make, for the same reason — a
guessed range lighting a stranger's room is worse than lighting nothing.

### A floor, not a replacement — and this is the bit worth keeping

`keylight_over` only ever *raises* a bottom-edge pixel. If the source already painted that edge brighter
than the light, the source keeps it. The reason is the failure mode of the obvious implementation:
assigning the warm colour outright means that on a **white** page the bottom edge drops from full white to
a dim amber the moment the feature is switched on. Switching a light on must not be able to make the
keyboard darker. Comparing peaks rather than blending, because the point of the feature is a *known*
amount of light on the keyboard — a blend would make the amount depend on the picture, which is the thing
it exists to be independent of.

This is `calibration`'s `backlight_threshold` restricted to one region and stated as a colour instead of a
fraction, and it sits in the same place in the pipeline (last) for the same reason: a floor is only a
floor if nothing runs after it.

### Why it needed a keeper task, which the design did not originally include

The override survives every source because every source ends up in `send_frame`. What it cannot do is
exist when there is *no* source — and that is precisely the state of a desk at night with nothing playing
and no screen following, which is the state the feature is for. The node hands the strip back to its own
effect 2.4 s after the last packet (`HOLD_SECS` = 2 s plus the firmware's `REALTIME_GRACE_MS` = 400 ms).

So `main.rs` gains a keeper: when the light is on and nothing else is streaming, it sends the base frame —
black, with the bottom edge painted by `send_frame` like any other frame — every 700 ms. "Is anything else
streaming" is answered from the **frame counter**, not a clock: if it has not moved since the keeper's own
last frame then nothing else is sending. One tick of hysteresis, so a source that stops is picked up on
the second tick, 1.4 s at worst, inside the 2.4 s hold.

Measured on the real strip: **7 frames in 5 s** with nothing else running (1.4 Hz, as designed), and
**101 frames in 5 s** with screen mode running — 20.2 fps, which is screen mode's own rate and nothing
added, so the keeper is fully yielding rather than fighting.

The cost, stated in Barycentre next to the switch: while the keeper holds the strip, the node's own
effects cannot run, because realtime data outranks local intent and this firmware runs no effect at all
while it holds (`render()` in `ORBITNODE_v0.1.ino`). That is not a limitation of the keeper, it is the
protocol, and `maxseg: 1` on this build rules out the alternative of parking the bottom edge in its own
WLED segment.

### Brightness 0 and a strip that is off — decided from the firmware, not guessed

`firmware/orbitnode/ORBITNODE_v0.1/state.h` settles it, in its own words: *"`on == false` collapses to
zero rather than being handled separately, and it applies to realtime frames too… if ambient lighting
appears to do nothing, the usual reason is that the strip is `on: false` and the frames are arriving and
being scaled to black."* So a keyboard-light frame sent at an off strip is accepted, counted, and
invisible — and the same is true at a master brightness near zero, since `effectiveBrightness()` scales
realtime frames by it.

Therefore **asking for the keyboard light switches the strip on**, and raises the master brightness to a
floor of 64/255 if it is below that. It is a device write on an explicit request, and it deliberately does
*not* touch `lights.json`'s record of which source was asked for — the strip's power is not what this
preference is about. Verified on the hardware: with the strip at `on: false`, `orbitctl light keylight on`
reported *"the strip was off, so it was switched on"* and the strip read `on: true` afterwards.

The related trap, and the reason this runs on **asking** rather than on the transition: if it only fired
when the stored value changed, then `keylight on` at a strip that had since been switched off would do
nothing, and the only way out would be switching it off and on again in the dark. An absolute "on" now
always makes the light visible. `orbitctl light keylight on` twice is safe and idempotent.

What is *not* overridden: an explicit `light source off`. The keeper keeps sending, the firmware scales it
to black, and the strip stays dark. That is the same rule the backlight floor already follows — it lifts
dark *content*, it does not defeat a power-off — and asking for the keyboard light again switches the strip
back on.

### Interaction with the two things that also write frames

Both are unaffected and both were checked by reading them rather than by eye. The **notification ripple**
(#42) and the **listening glow** are painted on the *top* edge, indices 30–60, and are composited into the
frame by the ambient loops before it reaches `send_frame` — so they and the keyboard light cannot touch the
same pixel. The **sparkle dissolve** runs on the node, after the realtime frame has landed
(`applySparkle` composites over whatever is in the buffer), so turning the strip off still dissolves the
keyboard light rather than cutting round it.

### Suspend, resume and persistence

Nothing needed adding. `sleep_off` cuts the strip's power over HTTP, so the keeper's frames are scaled to
black while the laptop sleeps and the strip is dark; on resume `restore` calls `apply_source`, which powers
the strip back on for any source that is not `off`, and the keeper's next frame carries the light again.
The setting itself survives a daemon restart because it is a config file — verified by restarting the
daemon and reading it back.

### Surface

`~/.config/orbit/keylight.json` (`on`, `brightness`, `warmth`), read field by field like every other
config file here, defaulting to **off** so no existing install lights up after an upgrade. Barycentre gains
a switch, a brightness slider and a warmth slider in the LED strip section, with the swatch showing the
actual colour. `orbitctl light keylight [on|off] | bri <0-255> | warmth <0-1>`. Two GNOME shortcut actions,
absolute rather than a flip — a keyboard light is the single most likely thing on that list to be reached
for in the dark, which is exactly when a key-bound toggle is worst. D-Bus `LightKeylight(on, brightness,
warmth)` takes **-1 for "leave this alone"** on each argument, so a slider does not have to resend the
other two settings and cannot revert a change made from the keyboard between the page loading and the drag.

**No extension tile.** Four extension builds are already stacked behind an owed logout, and a fifth would
add risk with no way to verify it. Filed instead.

583 tests → 597.

---

## 2026-09-07 (later still) — calls no longer need the cable, and the ringer can be stopped from the laptop

The user's ask was short: *"about controlling phone from other device as a feature i saw was about calls
management."* Most of it already existed and had been built well — `plugin/call.rs` answers, rejects and
hangs up, gates every action on a fresh `mCallState` read, ducks the laptop's media on a ring and pauses it
on answer, and posts a desktop bubble with Answer/Reject. What was missing was the two things that make it
a feature somebody uses rather than a feature somebody demonstrates.

### 1. The claim that a laptop can only reach a call through ADB was wrong

`plugin/call.rs` said so at the top of the file and `probe` reported the plugin **Unavailable** without a
cable. The reasoning came from `integration::phone_control` — injecting input needs a privilege no Android
app may hold — and it was generalised to calls, where it does not hold at all:

* **`TelecomManager.acceptRingingCall()`** and **`TelecomManager.endCall()`** are enforced against the
  runtime permission `ANSWER_PHONE_CALLS`. No default-dialer role, no signature permission, no root.
* And `acceptRingingCall()` on an idle phone **does nothing**, where `KEYCODE_HEADSETHOOK` on an idle
  phone is a media-button press that can start the assistant or redial the last number. So this route does
  not need the ADB state read that exists purely to keep that key safe.

So the companion app does it now (`OrbitCallControl.kt`), and the key events are the *fallback*. The
phone's reply carries a machine-readable `why` and only one value of it — `state`, meaning nothing is
ringing or nothing is connected — stops the laptop trying the cable as well; `permission`, `policy`,
`unsupported` and anything unrecognised all fall through to it. That decision is `next_after_phone`, and it
is a pure function with tests, because getting it backwards is either a refusal to answer a real call or a
media key sent at a phone that is not ringing.

`probe` was corrected with it: no cable is now **Degraded** with the reason, not Unavailable, and only "no
cable *and* no session" is fatal.

### 2. Silence — the part of GSConnect's telephony plugin its users single out

Read `~/orbit-references/gsconnect/src/service/plugins/telephony.js` before writing any of it, and it
settled the division of labour. GSConnect's Mute button sends `kdeconnect.telephony.request_mute` and lets
the *Android* side do the muting; the desktop side only restores its own media state. The same split is
right here for a reason GSConnect does not have to think about: **the laptop is the end that can vanish**.
It sleeps, the link drops, the cable comes out — and a ringer muted by a request whose un-mute never
arrives is a phone that has silently stopped ringing for the rest of the day.

So the laptop only ever says "silence this", and the phone puts its own ringer back from its own
audio-mode listener the moment the call is over. The pre-silence ringer mode is written to
`SharedPreferences` *before* anything is touched, and restored at service start too, so even this process
being killed mid-call cannot lose it.

Two things are muted, not one: `STREAM_RING` (which is what stops the ringtone playing right now) and the
ringer mode dropped to `RINGER_MODE_SILENT` (which is what stops the **vibration**, left buzzing on the
table by a stream mute alone). The cable fallback is `KEYCODE_VOLUME_DOWN`, which is what a hand reaching
for a ringing phone presses, gated hard on the phone actually ringing — with nothing ringing the same key
turns the media volume down instead, and a Silence button that quietly changes your music volume is worse
than one that says it cannot help.

Silence is deliberately a **button and not automatic**, following both GSConnect and KDE Connect. A
rejected call tells the caller you declined and an answered one commits you to talking; a silenced one
leaves the call ringing where the caller cannot tell. That is a choice per call, not a policy.

### The button is dispatched in the plugin, and its name is load-bearing

`main.rs`'s notification dispatcher matches `local:call-*` against a fixed list of three and answers
anything else with an error bubble saying there is no such call action. A fourth `call-` name would
therefore have *looked broken* until that file grew an arm for it — and `main.rs` was being edited
concurrently for the USB transport. So the action is called **`ringer-mute`**, which that dispatcher logs
at debug and ignores, and `plugin/call.rs` subscribes to `ActionInvoked` itself through the new
`DesktopNotifier::watch_local_actions` and handles its own button next to the code that posts it. Two
subscribers to one broadcast signal is fine. There is a test asserting the name stays outside the `call-`
prefix, because that is the constraint a future rename would silently break.

### Why the grants are reported rather than discovered

The phone volunteers `canControl` and `canSilence` on every audio-mode change, and the laptop asks with
`get` when it does not know yet (`prime`, from both `status` and `probe`). So `orbitctl call status` names
the exact grant that is missing and the exact command that makes it, instead of the question being
answered by a button falling back to the cable mid-call. `None` is kept distinct from `Some(false)`
throughout: "the phone has never said" and "the phone says no" send you to different places.

### What is out of reach, stated once so it is not re-researched

* **`TelecomManager.silenceRinger()`** is enforced against `MODIFY_PHONE_STATE` *or* being the privileged
  dialer. Not available at any grant the user can give. `AudioManager` is the route, which is what KDE
  Connect uses.
* **Ending a VoIP call** — WhatsApp, Signal, Meet. They do not register self-managed connections with
  Telecom, so `endCall()` cannot touch them, and this is why `observe` already declines to take a VoIP
  call's bubble over and leaves the app's own PendingIntents in place. The *ringer silence* does work for
  them, because it acts on the audio and not on the call.
* **The caller's number** needs `READ_PHONE_STATE` or the dialer role. Not wanted: the dialer's own
  notification carries the resolved contact name and the laptop already receives it, so a `READ_CONTACTS`
  lookup on the phone would re-derive something already in hand. `READ_CONTACTS` was granted this morning
  and is still not used by this feature.
* **`endCall()` is deprecated as of API 29** in favour of an `InCallService`, which only the default dialer
  may register. AOSP still enforces it against `ANSWER_PHONE_CALLS` and it is expected to work; the key
  event was kept rather than deleted precisely because this Samsung build may have narrowed it, and a
  refusal falls back automatically.

### Verified against the real phone (SM-A176B, Android 16), and what was not

`orbitctl call answer`, `call reject` and `call hangup` with the phone idle: each one reached
`OrbitCallAudio` over the ordinary link, was refused *on the phone* with `why=state` and the phone's own
sentence, came back correlated by request id, and **sent no key event** — the whole new round trip, with
the gate doing its job. `call duck test ringing` still drives the audio-mode path with the two new fields
on the packet. `call status` reports `ANSWER_PHONE_CALLS` ungranted with the command to grant it, and
Do Not Disturb access *granted* — see GOTCHAS for why that one needed no toggle.

**Not verified, and it needs a real call:** the mute actually silencing a ringing phone, the restore, the
Silence button's click reaching the watcher, and `endCall()` on a connected call. Those are one incoming
call away and cannot be faked from here.

613 tests (5 new in `plugin::call`, 7 new in `android/app/src/test/OrbitCallControlTest.kt`).

---

## 2026-09-08 — Always On Display on the A17 5G: closed, and one of my claims was wrong

Not an Orbit feature — asked as a side question, and the answer is a firm no with a reason that matters
for anything else we might ever sideload onto this phone. Recorded in
`NEW_PHONE_SURVEY.md` §3 as well.

**The tempting reading, and why it is wrong.** `com.samsung.android.app.aodservice` is not on the device
in any form, yet almost everything *around* it is: `AODManagerService` is running, SystemUI holds ~1000
doze/AOD references, five AOD permissions are declared by the absent package, and
`SEC_FEATURE_AOD_LOOK_CHARGING_UI` is `true`. The charging animation the user sees on a black screen is
that last flag, and it makes the feature look one setting away. It is not: `doze_always_on=1` did
nothing and `aod_mode=1` made the screen go fully off (reverted).

**A correct signature is not enough.** The real APK (8.9.15.44) is genuinely Samsung-platform-signed —
its certificate is byte-for-byte the one signing this device's own `SystemUI.apk`, checked by pulling
`/system/system_ext/priv-app/SystemUI/SystemUI.apk` off the phone and comparing fingerprints rather than
trusting the `CN=Samsung Cert` string, which any self-signed key can claim. It also wants
`sharedUserId="android.uid.systemui"`, which only that signature can grant. It was still refused:

```
E AASA_ASKSManager: Violate security policy of MSTG. Package(…aodservice) is blocked.
W PackageManager: INSTALL_FAILED_REJECTED_BY_BUILDTYPE   (-3001)
```

Samsung's ASKS sits below the installer and additionally requires the package to be part of *this*
firmware. **Generalises: no platform-signed Samsung app can be sideloaded onto a `user`/`release-keys`
build, however valid its signature.** Root would lift it and is ruled out (Knox).

Left clean: nothing installed, SystemUI pid unchanged, verified boot still `green`.

**The mistake.** I claimed the display "genuinely enters DOZE" from a *single* `mScreenState` sample
taken just after sleep. Sampling once a second for eight seconds showed `ON → OFF`, and staying off. The
user had said "complete screen to be off" and was right; I had contradicted a direct observation on the
strength of one lucky read. The lesson is the same one the `pw-record` silence taught — a state that
changes over time needs sampling over time, and one sample of a transient is not a measurement.

### The third-party AOD, tried and rejected the same day

Installed `domi04151309/alwayson` 3.10.0 from F-Droid to answer "can we not create our own?" empirically
rather than by argument, and it was the right call — the answer arrived in minutes instead of after
building something.

Every grant it needs turned out to be obtainable on this phone, which is worth recording because
`OrbitUnlockNotifier`'s notes say `SYSTEM_ALERT_WINDOW` was *rejected*: `appops set … allow` succeeded
here for a user-installed app. Whatever blocked Orbit was not a device-wide prohibition. Also obtainable:
a `<force-lock/>`-only device admin (the minimal policy — lock the screen, nothing else), battery
exemption, notification access.

**Rejected by the user on sight:** it does not appear on the locked screen until its setup wizard is
finished, and "third party alternatives looooks cheap". Removed, and `NEW_PHONE_SURVEY.md` §3 now says
not to propose it again, with the reason it can only ever look cheap — it is an activity holding the
screen *on*, not a panel dozing.

**One thing to remember from the removal.** `adb shell dpm remove-active-admin` cannot remove a real
admin on a production build: `SecurityException: Attempt to remove non-test admin`. So activating a
device admin over ADB is **not symmetric** — granting takes one command, revoking takes the user in
Settings, and the package cannot be uninstalled until they do
(`DELETE_FAILED_DEVICE_POLICY_MANAGER`). Worth knowing before granting one on a device the user has
asked us not to risk: the exit is more expensive than the entrance.

## 2026-09-08 — the Matter bridge: an absolute endpoint we already had

Toolchain in (ESP-IDF v6.0.2 + esp-matter, 11 GB under `~/esp`), and the first real code for the port
is building and tested. The interesting part is that the design shrank.

**`relay_bridge.h` was wrong about our own firmware.** It stated there was no absolute relay endpoint,
only `/toggleRelay`, and built its hardest section on that: read `/api/status`, toggle if different,
serialise per relay, hold a pending intent until a read confirms, refuse when the state is unknown.
`NODEMCU_v1.6.ino:815` is `GET /api/setRelay?relay=1-3&on=0|1` — absolute, idempotent, still routed
through `enqueueAction()` so the inrush stagger applies, and absolute all the way down because the
Arduino compares against its own optocouplers before flipping anything. The whole read-then-toggle
apparatus is deleted; the bridge keeps no write-side state.

That header was written from memory of the API. The rule it broke is the project's own — *"you gotta
really really refer to those technologies that you are replacing"* — which turns out to apply to our
own code, not just to HyperHDR and Mutter. Reading `NODEMCU_v1.6.ino` for twenty minutes deleted more
design than it added.

Same trip found two more: the state endpoint is `/api/state`, not `/api/status` (clock/heap/log, no
relay state at all), and `guard()` is only DNS-rebinding protection on the Host header — IP literals
pass, so there is no token to obtain and no 403 to debug later.

**Built:** `relay_state_parse.c` (pure C, 9 native tests, `-Wall -Wextra -Werror` clean),
`relay_bridge.c`, and a staging `app_main.c` with no Matter and no Wi-Fi in it — so a bridge error is a
bridge error rather than something to find inside esp-matter's output. `idf.py build` for esp32c3 is
clean at **483 KB flash / 55 KB DRAM**.

The parser is deliberately its own dependency-free module. Every way it can fail — all three lights
reporting off, the fan stuck at 0 — presents on the device as an Arduino or Matter fault and is
invisible in review, which is the same reason `android/app/src/test/` exists. Its cases use the literal
strings the firmware's `snprintf` emits, including both 503 bodies and the `/api/status` body, so a
remembered format cannot make a wrong parser agree with the test. cJSON was not an option worth taking:
IDF 6.0 removed it from core, and the flash budget does not justify ~30 KB for one flat object.

### The OTA worry was unfounded, and the real constraint is heap

Measured the same day, after the bridge built. Three corrections, all in the same direction: stop citing
and start compiling.

`light.bin` for esp32c3, built unmodified, is **1600.2 KiB — 83.3 % of a 1920 KiB slot**. With
esp-matter's own documented lean levers (`ENABLE_CHIP_SHELL=n`, nano printf, `-Os`, assertions off) it is
**1480.1 KiB, 77.1 %**. Adding Orbit's 211 KB and an HTTP server lands at ~1851 KiB stock or ~1731 KiB
lean, so **the lean flags are not optional** — they are the difference between 70 and 190 KiB of
headroom.

**Dual OTA fits, and the stock table already is one:** `examples/light/partitions.csv` has `ota_0` and
`ota_1` both at `0x1E0000`, verified by reading the file rather than taking it on trust. 1920 KiB is the
hard ceiling on 4 MB — trimming the small data partitions frees 40 KiB, under the 64 KiB alignment step.
No larger flash chip, and the deferred risk is closed in the good direction.

**The 1442 KB figure this project had been budgeting with was never an image size** — it is a
code+rodata metric from `optimizations.rst`, and the image runs ~108 KiB larger because DRAM `.text` is
in flash too. Second time this estimate has been wrong by taking someone else's number at face value;
the first was double-counting the shared platform.

**And the binding constraint turns out to be RAM, not flash.** Link-time DRAM remain reads 140 KiB,
which is misleading: free *heap* is ~36 KiB at bootup (46 with the shell off) and only reaches
~102–112 KiB once BLE is released after commissioning. Orbit's application wants 23 KB plus an HTTP
server and effect state, which does not fit in 36 KiB. So **Orbit's HTTP surface and effect engine must
start after commissioning rather than from `app_main`** — otherwise a fresh node fails on its first
boot, in the one window where somebody is watching it.

### Three Matter endpoints, and the firmware builds

`matter_endpoints.cpp`: a Matter node with two `on_off_light` endpoints (main, night) and one `fan`,
wired to the bridge in both directions. **`idf.py build` clean at 1349.9 KiB — 70.3 % of a 1920 KiB
slot**, which is *smaller* than esp-matter's own stock `light` example (1600 KiB) because there are no
colour clusters, no CHIP shell, and `-Os`. ~570 KiB left for the LED port, so the flash question is
comfortably settled.

**Two directions, deliberately not symmetric.** Matter→hardware is the attribute callback; hardware→
Matter is a new observer on the bridge (`orbit_relay_set_observer`), called from the poller with the
lock released so an observer may call `orbit_relay_get` without deadlocking. The observer only fires on
a real change — `age_ms` moves every poll and announcing it would wake Matter five times a minute to
say nothing.

**One documented departure from `relay_bridge.h`.** That header says the attribute must never follow
intent. Taken literally, a write would have to be refused and applied a second later by the poller —
which shows Google Home a *failure* for an action that succeeds 1.5 s later, once the stagger runs. So a
write is accepted when the request reached the device and refused only when it did not; the poller
corrects the rest, woken early for exactly this reason. Refusing a write that is about to succeed
teaches more distrust than a light that settles late.

**Unknown state reports nothing rather than off.** Matter has no unknown for a Boolean OnOff, so on a
503 the last reading is left in place. Writing `false` would assert the light is off, which is the
reading most likely to be wrong and would have Google Home report a lit room as dark.

**Identify does not blink the relay**, which is the obvious implementation and would turn a tap in a
phone app into a burst of mains contactor operations — the thing the stagger exists to prevent. Logged
only until the LED strip is ported.

`fan_map.c` handles the 0-4 ↔ FanControl translation as a third pure module, **9 more native tests**
(18 total). It duplicates the speed count and the FanMode values so it can stay testable, and
`matter_endpoints.cpp` static-asserts all seven against `chip::app::Clusters::FanControl::FanModeEnum` —
the seam where duplication is checked instead of trusted. Legacy `fan_control` has no `multi_speed`
feature, so percent is the real control and mode a coarse view: speeds 3 and 4 both read High, pinned by
a test so it stays a decision.

**The one that bit:** `fan_map.h` had no `extern "C"` guards, so the C++ side mangled four names and the
link failed. `relay_bridge.h` had them from the start; a new pure-C header included from C++ needs them
too, and the failure is at link time rather than compile time, which is later than it looks.

## 2026-09-09 — the node's own code starts moving across

Three modules of the ESP32-C3 port landed, two of them in parallel. **Build clean at 1408.4 KiB — 73.4 %
of a 1920 KiB slot, 512 KiB spare. 4 native suites, ~250 checks, all green.**

**The assumption the port invalidates.** `state.h` keeps its globals unguarded and says why: *"a
single-translation-unit Arduino sketch on a single core with no threads; an accessor layer would add
indirection and no safety."* True there, false here — Matter's stack thread, the HTTP worker, the relay
poller, the UDP listener and the render tick all touch that state. `orbit_state.h` therefore has
snapshot accessors under a mutex: a `/json/state` assembled from six separate reads can describe a
state that never existed. The overhead that was pointless on the ESP8266 is load-bearing on the C3.

**Dropping FastLED silently drops the power limiter**, which is the most expensive thing that could
have gone unnoticed. `setMaxPowerInVoltsAndMilliamps(5, 4500)` was one line; `espressif/led_strip` has
no equivalent, and 99 LEDs at full white ask for 5445 mA. The original comment is explicit that
overrunning it browns out the C3 holding the radio, so the failure presents as a network fault.
Rebuilt as `orbit_power.c` with 8 tests, including that a frame which fits is never dimmed and that a
budget below the strip's idle draw clamps to 0 instead of underflowing into a huge brightness.

Also: esp-matter ships a `ws2812` driver and the C3 config already links it, but its API is
power/brightness/hue — one colour for the whole strip. Unusable for 99 addressed pixels. `led_strip`
3.0.3 instead. And `WIFI_SSID`/`WIFI_PASSWORD` leave the firmware entirely: Matter provisions the
network.

**cJSON: I had this wrong.** Said it was unavailable; it is a declared `esp_matter` dependency, resolves
into `managed_components/`, and its header is on the path. What is true is that nothing linked it — 
`nm` found zero symbols, `--gc-sections` having dropped it — so it costs ~30 KB rather than nothing.
Affordable at 512 KiB spare. Now used for parsing client-supplied bodies (with a 512 B body cap and a
depth check run *before* cJSON, because `CONFIG_CJSON_NESTING_LIMIT` is 1000 and a few hundred `[`
would blow the httpd stack long before cJSON objected). Emission stays hand-written.

**A build that goes green without linking anything.** Adding `orbit_http.c` (1559 lines) left the image
byte-identical at 1369.2 KiB — because nothing called `orbit_http_start()` and `--gc-sections` discarded
the object whole. Compilation had been proven; linking had not. Worth remembering: **an unchanged image
size after adding a translation unit means it was dropped, not that it was free.** Calling it moved the
image to 1408.4 KiB and pulled cJSON's 12 symbols in with it.

**Colour maths ported against the real library, not from memory.** FastLED cloned to
`~/orbit-references/fastled` and the port diffed against it: 321,920 comparisons, zero mismatches. That
found things reasoning would not have: `hsv2rgb_rainbow` puts pure green at hue **96** and blue at
**160**, not 85/170 — verified here independently — and yellow at hue 64 is (171,170,0) rather than
(255,255,0) because FastLED deliberately dims it (pure yellow reads 93 % as bright as white). A
single-colour palette is also not flat under LINEARBLEND: `scale8(c,f1) + scale8(c,f2)` truncates twice
and f1+f2 is 255, not 256. Reproduced rather than corrected — matching the library matters more than
being arithmetically tidier.

Three defects in **existing shipped code** fell out of reading it closely enough to reimplement, now
`BACKLOG #75`: the `fxComet` `qsub8` truncation that causes the exact flare its comment says it
prevents, and two daemon comments that talked the daemon out of routes Orbit Node genuinely implements
(`/win` and `/json/eff`).

### The rest of the node's code, ported in parallel — everything builds

**1423.4 KiB, 74.1 % of a 1920 KiB slot, 497 KiB spare. Six native suites, 43,400+ checks, all green.**

`orbit_effects` (30 effect ids), `orbit_realtime` (the ambient UDP listener) and `orbit_ui` (encoder and
button) all landed and are wired to the `kCommissioningComplete` hook beside the render path.

**Ported against the real libraries, not from memory, again.** `inoise8`'s 257-entry permutation table
and the `rand16seed` LCG came from FastLED's source and diff byte-identical against it, including a
65,536-point noise sweep. The realtime wire format was taken from *both* ends — `realtime.h`'s switch
and `daemon/src/integration/wled.rs:1574` — which is how the four protocols (WARLS, DRGB, DRGBW, DNRGB)
and the daemon's literal test vector `[2, HOLD_SECS, 1, 2, 3, 4, 5, 6]` became test cases here.

**The C3 has no PCNT.** `soc_caps.h` defines `SOC_PCNT_SUPPORTED` for the ESP32 and not for the C3, so
the encoder is a GPIO-interrupt transition table rather than a hardware counter — forced, not chosen,
and verified rather than assumed.

**One deliberate automatic write to the intent store**, which `CLAUDE.md` warns against. When a stream
stops, `lor == 1` is cleared to 0. Allowed here because `lor == 1` *is* the instruction "ignore realtime
until the stream stops" — clearing it carries the instruction out rather than overruling it, and it is
what `expireRealtime()` did on the ESP8266. `lor == 2` ("until reboot") is untouched.

**More narrowing bugs of the `#75a` family**, found by porting: `fxGradient` divides by zero at
`count == 1`; `fxScan`'s `uint8_t width` is safe only because 99 LEDs keep it under 25 and would wrap
into an out-of-bounds index on a strip over ~1024; `fxRunning` divides by zero at `stride == 0`. All
unreachable on this strip today, all guarded in the port. FastLED's own `inoise8` has signed overflow
at `raw == +64`, reproduced in `int` to get the identical byte without the UB.

**Two clocks unified.** `orbit_led.c` was timing effects off `xTaskGetTickCount()`, which quantises to
10 ms against a 16 ms render tick — uneven motion at exactly the rate effects move — while every other
module timestamps with `esp_timer`. Now all `esp_timer`.

The effect and palette tables existed in two places for a few hours (the HTTP surface and the effects
engine were written concurrently). Collapsed onto the engine's copy, which owns the code that renders
them: two tables that must agree cannot drift if there is only one.

## 2026-09-09 (evening) — the sunrise alarm, built out of two things that already existed

Asked for as part of "the strip as an ambient display", and it needed almost no new code: the relay
node has had NTP and a ten-slot schedule table running for months, and the strip already carries the
dawn as effect 102. Neither needed extending; they needed introducing.

**Two new schedule actions on the ESP8266:** `27 = Strip Sunrise`, `28 = Strip OFF`, with a **Strip**
group added to the schedule picker. They are HTTP requests rather than serial lines, because the strip
is on the other board — `pokeStrip()` fires a fire-and-forget `GET /win&…` at it.

**Why fire-and-forget matters.** `runAction()` is called from `processActionQueue()` in `loop()`, which
is the one place this firmware must not block — the queue's own note says the stagger lives there
precisely "so the stagger never blocks OTA or the web server the way delay() would". Waiting for the
C3's reply would hand that property back for no benefit: nothing here can usefully react to a failed
sunrise. 200 ms connect budget, no response read.

**The bug this found, and it would have ruined the feature.** `fxSunrise` computes
`duration = 900000 / (1 + sx / 16)`, and its comment claimed "at sx=128 it is ~15 minutes". At 128 the
divisor is 9 and the entire dawn is over in **100 seconds**. Fifteen minutes needs `sx = 0`. A schedule
that left `sx` at its default would have produced a fast flash and looked like a broken effect rather
than a wrong comment. `STRIP_SUNRISE_QUERY` sends `SX=0` explicitly, and the comment in `effects.h` is
now corrected.

**The trap avoided.** The AC-remote branch was bounded by `MAX_ACTION`, which was 26 — the same value
as the last AC button. Raising `MAX_ACTION` to make room for the strip actions would silently have
turned action 27 into "AC button 12", which does not exist. It is now bounded by `ACTION_AC_LAST`,
derived from `NUM_BUTTONS`, so the AC range and the highest action id can never be confused again.

**Verified on the real hardware, end to end.** Compiled with `arduino-cli`, pushed by OTA (node came
back at boots=72, relays still measured `[1,0,1]`, fan at 3), then a one-time schedule in slot 9 two
minutes out with the strip parked on solid blue:

```
20:33  SCHD: Slot 10, 1 action
20:33  STRI: poked
20:33  strip fx 0 -> 102
```

The one-time slot self-disabled afterwards, as designed. Slot cleared and the strip put back to the
state it was found in. **No laptop is involved at any point**, which was the requirement — the alarm
fires with the laptop asleep and the phone face down.

Cosmetic, not fixed: `addLog` truncates the source tag, so "STRIP" appears as "STRI" in the node's log.

## 2026-09-10 — Barycentre grows a phone section, out of data that was already arriving

The phone has always shipped a full capability manifest — device, sensors, codecs, memory and
**grants** — inside its `Identity` at handshake. The daemon kept it in `peers` and **nothing ever read
it**: even the D-Bus `peers()` returns four strings and drops the rest. So the first half of "move the
phone's Settings screen to the laptop" needed no new protocol, no new packet and no APK change. It
needed someone to look at what was already in memory.

**New:** a `/phone` read on the loopback API, and a **This phone** section in Barycentre showing the
device (make, model, Android, API level, SoC, plugin count) and every grant Orbit holds, each with a
status dot.

**What it deliberately does not do.** There is no "grant" button, because Android does not let one
device grant a permission on another. The page reports and names; the last tap stays on the phone.
A button that looked like it would work and didn't would be worse than the honest sentence the page
shows instead.

Three smaller decisions worth keeping:

* **The TLS fingerprint was dropped from the response.** It was in the first draft. `/phone` is a
  *read*, and reads on this surface are deliberately untokened (the gate is an allowlist, and a route
  is private until someone adds it) — so anything put there is readable by any local process. A
  settings screen has no use for a fingerprint, so it does not get one.
* **The capability JSON is passed through verbatim** rather than reshaped. `Identity::capabilities` is
  a `serde_json::Value` precisely so the two devices need no shared schema; a translation layer here
  would be one more thing to keep in lockstep for no gain.
* **An unknown grant key renders under its raw name** rather than being hidden. A grant this page has
  no friendly label for is still a fact about the phone, and naming it later is cheaper than
  wondering why it never appeared.

Verified: daemon builds and restarts clean, `/phone` answers with the real device (`SM-A176B`,
Android 16, API 36, `s5e8535`, 14 plugins, five grants all true), `/ui` still returns 200 at 52 KB, and
the whole page's JavaScript passes `node --check` — worth doing because Barycentre is a single script
block, so a syntax error in one section would blank all of them.

**Still to move in:** the fix-path strings (`OrbitGrants.rows()` already produces them on the phone,
they simply are not in the manifest yet), a remote "open that settings screen on the phone" action,
and the scanned-document editor (#48). The manifest also reports only five grants today, while the
phone's own Settings screen tracks more — Bluetooth, the beacon, battery optimisation. Widening
`PhoneCapabilities.grants` is the obvious next step and needs an APK build.

## 2026-09-10 — clipboard history survives a reboot

Asked for directly: *"i want clipboard to stay intact on reboots as well. the clipboard history and
the page that appears when i press window plus v"*. The history was `RwLock<VecDeque<Entry>>` and
nothing more — so every reboot emptied it, and so did every daemon restart, which happens on any
upgrade. Nobody had noticed because the loss looks like normal ageing-out.

**The Super+V menu needed no change at all.** It reads the same history over D-Bus
(`ClipboardHistory`), so restoring the list on the daemon side restores the menu with it. Worth saying
because the obvious plan — persist it in the extension too — would have created a second copy to
disagree with the first.

Written as `~/.local/state/orbit/clipboard-history.json`, following `voice/history.rs`'s pattern
exactly: temp file, then rename, so a crash mid-write loses one entry rather than the whole record.

Four decisions in it:

* **0600, set explicitly before the first byte is written.** The voice history next door relies on
  umask; this file holds whatever the user last copied and states its mode rather than inheriting one.
* **A byte budget, not an entry count.** `MAX_HISTORY` is 200 and one entry may carry 64 KB of text
  plus 256 KB of HTML, so a naive write could be a dozen megabytes *on every copy*. The cap is 512 KB,
  oldest dropped first — **except pinned entries, which are kept regardless**, because a pin is the
  user saying this one matters.
* **Entries whose image file has gone are dropped on load.** `ImageInfo` holds a path, not pixels, so
  a restored image entry pointing at a vanished file would be a row that looks fine and does nothing
  when clicked. A missing row beats a lying one.
* **`clear()` always writes**, even when it removed nothing. Otherwise a reboot would resurrect
  exactly what the user had just cleared — the one failure that would destroy trust in the feature.

**The honest limit, which is a change in exposure and should be stated.** `looks_sensitive()` already
refused to *store* one-time codes and anything with a credential prefix (`sk-`, `ghp_`, `AKIA`,
`-----BEGIN`…), so the file can only contain what the in-memory list already held. But it is a
heuristic: an ordinary password out of a password manager matches none of those patterns. Persisting
turns "a secret was briefly in RAM" into "a secret is on disk until it ages out". The mitigations are
0600 and the existing filter; the residual risk is real and is the reason this note exists.

Verified end to end on the live daemon: three entries pushed, one pinned, daemon restarted, all three
came back with text, pin state and provenance intact; `clear()` then emptied both the list and the
file (2 bytes, `[]`).

## 2026-09-10 (evening) — clipboard: capture switched on, secrets by choice, images, and two slider glitches

### Nothing was being captured, and the daemon already said so

*"normal paste works, but doesnt show through orbit"* — `clipboard-sync` was **false** in the
extension's GSettings. `ClipboardNote` reported it in a full sentence with the exact `gsettings`
command to fix it, which is a good piece of past design: the diagnosis cost one D-Bus call. Turned on;
copies land immediately.

### The secret heuristics are gone, replaced by a decision

`looks_sensitive` used to refuse anything 6-8 digits or starting `sk-` / `ghp_` / `AKIA` /
`-----BEGIN`. Removed at the user's request, and they were the wrong shape anyway: a six-digit order
number was silently dropped while an ordinary password matched nothing and was kept — and neither the
user nor the code could say which had happened.

**Super+C copies without recording.** The user knows which copy is secret; a regex is guessing. Only
an emptiness check remains, which is not a secrecy judgement.

Two details in it. The arm-then-synthesise order means there is no window in which the copy could be
recorded. And **in a terminal the synthesised keystroke is Ctrl+Shift+C, not Ctrl+C** — Ctrl+C there
is SIGINT and would kill the running command instead of copying. Terminals are detected by WM class,
a list that will be incomplete; the check errs toward the shifted form because sending Ctrl+Shift+C to
a non-terminal does nothing, while the reverse is destructive.

### Images and screenshots now reach the history

They never could. `clipboard.js` called `St.Clipboard.get_text` and nothing else, so a copied
screenshot was silently ignored while the daemon's entire image path — `ingest_image`, `ImageInfo`,
storage by path — sat unused behind it. The bridge now checks the offered MIME types first (PNG, then
JPEG/WebP/GIF), because an image copy usually *also* offers a text flavour — a filename or a URL — and
taking the text would have recorded the wrong thing.

Handed over as a **path, not bytes**: a screenshot is megabytes and D-Bus is the wrong pipe. Written
under the state directory rather than `/tmp`, because the history now survives reboots and an entry
pointing into a tmpfs the next boot empties would be a row that looks fine and does nothing.

### Both slider glitches were one bug wearing two hats

*"tab wise ovlume glitches"* and *"the time bar glitches a bit on moving"*. Same cause: `_refresh`
replaces `this._sessions` wholesale, and the state packet already in flight still carries the value
from **before** the user touched the control — the player has not been told yet. So the handle snaps
back for a tick, then jumps forward when the truth arrives.

The seek path already wrote an optimistic value; it just could not survive the array being rebuilt.
Now both record a **hold** — the user's value, re-applied on every rebuild for up to 2.5 s, and
cleared the moment an incoming value agrees with it (within 1.5 s for position, 0.02 for volume). It
delays reality rather than replacing it, and an expired hold yields to the truth on the grounds that a
slider stuck on a value the player rejected is worse than one that moves.

`extension/check.sh` earned its place again: it caught `ClipboardIngestImage` being called from the
extension while undeclared in `daemon.js`'s proxy XML — a runtime failure that would have been silent.

## 2026-09-10 — sending files to the phone: a right-click, and the echo loop it exposed

`SendFile`, `Transfers` and `CancelTransfer` have been on the bus for a while — queue, progress and
all — with **no way to reach them**. No `orbitctl` verb, no menu item. Asked for as *"a button in the
file manager right click path to just press sent to phone"*.

**Nautilus script, not a nautilus-python extension.** `nautilus-python` is not installed here, and a
feature that works today beats a better menu position that needs a package first. The item lives at
right-click → **Scripts → Send to phone**. Multi-select works; folders are refused with a notification
rather than silently skipped, because a user who selected one should be told which files went.

The phone is looked up through the daemon's `/phone` read rather than hardcoded, so replacing the
handset does not break the script.

### The echo loop, found by using it once

Sending `signature.jpg` produced an `out` **immediately followed by an `in`**, landing a copy in
`~/Downloads/Orbit`. Sending it twice left `signature (1).jpg`. The mechanism:

1. Files sent to the phone land in an album named **Orbit**.
2. The phone's MediaStore watcher sees a new photo and announces it.
3. `auto_fetch` is on, so the laptop pulls back the file it had just sent.

Not a runaway — the laptop does not re-send — but every image sent returned and accumulated a
duplicate, silently.

**Fixed by excluding the `Orbit` bucket from announcement and auto-fetch.** By bucket rather than by
remembering what was sent: the bucket *is* the fact ("this album is what the laptop puts on the
phone"), whereas a sent-file ledger would have to survive restarts and match on content to be right.

Verified after the fix: two sends, two `out` records, **no `in`**, and nothing new in
`~/Downloads/Orbit`.

**Still worth doing:** a top-level right-click item instead of one inside Scripts needs
`nautilus-python` (one package). GSConnect used to provide exactly that here — its extension file is
still in `~/.local/share/nautilus-python/extensions/`, now a dangling symlink. An `orbitctl send
<file>` verb is the other obvious gap.

## 2026-09-11 — Super+C did nothing, and there were two reasons

Reported as *"win pluys c doesnt copy anythuing that can be pasted via ctrl plus v"*. Two independent
bugs, either of which alone would have produced exactly that.

**1. The keybinding was never registered.** The journal said so plainly —
`Orbit: Super+C not bound` — which nobody had looked at, because the feature had only ever been tried
from the keyboard. `addKeybinding` returned `NONE`. Not an accelerator conflict: nothing in
`org.gnome.*` or the three custom media-keys holds Super+C. The remaining explanation is a settings
object whose schema predates the key — the compiled schema on disk has it, the running gnome-shell
mapped `gschemas.compiled` before it existed, and only a logout re-reads that.

The failure branch now **distinguishes the two causes itself** with `this._settings.list_keys()`,
which reports what the live process has rather than what is on disk. See GOTCHAS.

**2. The modifier was still held.** Even bound, the synthesis would have failed: the binding fires
while Super is physically down, so a synthesised Ctrl+C reaches the application as *Super+Ctrl+C* —
not the copy accelerator in anything. `_whenModifiersClear` now polls every 20 ms for up to 600 ms and
fires anyway after that, on the grounds that a copy that might fail beats one that certainly never
happens. The virtual keyboard device is also created once and kept, rather than per keystroke: a
local that GJS may collect while its events are still queued is a lifetime hazard as well as waste.

## 2026-09-11 — thumbnails in the Super+V picker, and a top-level right-click

**Thumbnails.** The row builder's own comment declined them: it would mean "decoding a multi-megabyte
screenshot on the Shell's main thread". True of a manual decode, avoidable here — `St.Icon` with a
`Gio.FileIcon` goes through `StTextureCache`, which loads off-thread and caches by (file, size), the
same path the Shell uses for every file icon it draws. The row appears at once and the picture arrives
when it arrives. Guarded on the file still existing, because `ImageInfo` holds a path and an entry can
outlive its file; a missing file would draw a broken-image glyph that reads as a bug rather than as an
old entry. The chip label is kept *beside* the thumbnail rather than replaced by it — dimensions and
size are the part you cannot read off 36 pixels.

**Send to phone, at the top level.** `nautilus-python` is installed now, so
`tools/nautilus/orbit-send-to-phone.py` replaces the Scripts-submenu script (both kept; the script
needs no packages). Folders are excluded from the menu rather than shown and refused — a menu item
that appears and always fails is worse than one that is absent. See GOTCHAS for why
`gi.require_version('Nautilus', '4.0')` fails on a machine where nautilus-python is installed.

## 2026-09-12 — Orbit actions inside Samsung Routines

Asked for as: *"in samsung we can create routine and stuff and most application exposes some api or
activity that i can set in them as condition or task… can our orbit expose them?"*

**Yes, and the mechanism is plain Android.** Samsung's Modes and Routines has an action called *"Open
an app or do an app action"*, and the "app action" half is simply the app's published **Android
shortcuts**. Publish a shortcut and it becomes selectable inside a routine. No Samsung SDK, no
partner status, no permission.

### The hour spent on the wrong door, because it is a repeatable mistake

Samsung *does* have a Routines plugin SDK — `routine-plugin-sdk-3.1.28`, a ContentProvider with action
`com.samsung.android.sdk.routines.v3.ROUTINE_PROVIDER`, used by Settings, SystemUI, Game Tools and
Smart Capture. It is not in Samsung's public SDK catalogue, and its permission
`com.samsung.android.permission.sdk.routines.v3.ACCESS_ROUTINES` is **`signature|privileged`**. Both
facts were established by pulling system APKs and reading `dumpsys package permission`.

All of which was answered the moment the user said *"look at my screen"*: the picker was listing
**Adobe Scan** and **Airtel**, neither of them Samsung, each with several actions. `dumpsys shortcut`
then showed those entries as ordinary `ShortcutInfo`s — `shortLabel=new_scan`, `view_recent`.

**The lesson, which is now three for three this session** (Matter's hub, App Actions, this): when the
question is "can this platform do X", the cheapest evidence is the platform in front of you, not its
documentation. Look at the working example before reverse-engineering the closed one.

### What shipped

* **`OrbitShortcuts.kt`** — the catalogue (13 actions) and the publisher. **Dynamic** shortcuts, not
  static: static ones live in the APK's XML and change only by reinstalling, and the requirement was
  explicitly *"without reinstalling the applicaiotn"*.
* **`ShortcutRunActivity`** — a `Theme.NoDisplay` trampoline that runs one action and finishes before
  the first frame, so a routine firing in a pocket never flashes the screen.
* **`plugin/shortcuts.rs`** and `/phone/shortcuts` (public read, token POST), plus a **Phone
  shortcuts** picker in Barycentre.

**The room actions do not need the laptop**, which is the property that makes this worth having: they
go through `OrbitDirect` straight to the ESPs with its own stagger floor, so a routine that turns the
lights on at sunset works with the laptop shut. Only `laptop.lock` and `clip.send` need the link, and
the picker says so on those rows.

**The catalogue lives on the phone**, not the laptop: only the installed app knows which actions its
own build can perform, and a copy on the laptop would drift the first time either side shipped alone.
The 15-shortcut ceiling is the phone's too (`maxShortcutsPerActivity`, read from `dumpsys`), reported
rather than assumed.

### Verified end to end, on the real devices

```
OrbitShortcut: running shortcut action night.off
OrbitDirect:   direct /api/setRelay?relay=2&on=0 → 200 at 192.168.1.20
```

Then from the laptop: `POST /phone/shortcuts?ids=…` → `{"ok":true}` → the phone logged
`published 9 shortcuts: main.on, main.off, night.on, night.off, fan.on, fan.off, fan.1, fan.4,
laptop.wake`. The list changed with no reinstall, which was the whole requirement.

Four API mistakes the compiler and a read caught first: `OrbitDirect.wakeLaptop()` did not exist (added
— it is the ESP's own `/wakeSystem`, deliberately not routed through the daemon, since the laptop it
wakes is by definition not answering); the commands plugin keys by `id`, not `command`; this app ships
no `res/drawable`, so the icons were invented; and `CONTROL_PLANE` comes from `transport`, not
`plugin`.

---

## 2026-09-20 — a second daemon, and two bugs that only a second machine could show

**`orbitd` now runs on the hub**, as a systemd *user* service with linger enabled. The full account —
why it was built natively rather than cross-compiled, the unit, what a headless capability probe
looks like — is in `HUB.md`. The short version is that the build was 2m 00s and the argument about
how to avoid it would have cost more.

What is worth recording here is that running the same binary on a second machine for the first time
found two defects in twenty minutes, both of which had been sitting in a suite of 671 passing tests.

**1. A comment asserting a guarantee the control flow did not give.** `probe_ambient()` carried this:

```rust
// Probed regardless of HyperHDR's answer: the two are independent routes to the same strip…
a.wled_reachable = crate::integration::wled::Wled::new().addressable().await;
```

The line sat below three early returns. So it was probed regardless of HyperHDR's *answer*, and not
at all when HyperHDR did not *listen*. The hub logged *"no LED backend answered … the strip did not
resolve directly"* while `curl` to that strip from that host returned HTTP 200 in **20 ms**.

The laptop runs HyperHDR, which is the only reason this survived. It was also wrong on the laptop
whenever HyperHDR was down — after the fix the laptop reports `wled-direct=true` too, which it had
not been doing.

The general shape: **an early return added later silently un-does an unconditional statement made
earlier**, and a comment asserting the guarantee is what makes it invisible, because it reads as
something already checked.

**2. A test that only passed on a machine that had never copied anything.**
`an_echo_enriches_the_entry_and_never_touches_the_clipboard` asserts `history.len() == 1`. It saw
**91**. `ClipboardPlugin::new()` calls `load_history()`, which reads the real
`~/.local/state/orbit/clipboard-history.json`.

The test's own comment shows how near it got:

> Reaching the clipboard at all would be the bug: this must return before any holder is started,
> which is also what makes the test safe to run on a real desktop.

It was careful about the state it could think of — the live clipboard — and not about the copy of it
on disk. Given a `with_history` seam so the test supplies its own.

**Two daemons cannot make two relays latch together**, and the reason is not the one written in the
daemon. `esp.rs` enforces the stagger with a single sequential worker, which is a *per-process*
guarantee that a second daemon breaks outright, and a lock would not help across machines. It holds
because `handleSetRelay()` in the ESP8266 firmware routes every HTTP request through the one queue
that `loop()` drains no faster than `staggerDs`. The device is the enforcement point for N
controllers; the daemon's spacer is a second layer. This was already the situation — `orbit-room.py`
has been firing relay requests independently of the laptop for weeks. Recorded in `GOTCHAS.md`.

**"Hey Orbit" retrained on an accented corpus, and the measurement is worth more than the retrain.**
1,200 train and 120 test positives from piper's `hi_IN-rohan-medium`, `hi_IN-priyamvada-medium` and
`en_GB-alba-medium`, at varied rate and breathiness — 10.7% of a corpus that was previously 100%
American-accented `libritts_r`.

| threshold 0.6 | base (libritts) | accent | fp/hour |
|---|---|---|---|
| before | 0.236 | **0.000** | 0.18 |
| after | 0.206 | **0.208** | 0.18 |

The old model was not merely weaker on Indian-accented "hey orbit" — it scored **zero** at every
threshold from 0.4 up. Deaf, not poor. And nothing would have revealed that from an aggregate recall
figure, because the accented examples were missing from the *test* set as well as the training set:
the corpus and the yardstick had the same blind spot, so the yardstick could not see it.

It is still not deployable. Overall recall is ~0.21 either way, base recall slipped 0.236 -> 0.206,
and the service goes on running `hey_jarvis`. Accent coverage came out of a 32-unit network's fixed
capacity; what is missing is not a wider corpus of synthetic voices but any recording at all of the
voice that will actually say it. `orbit-record-wake` and `orbit-train-wake` are staged for that, and
`BACKLOG.md` §12 says why the fold is built to be idempotent.

One correction to the tooling as first written: `score-wake.py` listed `hey_jarvis` as "the bar the
custom model has to clear". It is not, and cannot be, on this test set — the positives are "hey
orbit", so a "hey jarvis" detector scoring 0.003 is behaving correctly. The script says so now.

---

## 2026-09-21 — the second daemon took the phone, and four things built on top of finding out why

**The regression first, because it is the one that cost the user a day.** Reported as "the phone
shows a laptop but the laptop shows no device, no media, no unlock prompt". The phone was connected
to `orbit-hub` and had been for hours, reporting battery to it every five minutes, while the laptop
logged zero contact. `GOTCHAS.md` has the full account. Stopping the hub's daemon returned the phone
in **10 seconds** with no action on the phone.

Three separate faults had to line up for it to present as "the laptop is broken":

1. `protocol/discovery.rs` hard-coded `device_type: DeviceType::Laptop`. Every host announced as a
   laptop, so the app showed two entries that both looked like the laptop. `DeviceType::Desktop`
   existed and was never constructed. **Now derived** from whether `/sys/class/power_supply` holds
   anything of type `Battery` — the same signal `plugin/battery.rs` already leans on, so the two
   cannot disagree. Laptop reports `Mains Battery`; the hub reports nothing.
2. `awaitAnnouncement` in the app returned the **first** peer to answer a solicit. Now a laptop is
   taken immediately and anything else is held for a 4 s grace in case the laptop is slower — then
   accepted, because something reachable beats nothing. With one peer this returns exactly as before.
3. `rememberPeer` overwrote "the last peer" with whatever answered, so the phone genuinely *forgot*
   the laptop. A laptop now also claims a separate primary slot that nothing else ever takes, and
   `lastKnownPeer` prefers it.

### WAKE became a power button

One button, two meanings, as asked: *"if the pc is awake that button will act as suspend button"*.
The two halves take opposite routes and that is the only arrangement that works — **WAKE goes to the
ESP** because the daemon is on the machine being woken, and **SLEEP goes through the daemon** because
only the laptop can suspend itself. It asks first, with a dialog that says the link will drop.

`suspend` is a **built-in** in `plugin/commands.rs`, not a line in `commands.json`. That is the
point: `ShortcutRunActivity` sends an id, and an unrecognised id is dropped without a word, so a
button backed by a user-editable file is a button that can be silently broken by an edit. A
user-defined `suspend` still wins, so it stays overridable. No `hibernate` twin — `CanHibernate`
answers `na` here, because swap is zram only and zram lives in the memory hibernation would write
out.

### Mirroring a locked laptop now says so, and offers the way in

Mutter's `meta_remote_access_controller_inhibit_remote_access` means **no screencast can exist while
the screen is locked**, whatever passphrase is held. Previously the phone completed the whole
challenge/answer handshake and then watched the bulk stream die with nothing to read.

Now the lock is checked at `request` time, before the challenge — collecting a credential in order to
refuse it is the wrong shape — and the phone gets `locked`. The phone answers with `unlock`, which
calls `org.gnome.ScreenSaver.SetActive(false)`. That **unlocks nothing**: it raises the greeter,
which runs the PAM conversation, which is where `orbit-unlock-helper` already lives — so the phone
gets its ordinary fingerprint prompt and the human authorises it exactly as if they had touched the
laptop. The daemon gains no ability to unlock the session, and the screen-capture passphrase guard is
untouched, because raising a login prompt reveals nothing a passer-by could not get by tapping the
trackpad.

Deliberately no automatic retry of the capture: the fingerprint is the user's to give, may take a
while, and may never come — a request that re-fired itself would be a capture starting without anyone
asking twice.

### Tailscale needed no code

The subnet route is live and approved, `ip_forward` is on and persisted, and `ts-forward` /
`ts-postrouting` are in place, so the phone reaches `192.168.1.101` from anywhere (masqueraded to
look like it came from the hub, which TLS does not care about — the pin is on the certificate). And
the app has preferred its **remembered address** over waiting for a broadcast since that change was
made for reconnection speed. So the thing `#51` Phase 2 was written to build already exists as a side
effect. It needs a field test off Wi-Fi, not an implementation.

The remote story now closes: phone → tailnet → ESP at `192.168.1.20` → Wake-on-LAN → laptop up →
phone connects to `192.168.1.101`. Both ends of that were built for other reasons.

740 daemon tests pass.

### Later the same day — installed it over adb and found the claim above was wrong

The entry above says Tailscale "needed no code". That was reasoned from the source and it did not
survive contact with the device. Installing the APK over adb and reading the phone's own
`shared_prefs` took ten minutes and found two things the code could not show:

* The laptop's remembered address was **`127.0.0.1`** — the `adb reverse` tunnel, persisted as its
  home address, because the cable is tried first (correctly) and `rememberPeer` stores whatever
  worked. Useless the moment the cable comes out, and invisible on a LAN because the broadcast
  fallback covers it. **Fixed and verified both ways.**
* There is **no pinned certificate on the phone at all**, so `lastKnownPeer()` returns null, the fast
  path never runs, and the home card reads "No laptop paired" while the link is up and the battery
  figure beside it is live. Left for the user: auto-pinning would trust a certificate nobody
  compared.

Also tested rather than asserted: the SLEEP button, end to end, by temporarily overriding the
`suspend` built-in with a harmless `touch` (a user-defined command wins by design), tapping through
the real dialog with `adb input tap`, and confirming `ran a command from the phone id=suspend code=0`.
The override was removed and the tunnel restored afterwards.

The lesson is the ordinary one and it is worth writing down anyway: **"I read the code and it should
work" is a hypothesis.** The phone was on the desk, plugged in, with adb authorised, the whole time.

---

## 2026-09-21 (evening) — remote unlock without a keyboard, and stealth mode

### The unlock, and the bypass it replaced

The user's report was exact: *"if i wake the pc, it does get up, but it doesn't ask for unlock prompt
unless we press any key on keyboard… this only works with keyboard that is physically there, not
remotely."* That is a genuine dead end. The password entry appears on input; the PAM conversation —
where `orbit-unlock-helper` relays a challenge to the phone — starts when that entry appears; and
Orbit's own trackpad goes through Mutter's RemoteDesktop, which the lock shield reaps. Waking the
machine remotely got you a machine you could not get into.

Earlier the same day this was "solved" with `ScreenSaver.SetActive(false)`, on the untested belief
that it raised a greeter. **It unlocks the session outright.** Measured against a confirmed
`LockedHint=yes`: one call, `LockedHint=no`, unlock plugin counters unchanged — no challenge, no
signature, no fingerprint. It shipped for about nine hours. `GOTCHAS.md` has the full account,
including why the session bus makes this a structural trap rather than a GNOME bug.

**The replacement is `orbit-greeter-wake`** — the user's own suggestion, which was the right one:
*"can we not have basic input method like escape or space active even when locked?"*

`/dev/uinput` sits below the compositor, so a key emitted there is indistinguishable from one typed
on the USB keyboard, lock screen included. The helper presses Escape then Space and nothing else:

* It takes **no arguments** and reads no environment — `main` ignores `argv`, so there is no keycode
  to pass and none to smuggle.
* Its virtual device calls `UI_SET_KEYBIT` for exactly `KEY_ESC` and `KEY_SPACE`, so the **kernel**
  rejects any other code even if the program were altered.
* It destroys the device before exit.
* Setuid-root, following `orbit-unlock-helper`: a small program in a system path whose whole argument
  is that it is small enough to audit. The alternative — a udev rule opening `/dev/uinput` to the
  user's group — would give every process running as the user the ability to synthesise input at the
  lock screen.

**It authenticates nothing, and that is the point.** Measured end to end: `LockedHint=yes`, one run,
`1 prompts raised` with the session **still locked**; the fingerprint was then given and only then
did it become `1 signatures returned` and `LockedHint=no`. The security property is identical to
walking over and pressing a key.

Exposed to the phone as the `wake-greeter` op, which the app now sends when a mirror request is
refused for a locked screen.

### Stealth mode

*"when i remotely access my computer and see its screen … i can press a button to hide the screen
content in my monitor, but visible on phone clearly."*

`integration/stealth.rs`, DDC/CI feature `D6`. The obvious implementation — disabling the output — is
the wrong one: it rearranges the desktop onto whatever monitors remain and kills the screencast of
the one being hidden, so the user would hide the screen by destroying the thing they were watching.
DDC happens **display-side**: the panel powers itself down over the I2C channel in the HDMI cable
while the GPU keeps scanning out. Measured: monitor dark, `card1-HDMI-A-1` still `connected enabled`,
both monitors still in Mutter's `GetCurrentState`, capture untouched.

**The trap, learned by blacking out the user's screen with no way back:** address the I2C **bus**,
never the display index. `ddcutil --display 1 setvcp D6 04` turns the monitor off and then
`--display 1` cannot turn it on again — with the panel down the monitor stops answering EDID
enumeration, so ddcutil reports `Display not found` and the only way back is the physical power
button. `--bus N` skips enumeration. The module therefore resolves a bus **once, while the display is
awake**, and caches it for the life of the process.

Restore is called on every path that ends a mirror session, from `orbitctl screen stealth off`, and
from the viewer's `onDestroy` — a monitor left dark by a crashed daemon is indistinguishable from a
dead monitor, and the recovery is a power button on a machine under a table.

`HIDE`/`SHOW` sits on the mirror viewer's chrome bar, one tap from the person who can see both
screens. 741 daemon tests pass.

---

## 2026-09-21 (late) — stealth covers the room's ears too

*"we need to have another stealth by muting audio or re routing it to phone."* Both, and they compose.

**`stealth on` now mutes the default sink as well as blanking the monitor.** The property that took
care was not the muting but the *unmuting*: stealth that unconditionally unmutes on the way out turns
"I had my laptop muted and hid the screen" into "my laptop started playing out loud in a room I am
not in" — the same failure the feature exists to prevent, just delayed. So it reads the mute state
first and only restores what it changed. Verified both ways:

| starting state | stealth on | stealth off |
|---|---|---|
| unmuted | muted, screen dark | unmuted, screen back |
| **already muted** | stays muted, screen dark | **stays muted**, screen back |

with `speakers were already muted; leaving the unmute to whoever muted them` in the log for the
second.

**The reroute half already worked, and I twice claimed otherwise.** `DeskAudioPlugin::start/stop`
looked uncalled, so this entry was going to say the feature was "built and stranded". It is not: the
D-Bus methods `AudioOutStart`/`AudioOutStop`/`AudioOutStatus` have always existed, and so has
`orbitctl audio-out on|off` (alias `speaker`). A duplicate D-Bus method and a duplicate CLI verb were
written and then removed. Checking for a caller by grepping one name is not checking.

**And one real risk was measured rather than assumed.** `audio-out` captures `@DEFAULT_MONITOR@`. In
classic PulseAudio, muting a sink *also* silenced its monitor — which would have made stealth mute
the room and the phone together, silently destroying the thing it was meant to preserve. On PipeWire
it does not: with a stream running, RMS across three samples while muted was 0.1935 / 0.1691 / 0.0555
against 0.0876 unmuted, while the phone kept confirming frames played. The spread is content, not
attenuation.

So the full shape, on a laptop lid-closed under a table: **`orbitctl screen stealth on`** — or HIDE
on the mirror's chrome — leaves the monitor dark and the room silent, and **`orbitctl audio-out on`**
puts the sound in the phone instead. They are separate switches on purpose: silence is always wanted,
whereas pushing audio to a phone costs its battery and its data and should be asked for.

---

## 2026-09-22 — the phone can ask for the sound, and a media card that outlived its laptop

### Audio rerouting, from the side that needs it

`deskaudio` was laptop-initiated: the laptop owns the sound, so it sent `op: start` and the phone
dialled the bulk plane back. Its inbound handler took three ops and all three were *reports* —
`progress`, `playing`, `stopped`. So the only ways to turn the feature on (`AudioOutStart`,
`orbitctl audio-out on`) were on the laptop, which is the wrong side for something whose user is by
definition not at the laptop.

Added `request` and `release` inbound, **deliberately not named `start`/`stop`** — those are the
outbound names this plugin already sends to the phone, and reusing them would make a packet's meaning
depend on which way it was travelling.

The control is a headphone toggle in the Home volume row, beside the mute button and the level: that
row is already where the laptop's sound is managed, so it needs no label. Verified both ways from the
phone — `streaming: true`, `phone said: playing`, then `the phone released this laptop's audio`.

Separate from stealth on purpose, as asked: hiding the screen should not conscript the phone's
battery and data without being asked.

### The volume keys no longer undo stealth

One press of the phone's volume keys unmuted a laptop that stealth had deliberately silenced, and
nothing on the phone showed it — the level rose and a room the user was not in started playing.

Neither half was wrong. `deskmedia` says so itself: *"`volume` command unmutes on the way past …
setting a level implies you want to hear it"* — true in every context that existed before stealth
did. `set_master_volume` now skips only the unmute while `stealth::hidden()`. The level still lands,
so it is right when the room is un-hidden. Checked in both directions: muted stays muted under
stealth, and an ordinary hand-muted sink still unmutes on a volume change.

### A media card that outlived the laptop behind it

Reported as: the laptop sleeps mid-track, the phone's media card stays, and *"the phone's volume key
[still drives] laptop media volume, instead of phone's even though no real player is being playing."*

`OrbitDeskMedia` publishes a **MediaSession on the phone** to be the laptop's remote, and that session
is what the volume keys bind to. Its `withdraw()` already did exactly the right thing and its comment
already named the symptom — *"an inactive session left registered keeps the phone offering the laptop
as a volume target for the keys"* — but it was reachable **one way only**: the laptop publishing a
state with no players. A laptop that suspends does not publish that state; it stops publishing at
all. The teardown had no route for the case that needed it most.

Two fixes, because they answer different failures:

* **`onLinkLost`** — the link going down now withdraws the remote. Verified: session count 2 → 0 with
  `link lost; withdrawing the laptop remote so the volume keys come back`.
* **A dismiss button on the card**, which was what was asked for and is worth keeping anyway: the
  automatic path depends on the link being *noticed* as down.

Dismiss took three passes to get right, and each failure was informative:

1. Withdraw only — the laptop republished within a second and the card came straight back.
2. Pause the player first, then withdraw — the card moved to the *next paused* player, because
   `pick` deliberately falls back to a paused one so a card survives a track ending.
3. Pause, withdraw, **and suppress paused players** until something is genuinely `Playing`. Dismiss
   has to mean slightly more than "withdraw": *I am not interested in paused players right now.*

Verified: dismiss takes the session 2 → 0, and resuming playback on the laptop brings it back to 2.
741 daemon tests pass.

## 2026-09-26 — audit: version control, credentials, and a doctor

A whole-project audit. The daemon came out well — 675 tests pass, three cosmetic Clippy warnings, and
twice something that looked like a gap (an unused `UserAction::Dismiss`, a hardcoded Barycentre token)
turned out on tracing to be handled carefully elsewhere. The findings were around it.

**Nothing was under version control.** Not the repository, and the hub's voice companion — about 3,000
lines of Python plus its systemd units — was not even in the repository: it existed only on the hub,
with six `.bak` files as its entire history. Now a local git repository with the hub code under
`hub/` as the source of truth (see `hub/README.md`), and the laptop scripts and wake-word tooling that
lived only in `~/.local/bin` and `~/orbit-references` under `tools/`. 12.3 GB of the 13 GB tree was
build output and is ignored. Local only, by decision; `SECRETS.md` records that history already holds
the Wi-Fi password in eleven places, so it must not be pushed without rotating it.

**Both ESPs took OTA firmware with the password `admin`.** Anyone on the Wi-Fi could reflash the LED
controller or the relay board, which switches mains. Both now read one shared 24-character password
from a gitignored `secrets.h` — shared deliberately, keeping the original reasoning that two different
passwords on one bench is how a board ends up unflashable — and a build without it fails rather than
falling back. Verified on both: `admin` is refused, the new one is accepted. The relay board was
checked before flashing: same `v1.6` source as it was running, and the Arduino that holds the relays is
reset only on demand, never at ESP boot; afterwards it still reported measured mains state.

**The voice decoder was being biased toward "everything off".** The hotword list includes the words
Whisper should prefer, and it contained `everything off` and `goodnight` — the most destructive command
the room has. The list does not just aid recognition, it makes the decoder likelier to *produce* those
words, and a repetition hallucination seeded by it was already in the logs:

```
"light, main light, lamp, fan speed, strip, ambient, lamp, fan speed, strip, ambient, ..."
```

One that ended on `everything off` would be two words, which the shape gate accepts as a command. Both
removed from the list, and `is_hotword_leak()` now drops a transcript that is mostly list entries
before any tier sees it — 3/3 leaks caught, 8/8 real commands untouched, including ones with commas.

**`tools/orbit-doctor`** checks all five systems in under a second and says in plain words what is
wrong and what to try. Every failure this week was diagnosed one query at a time; each is now one
line. Its first run found the LED controller at −83 dBm, past the −80 where it is recorded as
unreliable — which is the long-standing "OTA is a link lottery" note in `STATUS.md`.

Also today, recorded in their own entries: remote unlock after a long sleep (stale sockets surviving
resume), and "Yes, please" not confirming a proposal.

### Checked and left alone

* **Device addresses** `.111` / `.112` are hardcoded in seven places across four components. Fine while
  the router keeps its reservations; the doctor names the address as a suspect when a board vanishes.
* **58 Clippy findings**, 55 of them dead code. Hygiene, not bugs, and some are kept on purpose (as
  `AcGrid` was in #4).

## 2026-09-25 — the node has a face

A 0.96" SSD1306 on the C3 that already drives the strip. Animated eyes that stay on screen at all
times, with Orbit's replies scrolling once along a 12 px band at the bottom while the eyes look down
at them. Eyes widen when the wake word lands and blink once when the exchange ends.

### What made it possible was a partition, not a library

`docs/COMPANION.md` called this "the risky one" on a measurement of 29 KB free flash. Measured
properly:

```
baseline, no face                1,281,586 bytes
with Adafruit_GFX + SSD1306      1,313,032
default partition limit          1,310,720      -> overflows by 2,312 bytes
```

**Two kilobytes.** `PartitionScheme=min_spiffs` raises the app partition to 1,966,080 and keeps OTA;
the finished firmware is 1,337,756 — **68%, with 625 KB free**. It cannot be applied over the air,
which is what the USB session was for, and it is a one-off: everything after it goes OTA.

It also retires a standing warning. `GOTCHAS` said never to retry OTA to this board because a
half-written image bricks the room's LED controller — true when the image nearly filled a 1280 KB
slot. `min_spiffs` provides two 1920 KB slots, so a failed OTA writes to the spare and `otadata`
only switches on success. Demonstrated twice on the day: an OTA died mid-transfer with `Broken pipe`
and the node carried on at the same uptime and boot count, untouched.

### The eyes are drawn here rather than by a library, for one structural reason

FluxGarage RoboEyes was evaluated first and works — 30.7 KB, good animation. It was dropped because
its `drawEyes()` both clears the buffer and calls `display()` itself, so there is no seam in which to
composite a text row. Keeping eyes *and* text would mean blitting twice: 1024 bytes over I2C each
time, ~25 ms, 50 ms a frame. On a node whose loop refuses to call `delay()` because it would "add
latency to the pixel stream", that is not available. The face therefore also drops from 20 fps to
5 fps while pixels are streaming — choppy eyes during ambient playback are invisible, a stuttering
strip is not.

Drawing them directly also removed RoboEyes' `#define N 1` / `E` / `S` / `W`, which collide with
ArduinoJson's `template <typename T, size_t N>` and break `api.h` with errors that point at
ArduinoJson rather than at the cause.

### GPIO 8 is not free, whatever the firmware says

SDA went to GPIO 8 because the firmware leaves it unclaimed — the encoder, LED data and I2S mic take
0/1/3/4/5/6/7, and 9 is the download strapping pin. **On the C3 SuperMini, GPIO 8 carries the onboard
blue LED**, so its series resistor sits across the data line. The signature, and it took both halves
to read it:

```
boot probe at 0x3C    ACK       -> face reported true
rescan seconds later  nothing   -> bus dead under sustained traffic
onboard blue LED      flickers  -> I2C toggling GPIO 8
```

SDA moved to GPIO 2. "Free in the firmware" and "free on the board" are different claims, and this
entry exists because only the first was checked.

### A driver's begin() is not a presence check

`Adafruit_SSD1306::begin()` allocates its buffer, sends the init sequence and returns true. With
nothing wired the writes are NACKed and dropped and it **still returns true** — observed on this
board, reporting a working display into thin air, and reported onward to the hub as `"face":true`.
Replaced with an explicit address probe: a bare transmission, and `endTransmission() == 0` only if
something ACKed. `/api/face` also reports the first responding address on the whole 7-bit range, so
a panel strapped to an unexpected address can be told from an absent one.

### Wiring and control

```
VCC -> 3V3     SDA -> GPIO 2
GND -> GND     SCL -> GPIO 10
```

`GET /api/face?listen=1|0&say=<text>&mood=happy|tired|angry|default&test=1`. The hub drives it from a
single hook in `log()` rather than nine call sites, so every tier — wake ack, regex replies,
confirmation prompts, each streamed sentence from the model — reaches the face, and a new tier cannot
silently miss it. Fire-and-forget on a daemon thread with a 0.6 s timeout: a dead ESP on this exact
path once added six seconds to every reply.

Sleepy by two independent triggers: the clock (23:00–07:00, NTP-synced, and no opinion at all before
the first sync so it cannot mistake 1970 for midnight) and ten minutes of nothing. Either droops the
eyes; the wake word overrides both.

## 2026-09-25 — it answers to its own name

`orbit-wake` runs `hey_orbit` at threshold 0.95. Verified on hardware:

```
06:22:30  ready       wake: hey_orbit  threshold: 0.95
06:23:16  wake        score 0.997  -> "Yes?"
06:23:21  utterance   "How are you?"
06:23:23  answer      "I am just a digital assistant, functioning well."
```

The model recalled **0.21** when this started. What moved it was corpus size, not architecture and not
the recordings alone:

| | recall | fp/hour |
|---|---|---|
| 32 units, 10k corpus | 0.66 | 0.18 |
| 64 units, 10k corpus | 0.77 | 1.06 |
| 128 units, **30k corpus** | 0.894 | 2.57 |

Measured on **17 held-out takes recorded after training** — the only honest test, and the one that was
missing until the user recorded them:

```
threshold 0.50   88% recall   3.36 fp/hour
threshold 0.95   76% recall   0.71 fp/hour   <- deployed; hey_jarvis measures 0.71 on the same set
```

Held-out recall tracks training recall within 0-7 points, so the model generalises; an earlier worry
that the number was memorisation was unfounded and is retracted.

**Deployed knowing it misses about one try in four.** The user's call, made on those numbers. The two
held-out misses were rushed deliveries — 0.36 s of speech against 0.56 s for the ones it caught —
which is a usable thing to know: say it deliberately.

* `hey_orbit.onnx` + `hey_orbit.onnx.data` in `/opt/orbit-voice/models/`, verified on the hub to
  reproduce the laptop's scores exactly before the switch.
* Revert is one command; `orbit-wake.service.bak-jarvis` holds the previous unit verbatim.
* Raising the threshold to 0.97 costs 11 points of recall and drops false accepts to 0.27/hour, if it
  turns out to wake itself in this room.

Full measurements, the two mistakes made getting here, and the Colab-versus-laptop timings are in
`BACKLOG.md` §12.

## 2026-09-24 — wake detection restored: the room got louder than the calibration

`orbit-wake` had stopped detecting anything. The service was running, audio was arriving, and the
detector scored 0.000 on every frame. The model, the ffmpeg chain and the level were each measured
and cleared (0.998 through all three).

**The mixer had not drifted** — `Input Source`, `Headset Mic Boost` and `Capture` were all as
`HUB.md` documents. The room had. Floor at capture 45: **rms 1617 now against 94 when these settings
were calibrated**, about 25 dB louder. Both thresholds that were tuned to the quiet room stopped
working at once: the wake score for quietly-spoken speech fell to **0.247** (threshold 0.6), and
100% of frames read as speech, so every capture ran to the 8 s ceiling on room noise. Full
write-up with the measurements in `GOTCHAS.md`.

* **Capture gain 45 → 20.** Chosen by mixing the reference wake word into *real* current room noise
  and scoring it through the *real* filter — 0.247 at 45, 0.999 at 20. This deliberately contradicts
  `HUB.md`, which picked 45 for SNR; SNR is not the objective.
* **The speech gate is no longer a constant.** `ORBIT_SPEECH_RMS` was first raised 260 → 400, and
  that lasted about ten minutes: the noise source stopped, the floor fell to 10, and a gate set for
  the loud room heard nothing — `spoke: false`, every capture running to the 8 s ceiling with an
  empty transcript. The gate is now `max(3 x floor, SPEECH_MIN)`, where the floor is the 20th
  percentile of frame energy over 30 s, sampled only while not capturing so the user's own speech
  cannot raise the bar against them. `/health` publishes `noise_floor` and `speech_thr`.
* **Capture gain 20 → 28 and `SPEECH_MIN` 170 → 60.** At 20 in the now-quiet room, speech peaked at
  7% of full scale and no frame ever reached the gate, so nothing ended a capture early and
  `"turn on the night light"` transcribed as `"do another mid-light"`. 28 was the measured middle
  (0.997 on quiet speech even in the loud room); 60 stops `SPEECH_MIN` from masking the adaptive part
  entirely when the room is quiet.
* **`/opt/orbit-voice/mic-setup.sh`** (new), run as `ExecStartPre`, asserts `Input Source`,
  `Headset Mic Boost` and `Capture` on every start, with the reasoning for each inline.
* **`/health` gains `recent_rms_var` / `mic_var_10m` / `mic_live`** — level *movement* over ten
  minutes rather than loudness. A five-second window was tried and rejected: an empty room is as flat
  as a dead input over that span.

### Corrections to this entry

An earlier version of this entry, and of the `GOTCHAS.md` section, claimed the codec `Input Source`
had flipped from `Headphone Mic` to `Headset Mic`. **That was wrong and is retracted.** `Headset Mic`
is correct and always was, as `HUB.md` line 871 already recorded; `Headphone Mic` is the 3-pole
retask that reads dead. The false conclusion came from one bad measurement — a capture taken 0.4 s
after the service released the card, which reads ~35 dB low. Reverted, and the settle time is now
documented in `GOTCHAS.md`.

### Confirmed on hardware

```
08:56:51  wake       score 0.784  -> "Haan?"
08:57:03  utterance  "Can you do another mid-light?"  -> proposed: dimmer -> "Shall I make it dimmer?"
```

Wake, transcription, the classifier and the confirmation prompt all worked, but that capture still
ran the full 8 s with `spoke: false`. After the gain and `SPEECH_MIN` changes above:

```
08:59:22  wake       score 0.88 -> "Hanji?"
08:59:28  utterance  "can you turn on the main light?"  secs=2.56  spoke=true
                     -> main light on -> {"ok":true,"on":true} -> "Light on"
08:59:31  followup
08:59:33  utterance  "what time is it?"                 secs=1.36  spoke=true
                     -> "It's 8:59 in the morning"
```

`spoke: true` and captures of **2.56 s and 1.36 s** instead of the 8 s ceiling — the gate is finally
seeing speech, so a capture ends when the sentence does. A command reached the relay and was
confirmed, the follow-up window carried a second turn with no wake word, and a conversational
question was answered. Both halves of the companion — control and conversation — in one exchange.

---

## 2026-09-26 — the phone app, felt rather than read: settings, haptics, a gliding bar, a flying cover

From the audit's UI pass. The user's four choices: **real settings with diagnostics tucked away**,
**room changes pushed instantly** (daemon side, committed earlier as `ad76ab7`), **shared-element media
card + haptics + gliding progress bar** (not predictive back), and **match the background** in the
camera band. All verified on the SM-A176B by screenshot and, for the two motions, by screen recording
read frame by frame.

* **Camera band.** The window now extends into the cutout (`SHORT_EDGES`), the root paints the app's
  surface there, and the content is padded by exactly `WindowInsets.displayCutout`. The band that read
  as a black bar the app forgot to paint is `#17151B` (sampled at the top edge); nothing is drawn under
  the lens, which was the original reason for not claiming it.
* **Settings** (`ui/Settings.kt`) replaces the old diagnostic page (`PairingScreen` + `StatusSection`,
  "Phase 1 pairing check", `OK`/`NEEDS`/`CANNOT` in monospace). Four cards — Laptop, Use with the
  laptop, Privacy, Permissions — plus **About this phone**, collapsed, holding the device id, the
  fingerprint, the battery calibration and every "limits worth knowing" paragraph. Nothing was
  dropped: every button is a row or a panel, and a missing grant still prints its literal Settings path.
  The pairing flow opens by default only when nothing is paired. The webcam's Stop appears only while
  the camera is live (a volatile flag, polled once a second while the tab is composed); mirroring's
  Stop stays, because that service idles on purpose to keep Android's capture consent.
* **Haptics** (`ui/Haptics.kt`): `TOGGLE_ON`/`TOGGLE_OFF` on the light and fan cards, `SEGMENT_TICK`
  on fan speed, dimmer steps and AC buttons, `CONFIRM` on Sleep. Platform constants, not Compose's
  two-member `HapticFeedbackType`; fired on the tap, not on the ESP's confirmation 150–400 ms later.
* **Gliding playhead bar.** Extrapolated per frame from the last tick (capped 1.25 s ahead), drawn in
  `drawBehind` so it recomposes nothing; the figures still step. `Motion.kt`'s rule records the
  exception. Measured: the fill's end now advances a pixel every ~330 ms instead of ~3 px once a second.
* **The cover flies from Home to Media** (`ui/ArtFlight.kt`) when the now-playing card is tapped. Not
  `SharedTransitionLayout`: Home and Media are neighbouring pager pages, not destinations that replace
  each other. An overlay draws the cover between the two tiles' live positions.

**Two wrong first versions of the flight, both caught on the recording.** The cover took off 100 px
below Home's tile — exactly this phone's cutout inset — because the overlay was created with the flight
and measured its own origin a frame late. Then it shrank toward the top-left corner mid-slide, because
`boundsInRoot()` clips: Media's tile, still off the pager's edge, reported an empty rect at the origin.
Fixed by keeping the overlay's container always composed and using unclipped position + size. Both are
in GOTCHAS.

Smaller: clipboard rows no longer print the copied text as its own "source" (Gmail and Samsung's
keyboard put the text in `ClipData`'s label); task ids `(T5)…(T9)` gone from permission names;
"not implemented" and a jargon trackpad caveat reworded.

---

## 2026-09-28 — laptop Do Not Disturb from the phone, and a mirror screen you can type into

Built with the phone away from the laptop, so **built and tested, not installed**: the APK and
`daemon/target/release/orbitd` are ready, neither is deployed.

* **Laptop DND** (`daemon/src/plugin/dnd.rs`, `ui/LaptopDnd.kt`, a row on Home's laptop card). It is
  GNOME's own switch — `show-banners` inverted — so the extension's tile, GNOME's calendar popover and
  the phone all show one state. Pushed from `gsettings monitor`, set with an explicit on/off only.
* **Mirror joystick**: the centre of the stick was a mode button that swallowed every touch starting
  there — which is where the knob is. A centre touch is now a drag once it moves and a mode tap only if
  it lifts in place. The mode toast also named PAN "scroll"; fixed.
* **Floating trackpad and keyboard** on the mirror screen, reusing `TrackpadPad` so every gesture rule
  and the critical key path come with it. Opened from a column above the stick.

**Found on the way: the laptop battery never pushed a change.** `battery.rs` has a 30 s change loop in
`Plugin::start`, and its doc promises the charger reaches the phone immediately — but the registry never
calls `start`, so the phone only learned the charge when its link came up. Started from `main.rs` now,
beside the DND watcher, which has the same need.

**#74 re-read and mostly closed without code.** Two of its three "manifest defects" were wrong: sending
uses share-sheet URI grants (no storage permission), and nothing scans Bluetooth. Declaring them would
have been asking for access nothing uses. BACKLOG §74 has the detail.

### 2026-09-30 — installed, DND verified; a pin on the Super+V picker

The 2026-09-28 APK and daemon are installed. **DND verified both ways on the real devices:** the phone's
row set `show-banners` to false on the laptop, and `gsettings set … true` on the laptop turned the
phone's chip back to *Showing* within ~1.5 s, through the monitor push. The laptop was left as found.

*"does my super key plus v pop up doesnt have a pin button?"* — it did not. Pinning existed only in the
panel's clipboard menu; the picker showed a star on pinned rows and nothing to set one. Every picker row
now ends in a star (filled when pinned, faint otherwise); a click on it pins, `P` pins the focused row,
and the popup stays open and keeps focus on the entry. The star is a plain icon hit-tested inside the
row's own `activate`, not an `St.Button`: GNOME 50 rows activate through a `Clutter.ClickGesture`, and
a second gesture inside the row would race it — a pin that also picked and closed the popup. Build
`2026-09-30T08:50-picker-pin`, installed, **needs a logout**.

The mirror screen's new panels were then checked on the phone against a live stream: the floating
trackpad renders with its handle, scroll strip and click zones clear of the stick; the keyboard panel
sits on the phone's keyboard with the whole laptop picture letterboxed above it and the bar and stick
out of the way. ↵ was enlarged after it read as a stray mark at 14 sp. The first attempt waited 82 s
for its first frame — laptop-side, pre-existing, now BACKLOG §17a.

### 2026-09-30 (later) — the mirror no longer stalls behind a fullscreen video

The 82 s wait was the user's fullscreen YouTube, as they pointed out. Laptop→phone mirroring used
`RecordMonitor`, and Mutter's `meta-stream-source-monitor.c` shows why that goes silent: a scanned-out
fullscreen frame is recorded only in the pre-paint hook and only for DMA-BUF streams, and our pipeline
takes plain `video/x-raw`. The strip had already been moved to `RecordArea` for exactly this on
2026-08-25; the mirror had not. It now records the monitor's area, keeps the pointer bound to the
connector, and falls back to the monitor only if Mutter reports no rectangle. Verified live against a
fullscreen video: first frame ~2 s, ~1.1 Mbps sustained, where it previously delivered nothing.
