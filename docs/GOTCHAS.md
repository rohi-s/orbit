# ORBIT — GOTCHAS AND HARD-WON DETAIL

- **A pushed state needs a timeout; a polled one never did — and swapping one for the other silently
  inherits that debt.** Call state moved from `dumpsys telephony.registry` over ADB to the phone's
  pushed audio mode, which is what took the USB cable out of the feature. An ADB read is true when it
  is taken. A push is true when it was *sent*, so a lost end-of-call — link drop, app killed, screen
  lock — leaves the laptop with the volume down, the players paused and the bubble up, and nothing
  that will ever undo it. `~/orbit-references/gsconnect/src/service/plugins/telephony.js` is the
  cautionary example rather than the model here: `isCancel` arrives or it does not, `_restoreMediaState()`
  runs or it does not, and there is no timeout in the file. Every pushed report in `plugin/call.rs`
  now carries an expiry (`report_is_live`) and an expired one is **forgotten**, not ignored — the
  restore runs and the phone is asked again. The general rule: the moment a fact stops being pulled,
  it needs an age, a horizon, and something that unwinds whatever it was holding.
- **A "stuck state" guard written against the state itself becomes the bug it was guarding against.**
  `plugin/call.rs` suppresses a `ringing` report arriving during a call, because a VoIP call's
  notification re-reports the ring for the whole call and letting it walk the phase backwards would
  hand the volume back 90 s into a live call. Written against `phase` alone, that guard meant a phase
  left stuck at in-call by one lost `MODE_NORMAL` swallowed **every subsequent ring** — silently, for
  the rest of the day. It has to be written against the report's *clock*: an expired in-call report is
  an echo of nothing. Cosmetic while the phase only fed `duck_status`; a dead feature once the phase
  became the state every UI reads.
- **`MODE_RINGTONE` is a true report of a noisy phone and a false gate for `KEYCODE_HEADSETHOOK`.**
  The audio mode sees WhatsApp and Meet, which is exactly why it is the right primary state source —
  and exactly why it must not be the gate for a media key. With nothing *telephony*-ringing,
  `KEYCODE_HEADSETHOOK` is a media button that can redial the last number, so a ringing WhatsApp call
  gating it would be a phone call to whoever you rang last. `act` and the cable half of `silence`
  therefore still read `mCallState` freshly over the same cable they are about to send the key down.
  The distinction to hold on to: the layered state is what Orbit *believes and shows*; `mCallState` is
  what it *acts on* when it is about to press something physical-feeling.
- **A probe that cries wolf trains the user to ignore warnings.** `plugin::call::probe` reported
  Degraded whenever the ADB cable was out — true when written, a lie the moment the audio mode became
  a complete route to the call. The first replacement still reported Degraded for "cable present, no
  session yet", which is the normal state for the first few seconds of *every* daemon start, so it put
  a `WARN` in the journal at every boot for a condition that fixes itself. Both directions matter:
  a probe must be re-read when the thing it describes changes, and a transient startup condition is
  not a degradation.
- **`READ_PHONE_STATE` would make Orbit's call detection *narrower*, not wider.**
  `TelephonyCallback.onCallStateChanged` describes cellular calls only, so WhatsApp, Signal and Meet
  all read as idle — which is most of the calls that actually arrive here, and is precisely why
  GSConnect misses them. The audio mode sees all of them with no permission at all. The one thing the
  permission would add is certainty about *which kind* of call it is, needed only because
  `TelecomManager.acceptRingingCall()` owns a cellular call and not a WhatsApp one; the notification's
  package (`is_dialer`) answers that with a benign failure mode — an unrecognised dialer just means the
  app's own working buttons are used — and no runtime prompt. Reaching for the telephony API here is
  the intuitive move and the wrong one.
- **`cargo build` in the background, then `cat`ting the output file, is not the same as waiting for
  it.** Paid for immediately after this change: the output file was empty, `ls` showed a binary with a
  plausible timestamp, so `install` shipped the *previous* release build and `orbitctl call status`
  kept printing the old text. The tell was `strings ~/.local/bin/orbitd | grep <a new string>`
  returning the old one — worth doing routinely after installing, since a stale daemon behaves exactly
  like a change that did not work. Note also that `cargo test --bin X` does not rebuild the binary, so
  a green test run is no evidence at all about what is installed.

- **A score of 1.0 from `match_intent` did not mean a perfect match.** The `TIE_PREFERENCE` path
  resolved a tie by calling `synthesise()`, which hardcodes `score: 1.0` — honest for the
  natural-language tier it was written for, a lie on a fuzzy two-of-three match resolved by preference.
  Everything downstream believed it, including `STREAM_TRUST_SCORE = 0.9`, so a *guess about which
  light* fired a mains relay with no Whisper check. Caught by running 21 real journal transcripts
  through `VoiceMatch` and noticing that **every one** came back at 1.0: a fuzzy matcher that never
  reports anything but 1.0 is not measuring, and the gate built on it was a no-op. Fixed by carrying the
  real score through the tie. Structural reason it hid so well: the relay intents have three anchor
  groups, so a degraded transcript lands on two of three, which either ties with its sibling (same
  action → fabricated 1.0) or refuses outright (different action → "ambiguous") — there is almost no
  route to a reported score strictly between 0.6 and 1.0.
- **`distance("lite", "nite") == 1`, so "lite" cannot be added to a light group unless that intent also
  owns "nite".** Adding the homophone "lite" to every `["light", "lamp", …]` group looks free and is
  not: `lights.off` and `query.light` do not own "nite", so they gain a fuzzy route from it, and "nite
  off" then scores 1.0 for `lights.off` against 0.67 for `relay.night.off` — a mis-transcribed *night
  light* command releases the LED strip instead. In the two night intents the `spoken_for` rule contains
  it completely, because "nite" is an exact anchor of the group above and an exact match always wins.
  Written, measured, reverted; "lite" now lives only in the night intents.
- **"night light" elides into one word and both recognisers write "nightly".** Measured from Vosk on
  real speech: "in you turn on the night nightly". It is in the *light* group, never the night group —
  `distance("nightly", "night") == 2` against a five-letter target is what stops one token satisfying
  two concepts, the same trap as `light`/`night` itself.
- **The INMP441 across the room delivers speech at 1.7% of full scale and needs 14-17x of digital
  gain.** Measured twice with `orbitctl mic record`, agreeing to 0.1 dB: peak 3.4-3.5%, noise floor
  0.4-0.5%, **nothing clipped**. Under-driven by more than an order of magnitude, not overdriven — so
  the gain is amplifying the room along with the voice, and gain applied at the microphone would be
  strictly better than anything the daemon can do afterwards. Clipping is the only one of the three
  faults that no amount of downstream processing can undo, and it is the one fault this microphone does
  not have.
- **A bigger streaming model is not a better streaming model.** `vosk-model-en-us-0.22-lgraph` (205 MB
  on disk) decodes at **3.03x realtime** against the 40 MB small model's 0.64x on identical audio — 4.7x
  the cost — for one transcription improvement in five files and no improvement at all on real room
  audio. Memory was affordable (465 MB against 200 MB peak RSS); speed was disqualifying. Streaming is
  fast *only* because the decoder keeps up with the speaker; above 1.0x RTF the final result arrives
  after the speech ends by however far it fell behind, and at 3x a 4 s command lands ~8 s late, four
  times worse than the Whisper fallback it exists to avoid. Measure RTF before accepting any streaming
  model, with `tools/orbit-asr-compare.py`.
- **Vosk emits no punctuation and no capitals, so `is_question()` loses its strongest signal on the fast
  path.** A trailing "?" is checked first and is simply absent from every streamed transcript; only the
  first-word test survives. It covers "is…", "what…", "how…", but not "can you turn on the beam
  light?" — which Whisper refuses as a question and Vosk reads as a command. Not currently a bug (the
  command reading is what the speaker wanted), but the two engines genuinely disagree about the same
  sentence for a reason that has nothing to do with acoustics.
- **`orbitctl mic record` is the one place a recording is deliberately kept.** Everywhere else in the
  voice path a WAV exists only long enough to be transcribed. "The accuracy dropped" cannot be answered
  from a log — the first question is whether the recogniser is bad or the audio is, and only an ear
  settles that. The files are written to predictable paths, their location is printed rather than
  hidden, and they are deleted after playing unless `--keep` is passed.
- **`pw-record --target=<sink>.monitor` captures pure silence** — it connects, reports nothing
  wrong, and produces zeros forever. Measured side by side on the same playing tone: `parec` peaked
  at 22931, `pw-record` at exactly 0. The monitor name is a PulseAudio-compat construct; in PipeWire
  the monitor is a *port* of the sink node, not a node of its own, and `--target` neither resolves it
  nor errors. Use `parec --device=@DEFAULT_MONITOR@`, which also follows the current output when
  headphones or HDMI are plugged in.
- **A pipe handed from an async parent to a child arrives non-blocking.** Tokio sets `O_NONBLOCK` on
  pipes it owns, and `dup` shares *file status flags*, so the child inherits it. A Python child doing
  `stdin.read(n)` then returned empty immediately and exited inside 400 ms — indistinguishable from
  the producer having failed. Let the child own its own subprocess instead of relaying a descriptor.
- **`parec` on a monitor blocks during silence rather than emitting zeros**, because the sink
  suspends when nothing plays. Useful once known, and it means a reader must not treat a long
  blocking read as end-of-stream — but a *short* read on a pipe is normal and must not be either.
- **An automatic gain control must have an absolute floor.** Without one it adapts down to the noise
  floor during a silent passage, and because a noise floor is roughly flat across frequency, the next
  chunk normalises three near-equal bands to 1.0 each. The lights went **full white on silence**.
- **Do not overturn a measured finding without running the control.** RECON recorded that WLED's
  HTTP API is unavailable while HyperHDR streams. A quick probe got 12/15 responses and I wrote the
  finding off as refuted, in four files. The controlled A/B minutes later: **0/15 while streaming,
  14/15 with it stopped, 83% vs 0% ping loss.** The original was right; the refuting sample was a
  lucky window. Measure both arms before contradicting the record.

Everything in this file cost real debugging time at least once. It was split out of
`docs/archive/TASKS.md` on 18 Aug 2026 so that the task board could be a plain status list, because a
board nobody can skim is a board nobody reads.

**Read the relevant section before touching that area.** Most entries describe a failure that
produced a clean log and a plausible-looking result, which is exactly the kind you cannot find
by looking harder at the symptom.

---

## Arming the AVR bridge is a one-way door on a 5 V Pro Mini

Cost a dead Arduino on 2026-08-27: power light on, no serial heartbeat, deaf to every relay command, and
no way back except a USB cable.

`avrBridgeStart()` sends `{"bootloader":1337}`, which `ARDUINO_v1.6` answers by jumping into its boot
section. That is the OTA mechanism and it works. What does not work is the way back. From
`avrbridge.h`'s own comment, written when it was built:

> Pulse the reset line anyway. Harmless if D2 is unwired, and **ineffective on a 5 V Pro Mini through the
> DTR capacitor** (measured: it can only reach 1.7 V, above the reset threshold).

So on this hardware the sequence is: arm the bridge → the Arduino leaves its sketch → and nothing the
ESP can do brings it back. Either the upload completes, or the board needs a cable. An upload that starts
and does not finish is worse still: a partially written flash survives power cycles, which is what
distinguishes it from a bootloader that is merely sitting there.

**Diagnosing it, in the order that pays:**

* `GET /api/state` on the ESP says `no state received from the Arduino yet` — but that same message
  appears for a broken return wire, so it does not localise the fault.
* The sketch emits `{"st":{…}}` every `STATE_HEARTBEAT_MS` (5 s) at 9600. **Silence for ten seconds on a
  directly attached adapter is the diagnostic** — it means the sketch is not running, rather than that
  the ESP cannot hear it.
* `avrdude` reporting `not in sync: resp=0x00` is *zeros*, not silence. Zeros point at wiring (TX/RX
  not crossed, or no common ground); a genuine timeout with no bytes at all points at the board.
* The pin-13 LED proves nothing either way: the sketch uses it for a 150 ms glow on an event, not as a
  heartbeat. "Only the power light is on" is the normal resting state.
* Also worth knowing while diagnosing: an open Arduino IDE **holds `/dev/ttyUSB0`**, and a second reader
  gets `Device or resource busy` — or, if the IDE opened it first, simply zero bytes.

**EEPROM is not a candidate and it is worth saying so**, because it is the first guess. The Arduino
sketch references EEPROM **zero** times; all 37 references are in the *NodeMCU* sketch, a different chip.
Nothing was ever written to the Pro Mini's EEPROM, so nothing could wear out — and EEPROM wear corrupts
stored data rather than stopping a program from executing.

**The fix that is not being taken.** A transistor pull-down on D2 would make reset work on an Arduino
running any firmware, including one too broken to answer a serial command — which is exactly this case.
The user has declined the hardware change (2026-08-27), so **the bridge remains a one-way door and must
only be armed with a USB cable within reach.**


## Holding a modifier on the laptop turns on Slow Keys

The worst bug of 2026-08-27, because it broke a device Orbit does not own: *"even my keyboard connected
physiclly is affetctrd and types only when i keep pressing the key for a second."*

GNOME arms a set of keyboard accessibility **shortcuts** by default —
`org.gnome.desktop.a11y.keyboard enable` is `true` on this install — and one of them is *hold Shift for
eight seconds to enable Slow Keys*. Slow Keys then requires every key to be held for
`slowkeys-delay` (300 ms here) before it registers, on **every** keyboard attached to the machine.

The full-screen keyboard latched modifiers by really pressing them and leaving them down, because that
is what a latch means on the trackpad, where Ctrl+drag needs it. But a latch is a *UI state*: it sits
there for as long as someone takes to decide what to type. Measured during testing: Shift held for well
over eight seconds while screenshots were taken, and the laptop switched Slow Keys on.

**The rule this gives: never hold a modifier on the far end across user think-time.** Latch as intent on
the near side, and apply it atomically per keystroke — modifiers down, key, modifiers up, in one burst.
`TrackpadPad.tapKeyWithMods` does that, and skips any modifier the pad is genuinely holding so the two
mechanisms compose rather than fight.

Verified after the fix: a latch held **14 seconds**, `SHIFT+A` delivered correctly, plain `a` after
release, and `slowkeys-enable` still `false`.

Worth knowing while diagnosing anything like this: the symptom appears on the *physical* keyboard, which
points away from the phone entirely. `gsettings get org.gnome.desktop.a11y.keyboard slowkeys-enable` is
the one-line check, and `stickykeys-enable` and `bouncekeys-enable` have their own hold-to-enable
shortcuts worth checking at the same time.


## Disposing `TrackpadPad` silently swallows every keystroke

`TrackpadPad.onAttachedToWindow` starts the `drain` coroutine that is the **only consumer** of its
`critical` channel; `onDetachedFromWindow` cancels it. So anything that removes the pad from composition
— an early `return` in `PadSurface`, a rotation that recreates the activity, a screen that replaces it —
leaves `criticalSend` queueing into a channel nothing reads.

It is silent in the worst way: `criticalSend` counts a successful `trySend` as **sent**, so the status
line and the counters agree that it worked. And motion takes a different path (`OrbitBus.offer` straight
from the UI thread) and keeps working, so the symptom is *"the pointer works but nothing clicks"* rather
than *"input is broken"*.

The file's own comment records this happening once during the extraction from `TrackpadActivity`. It
happened again on 2026-08-27 when the full-screen keyboard was added with an early return. **Anything
that wants the pad's send path must keep the pad composed and attached.**

## A Compose `Popup` is not a way to cover the window

Tried for the full-screen keyboard, which lives inside a Scaffold page and needed to cover the
navigation rail. A Popup draws in its own window — but that window is **wrap-content**, so
`Modifier.fillMaxSize()` inside one resolves against unbounded constraints and collapses to nothing. The
result is the worst kind of failure to diagnose: the composable is alive, its `DisposableEffect` has run
and is holding the landscape orientation it requested, and it renders zero pixels. Sizing the content
explicitly from `LocalConfiguration` did not help either.

The working pattern in this app is the one the full-screen pad already uses: a flag in `Shell.kt` that
composes the screen **instead of** the Scaffold.

## Restoring `requestedOrientation` does not restore the orientation

`SCREEN_ORIENTATION_UNSPECIFIED` means "the system decides", and with auto-rotate off the system's
decision is to leave the phone exactly where it is. So a screen that forced landscape and then restored
the previous *requested* value on exit leaves the phone sideways — the setting is back, the rotation is
not.

Forcing the concrete orientation on exit and then releasing it after the rotation settles (~700 ms) is
what actually works. Both steps are required: forcing without releasing locks the whole app, releasing
without forcing does nothing.


## `wled.reachable` means "frames can be sent", not "the strip is there"

Reported 2026-08-27 from the office: the desktop popup's strip light was **green** while the strip was on
another network entirely — and the phone, sitting next to it, correctly showed the same strip as
unreachable. Two surfaces disagreeing is what made it findable.

`Wled::status()` sets `reachable: addressable`, where addressable is a resolution check. Its own comment
says why — *"Still reachable if the name resolves: the UDP path does not need this endpoint"* — and for
the realtime path that is a fair thing to know. But UDP is fire-and-forget: sending never fails because
nobody is listening, so the field is true for **any address that resolves**, with nothing behind it.

It is worse than merely uninformative on a foreign network. `ORBIT_WLED` pins a private address
(`192.168.1.30`), and a private address that exists on someone else's LAN is not the strip.

The struct now carries **`answered`**, which is the only field in it that means a device replied, and
anything drawing an indicator must use that. `reachable` keeps its meaning for the streaming path.

The general shape, and this is the third time it has cost something here: **a boolean named for a
conclusion, computed from weaker evidence.** `MirrorStatus` had no `running` field and a `granted` count
that answered a different question; `AudioOutStatus.streaming` is false whenever nothing is playing. When
a status field is about to drive a light, check what it is actually measured from — and if a nearby field
already reports the honest answer, prefer it to inference.


## GSConnect left a systemd unit behind, respawning every five seconds

Found 2026-08-27 while checking whether anything needed attention. The GSConnect *extension* directory
was gone, but three activation points for it were not:

* `~/.config/systemd/user/org.gnome.Shell.Extensions.GSConnect.service`, wanted by
  `graphical-session.target`
* `~/.local/share/dbus-1/services/org.gnome.Shell.Extensions.GSConnect.service`
* `~/.config/autostart/gsconnect.desktop`

The unit was stuck in `activating (auto-restart)`, spawning `gjs` against a `daemon.js` that does not
exist, roughly every five seconds — **31,967 log lines this boot, 88 unit restarts**. Not harmful, and
not free either: a process spawn plus a log write, forever, on a machine whose whole point is to have
replaced that program.

Worth knowing generally: **removing a GNOME extension does not remove its systemd unit, its D-Bus
activation file, or its autostart entry.** An extension that ships a background service leaves three
things behind, and each will happily keep trying on its own.

All three were renamed with a `.orbit-disabled` suffix rather than deleted, and copies kept, so
reinstalling GSConnect remains a matter of renaming them back.


## A "set" button that cannot replace what is already set

The phone's screen-guard passphrase could be set exactly once and then never changed, and the failure was
silent enough to look like the *other* side being broken.

`OrbitScreenGuard.setPassphrase(ctx, current, new)` refuses to replace an existing passphrase unless
given the current one — which is right. The screen calling it always passed `current = null`. So after
the first time, every press returned *"a passphrase is already set; give the current one to change it"*
into a `bodySmall` line under the buttons.

What that produced: type a new passphrase, press Set, believe it took, then give that passphrase to the
laptop and watch the laptop be told the answer is wrong. **The old passphrase was still in force.** The
phone was correct at every step; the button had lied. Reported 2026-08-26 as *"i set it once in phone,
and press set? … but it says wrong?"* — and the confusion was entirely the UI's fault.

Two general points fell out of it:

* **A refusal rendered smaller than the thing it refuses will be missed.** These notes are now
  `bodyMedium`, because each one is either a confirmation or a reason.
* **Buttons that need a secret must say *which* secret.** That screen has two passphrase fields — this
  phone's and the laptop's — and the Allow/Block buttons were reading the field the user had typed a
  *replacement* into, so changing the passphrase and allowing the laptop could not both work from one
  press.

Also worth knowing when diagnosing this: the phone backs off after 3 failed attempts, so repeated tries
get slower and a genuine rejection is logged as `failures=N delay_ms=M` on the phone, and
`the phone refused … reason=the passphrase answer was wrong` in the laptop's journal. Seeing `failures=4`
is how it became clear the user's own attempts had already failed the same way.


## A hover hint that changes the layout is a flicker loop

Reported 2026-08-26 as *"makign infinite glitch"*, and it is a shape worth recognising rather than a
one-off bug.

A description row was shown on hover and hidden otherwise. Showing it grew the menu, which pushed every
control below it down, which slid the hovered button out from under the pointer, which hid the row, which
pulled the button back under the pointer — flickering for as long as the cursor sat perfectly still. The
pointer never moved; the *layout* moved under it.

**Any hover affordance that changes the size of the thing it is anchored inside will do this.** The fix
is to make the reveal free of layout: reserve the space permanently and change only the text.

**Reserving the height is not enough, and the loop came back once for exactly this reason.** A long hint
grew the label's *natural width*; GNOME menus size themselves to their content, so the popup widened, and
a wider popup moves the buttons **horizontally** out from under the pointer just as effectively as a
taller one moves them down. Both dimensions have to be pinned: a fixed `width` in CSS, `line_wrap_mode`
so text wraps inside it instead of demanding more, `ellipsize` as the backstop, and a character cap so
the reserved height is enough in practice. Four things, one guarantee — the geometry of the menu must not
be a function of what the pointer is over.

Same trap applies to tooltips that resize a row, expanders that grow above the thing that opened them,
and any `visible = hover` on an actor that participates in layout.

## Orbit's own media echo comes back as a phone session

Orbit publishes the **laptop's** media to the phone as a media session, so the phone can control this
machine. That means reading the phone's sessions back includes this laptop's own playback, wearing
Orbit's name: `package: dev.orbit.companion`, artist `"… · on your laptop"`.

Harmless until something merges both sources into one list, at which point every laptop track appears
twice — once as itself and once as its own reflection. Filter on the **package**, not on the artist
suffix: the suffix is a label somebody may reword, the package is what the thing is.


## Mutter refuses screencast while the screen is locked — and the message names nothing

`org.freedesktop.DBus.Error.Failed: Session creation inhibited` from `CreateSession` has exactly one
source in Mutter: `meta_remote_access_controller_inhibit_remote_access`, whose documentation reads
*"Inhibits remote access sessions from being created and running. **Any active remote access session will
be terminated.**"* GNOME calls it when the lock shield goes up.

Two consequences that are easy to attribute to something else:

* **A resume cannot start a capture.** With `org.gnome.desktop.screensaver lock-enabled true` and
  `lock-delay 0` — the default here — the session locks the instant the machine wakes, so anything that
  tries to record a monitor in the first seconds after resume is refused. Measured 2026-08-26: three
  attempts at +3 s, +6 s and +9 s, all refused, while the log claimed the network was still coming up.
* **A plain lock kills a live capture.** Screen-following dies every time the screen locks. In the
  journal it looks like `the screen grabber exited … reason=None`, which reads like a crash.

The fix is HyperHDR's: watch `org.gnome.ScreenSaver`'s `ActiveChanged` on the **session** bus separately
from sleep, and rebuild a few seconds after the screen comes back. HyperHDR's own failure string says why
it exists — *"COULD NOT REGISTER MONITOR STATE HANDLER NEEDED BY, FOR EXAMPLE, PIPEWIRE GRABBER (WHICH
WONT WORK AS A SERVICE)"*.

## An automatic action must not write to the store that records what the user asked for

The sharpest bug of 2026-08-26, and it disabled a working recovery mechanism rather than breaking
anything directly.

Turning the strip off for a suspend was done with `LightsPlugin::apply_source(…, "off")` — the correct
call for a *person* selecting "off", and exactly the wrong one for a machine acting on their behalf,
because it persists intent: `ambient.json` to `{"enabled": false}`, `lights.json` to `{"wanted": "off"}`.

`main.rs` already runs a 20-second supervisor that restarts the ambient engine whenever the persisted
preference says lighting is wanted and nothing is running. Its own comment: *"the persisted preference is
the authority … so supervision can never fight the user."* Writing `enabled: false` made a sleeping
laptop indistinguishable from a user switching the lighting off, so supervision correctly stood down —
and the three refused resume attempts became the only recovery there was.

Verified by fault injection after the fix: killing the `gst-launch-1.0` grabber outright, the engine was
back **11.4 s** later with no help from anything else.

The general rule: separate *what the user wants* from *what is currently true*, and let only the user
write the first one. Anything that turns something off temporarily must leave the wish alone, or it
silently revokes both the setting and every recovery path keyed on it.


## Known traps (all cost real time already)

- **zbus** default features pull `async-process`, whose SIGCHLD handler makes
  `tokio::process` hang forever. Must be `default-features = false, features = ["tokio"]`.
  Check with `cargo tree | grep async-process` → must be empty.
- **rustls 0.23** panics at *first handshake* if >1 crypto provider is enabled. Explicit
  `ring::default_provider().install_default()` at startup.
- **AndroidKeyStore** keys need `DIGEST_NONE` or Conscrypt cannot sign TLS
  CertificateVerify — fails as `InvalidKeyException` *after* offering the cert.
- **Mutter screencast**: never put `framerate` in caps (must stay `0/1`). Display scale
  1.25 means a 1920×40 request yields a 2400×50 buffer.
- **`ping` output**: `, pipe N` suffix breaks naive rtt parsing.
- **Own broadcasts** come back on every interface — filter self by device id.
- **Screenshot D-Bus** is access-denied; use `RecordArea` (see `/tmp/grab.py` pattern).
- **CHANGED JS NEEDS A LOGOUT, not `disable && enable`.** Believed otherwise for two
  sessions; measured false on 18 Aug 2026. gnome-shell started 11:29, new files were written
  12:31–13:18, and after several disable/enable cycles the Shell was still running the module
  it imported at 11:29 — a `log()` added to `enable()` never appeared anywhere in either
  journal, and `_onAvailability` never fired, while the *old* code's 10-second poll kept
  running the whole time. disable/enable re-instantiates the extension class from the
  already-imported module; it does not re-import the file. Wayland has no in-place Shell
  restart, so it is a logout.
  **This is the entire explanation for T1.** "Files in sync, daemon correct, journal clean,
  extension reloaded, still not registered" was never a bug — the edited code was never
  executed. `extension.js` now logs a `BUILD_STAMP` at `enable()` and
  `tools/install-extension.sh` warns when the running Shell does not report the stamp it
  just deployed.
- Adding a **gschema key** needs `glib-compile-schemas` and a recopy, or `enable()` throws on
  the first `get_boolean`.
- **No backticks anywhere in `lib/daemon.js`'s introspection XML** — it is a template
  literal, and a backtick inside silently terminates the string. `node --check` does not
  catch it, because the result is still valid JavaScript, just not the string you meant.
- **`cmd | tail` reports tail's exit status, not the command's.** An Android build that
  failed with `gradle: command not found` was read as success because the pipeline exited 0.
  Use `${PIPESTATUS[0]}`, and grep for `BUILD SUCCESSFUL` rather than trusting an exit code.
- **`busctl monitor | grep | sort` loses buffered output when `timeout` kills it.** Made the
  Shell look like it was not calling the daemon at all when it was. Redirect to a file, then
  filter.
- **`TcpStream::connect` on a bare IP fails with "invalid socket address".** The ESP host
  constant was `192.168.1.20` with no port, so the client could never connect — and the
  error reads like a network fault, which is how it was misdiagnosed once. `normalise_host`
  now appends `:80`. A real unreachable device says `No route to host` instead; the two
  messages are worth telling apart.
- **The listening side sends its `identity` BEFORE it knows which plane a connection is**,
  because it writes first and reads second. So a bulk opener reads `identity` first and
  `bulk_accept` second. Parsing the accept from the wrong line makes a working stream look
  like a refusal with no reason — exactly how it first presented.
- **Python `BufferedReader.read(n)` blocks until it has all n bytes.** Reading 32 KiB from a
  low-bitrate H.264 pipe took ~6 s, so nothing was sent inside the test window and the framing
  looked broken. Use `read1(n)`, which returns whatever one syscall gives.
- **A stray `gst-launch` holding `/dev/video9` breaks everything downstream** with
  `Device '/dev/video9' is not a output device` — which does not mention the real cause. With
  `exclusive_caps=1` the device advertises *Video Output* while idle and flips once a producer
  attaches, so a second producer sees no output capability. The daemon's pipelines use
  `kill_on_drop`; anything started by hand needs killing by real PID, and note that
  `setsid cmd &` makes `$!` the wrapper, so `kill $!` leaves the child running.
- **A byte counter that only updates at stream end is useless.** `bytes=0` on a working stream
  is indistinguishable from a broken one; the counter is now written as data flows.
- **`pkill -f <pattern>` matches the very shell running it** (exit 143/144). Bitten twice
  now. Kill by port owner (`ss -ltnp`) or `pkill -x <exact-name>`, never by `-f`.
- **The toolchain is one directory deeper than it looks:**
  `JAVA_HOME=$HOME/.local/jdk/jdk-21.0.12+8` and
  `PATH=$HOME/.local/gradle/gradle-8.9/bin:...`. The system JDK is 25, which Gradle 8.9
  rejects outright — that is why Temurin 21 is installed.
- **Android 10+ forbids background clipboard reads.** Only the focused app or the default IME
  may read it, so phone→laptop clipboard capture cannot work from a service. Not a
  permission, not a bug to route around. Orbit captures on its own activity's resume and
  states the limitation; the share sheet is the general answer.
- **Packet dispatch must be ordered.** It used to `tokio::spawn` per packet, which is
  invisible for battery/clipboard and fatal for file transfer: chunks hashed out of order
  give a file that is byte-correct on disk and fails sha256 for no discoverable reason.
  `Dispatch` is now an awaited async fn.
- **Plugin state must be re-probed on query.** Probed only at registration, `plugin-cost`
  still said "no phone has reported yet" with the report sitting in memory. A stale reason
  is worse than none — it sends people looking in the wrong place.
- **One instance of each plugin.** The registry constructing its own while `main.rs` held
  another gave two separate clipboard histories; the extension pushed into one and the UI
  read the other, which looked exactly like capture silently not working. Hence
  `plugin::Shared`.
- **`f32` for a displayed figure** serialises as `0.2199999988079071` even after rounding.
  `PluginCost::phone_ma` is `f64` purely so the cost table is readable.
- **`tools/orbit-test-peer.py` is the second implementation.** The loopback self-test
  cannot catch a symmetric bug because both ends are the same code — that is how the
  asymmetric handshake survived Phase 1. Run `./tools/orbit-test-peer.py hostile` after
  touching file transfer; it caught an unbounded `.part` leak.

---

# Verification evidence and Phase 5 findings

**T22 verification:** the synthetic peer streamed real H.264 over the bulk plane; the daemon
decoded it and wrote 720×1600 YUYV into `/dev/video9`; a *separate* `v4l2src` consumer read a
frame back out and it was the live ball pattern, not a stale buffer. That is the whole chain a
browser or Zoom would use.

**T24 verification:** `RecordMonitor("eDP-1")` produced the real desktop at 1920x1080, and
`RecordVirtual` produced a genuinely new monitor at exactly 720x1600 — both encoded, sent over
the bulk plane, and decoded to a PNG by an independent consumer. Back-to-back alternating runs
all succeed.

**Three more, from wiring up the real phone:**

5. **The daemon never announced on its own.** Discovery only worked because a human kept running
   `orbitctl announce`. A phone whose service had been killed — the normal case per §3.4 — had no
   way back. Now announces every 60 s, and the broadcast carries a **slim** identity (no
   capability manifest): ~24 KiB/hour instead of ~120, and it stops shouting this machine's
   hardware inventory across the LAN. The full manifest still travels over TLS, where §3.1 wants
   it and where it is paid for once per connection.
6. **Waiting for a broadcast is the wrong way to find a paired laptop.** Reconnection took a full
   announce interval — measured at ~60 s. The phone now remembers the last address and tries it
   first, falling back to an announcement only if it fails: **~3 s**. Safe because the remembered
   peer must already be pinned, and the handshake still verifies the pin.
7. **`waylandsink` has no `title` property**, so passing one made gst reject the entire pipeline,
   exit, and close its stdin — which the daemon reported as the pipeline refusing a frame. Worse,
   gst calls this `WARNING: erroneous pipeline`, and the stderr classifier only escalated lines
   containing `ERROR`, so **the single most consequential failure was logged at debug**. Now
   matching `erroneous pipeline`, `no property` and `no element` too, and using `gtkwaylandsink`,
   which also gives a real decorated window rather than a bare surface.

8. **`MediaProjection.registerCallback(cb, null)` crashes the process.** A null Handler is not
   "use a sensible default" — it makes MediaProjection construct one on the *calling* thread, and
   from a `Dispatchers.IO` worker that throws `Can't create handler inside thread ... that has not
   called Looper.prepare()`. Pass `Handler(Looper.getMainLooper())`.
   The compounding mistake was mine: an uncaught throw in the mirror service killed the whole
   process, taking `OrbitService` with it — so a mirroring bug also dropped the control link,
   notifications and clipboard, and presented as "the app crashed" rather than "mirroring failed".
   The service body is now wrapped so it stops itself with a stated reason instead.
   Audited the rest afterwards: `OrbitMedia` already passes an explicit Handler on its own thread,
   `OrbitClipboard` posts to the main looper, and `createVirtualDisplay(..., null, null)` is safe
   because a null callback means no Handler is constructed at all.

9. **Budget capture resolution by total pixels, not by the longest edge.** Capping the long edge
   at 1080 scaled this 720x1600 panel down to 486x1080 — a third of the resolution discarded for
   no reason, since Phase 0 measured the device sustaining 30 fps at exactly 720x1600. The real
   constraint is encoder throughput per frame, which is a pixel count; 1920x1080 = 2.07 MP is the
   ceiling, and 720x1600 = 1.15 MP now passes through untouched. Caught only by reading the
   dimensions off `orbitctl streams` — the picture looked perfectly fine.

**Four Phase 5 findings that only a decoded frame could reveal.** Every one produced a clean log
and a stream that looked like it was working:

1. **`add-borders=true` does not letterbox against a caps filter that pins both width and
   height** — `vapostproc` scales to fill, so a landscape desktop became an unreadable column.
2. **Pinning only the height is worse.** With no pixel-aspect information GStreamer derived a
   width of **32**, giving a 32x1080 sliver. Physical monitors are now encoded **natively** with
   no size caps at all; the phone knows its own screen and does the fit. Bitrate is set on the
   encoder, so a larger frame costs quality, not bandwidth.
3. **Mutter emits `PipeWireStreamAdded` before the node can accept an output format.** A consumer
   connecting immediately gets `error set output format: -22` (virtual) or `Internal data stream
   error` (physical) — neither mentions timing. Every manual test that worked happened to have
   seconds of delay; every daemon attempt had milliseconds. Fixed with a 700 ms settle plus one
   bounded retry.
4. **`v4l2loopback` with `exclusive_caps=1` advertises *Video Output* while idle** and flips once
   a producer attaches, so a second producer sees no output capability and fails with
   `is not a output device`.

**T23 notes.** Off by default, because it is the one feature that takes control rather than
moving information. Verified: disabled → 9 events sent, 9 refused, 0 applied; enabled → 6 applied
and 3 refused, the three being a bogus op, over-length text, and `scroll steps=0` which *Mutter*
rejects. Rate limiter confirmed at 500/s with a real single-process burst (775 accepted, 25
refused) — an earlier attempt using 700 separate `busctl` calls proved nothing, because the
process spawn cost spread them over several seconds.

Three RemoteDesktop details worth keeping:

- **Keysyms, never keycodes.** `keyd` remaps below the compositor; injection happens above it. So
  a keycode injected for a key keyd remaps produces a *different* result from pressing that key.
  Silent, and only for the affected keys. The wire protocol offers no keycode op at all.
- **Absolute pointer and touch need a ScreenCast session associated via
  `remote-desktop-session-id`.** Without it only relative motion, buttons, scroll and keys work.
- **Do not `Start` the associated ScreenCast session.** Starting the RemoteDesktop session starts
  it. Calling it directly fails with `Must be started from remote desktop session`, which does
  not suggest that the fix is to do less.

**A unit test caught a real framing bug the end-to-end tests could not.** `next_unit_start` used
to take a `from` offset and was called with `1` — but a 4-byte Annex-B start code *contains* a
3-byte one at offset 1, so it matched immediately, drained one byte, and emitted one-byte
"frames". Invisible in practice because the receiver's `h264parse` re-frames the byte stream
regardless of where it was chopped; the only symptom was the frame count (136 frames for 1166
bytes). Decoding pictures would never have revealed it.

**Why video does not ride the control session:** base64 in newline-JSON costs 33% (measured at
33.6% on a real 4 MB transfer). A 6 Mbps stream would become 8 Mbps on a ~13 Mbps link. See
`docs/PROTOCOL.md` → *The bulk plane*.

## Verified: `parec --device=@DEFAULT_MONITOR@` follows the default sink

The ambient visualiser's comment claimed this, and unverified comments have been wrong here before.
Tested directly: started `parec` on `@DEFAULT_MONITOR@`, created a null sink, made it the default.
`pactl list source-outputs` showed parec move from **source 50 to source 1141** with no restart.

So Bluetooth headphones connecting mid-session do not break the audio-reactive lighting. Worth knowing
because the alternative — resolve-once — would have shown lights going dark while music played, which
would have been diagnosed as a mic or FFT bug.

# Lessons from bugs whose symptom pointed elsewhere

Each of these cost time because the obvious suspect was not the cause.

## A long blind `delay()` while connected hides link death

`OrbitService` slept `delay(HEARTBEAT_MS)` — five minutes — between heartbeats while it held a
connection. The retry logic around it was correct and well tested; it simply was not reached, because
nothing examined the socket during the sleep. A link that died one second into the window stayed dead
for the remaining 299.

The symptom pointed somewhere else entirely. "Does not recover after a network change" reads like a
discovery or reconnect bug, and there was even a plausible recent suspect (a slimmer announcement
payload that might have broken parsing). That suspect was disproved by poisoning the phone's
remembered address to an unreachable one: the announcement fallback recovered by itself in ~30s.

The lesson: when a loop holds a resource, the sleep interval is also the **detection latency** for
that resource dying. Sleep in slices and check, or subscribe to an event. Recovery went from up to
five minutes to a measured ~4 seconds.

Related: `ConnectivityManager.registerDefaultNetworkCallback` needs only `ACCESS_NETWORK_STATE`,
which was already declared — the fix cost no new permission.

## A silent success is indistinguishable from a failure

Scans were written to `~/Downloads/Orbit/` with no notification. When a scan did not arrive, there was
no way to tell that from a scan that arrived fine and was never mentioned — and the first assumption
was a transfer bug. The notification infrastructure was already built and sitting right there.

If a feature produces a file the user did not ask for by path, saying so is part of the feature.

## Recognising text and then discarding it

`orbit-scan.py` built the PDF with PIL from the cleaned image, then ran OCR separately for a word
count. Both steps worked, so every test passed — and the delivered PDF had no text layer, which
`pdftotext` returning empty made obvious only once someone checked. Tesseract can emit the PDF
itself, with the text embedded, from the same pass.

Two details when doing it: tesseract sizes the page as pixels/DPI, so if you hand it an **upscaled**
copy (as this does, because OCR degrades badly below ~150 DPI) the DPI must be scaled by the same
factor or the page shrinks. And a fixed DPI is arbitrary for a photo crop — deriving it so the long
edge is A4 height keeps a 900px scan and a 12 MP scan on the same page.

## PIL's `truetype()` fallback can invalidate a test rather than fail it

A test image was generated with `try: ImageFont.truetype(path) except: load_default()`. The font path
did not exist on Fedora, so the text rendered in a tiny bitmap font — and the scanner correctly
reported `words=0`, which looked like an OCR regression. Ten minutes went into the scanner before the
image itself was suspected.

`fc-match -f '%{file}\n' sans-serif` gives a path that exists. In test fixtures, let a missing
dependency raise: a fixture that silently degrades produces a *wrong test*, which is worse than no
test.

## Averaging across FFT bands hides narrow-band content

The audio visualiser mapped three bands to red, green and blue by taking the **mean** magnitude in
each band. The bands are 20-250, 250-2000 and 2000-16000 Hz, which at 2048 samples is 11, 82 and 650
bins. A mean therefore divides a tone's energy by the width of the band containing it, and a pure tone
in the treble band is averaged against 649 empty bins.

Measured on a 6 kHz tone: band mean **0.9**, band peak **52.5**. A 58x under-reading, entirely an
artefact of the metric. The visible symptom was that the lights looked red no matter what played,
which reads like a colour-mapping or white-balance problem rather than a normalisation one.

Compare bands by the mean of their loudest few bins. That is width-independent, and unlike a bare peak
it cannot be driven by one noisy bin.

## `parec` delivers nothing while the sink is idle — not silence

Measured: 73 chunks covering **3.4 seconds of audio across 5.4 seconds of wall time**, median
inter-chunk gap 0 ms, maximum gap **2002 ms**. Audio arrives in bursts, and idle periods produce no
data at all.

So any loop shaped `read a chunk → update → repeat` stops updating when playback stops. For a
visualiser that means the lights freeze on the last colour instead of fading, which looks like a
smoothing bug. Give the read a timeout and treat the timeout as silence.

The corollary for output rate: a nominal "25 updates/second" is a ceiling, not a rate. Measured
10/s idle (set by the read timeout) and 12-21/s while playing, because a burst can deliver several
chunks inside one emit window and they collapse into one frame.

## HyperHDR accepts an image it then silently ignores

`{"command":"image"}` with a 2x1 image returns `success: true` and changes nothing — the LEDs go on
showing the screen grabber. At 4 px wide it is applied but the internal rescale bleeds the halves
together (`(22,233,22)` where `(0,255,0)` was sent). From 8 px wide it is exact.

Verify LED output by reading it back rather than trusting the acknowledgement:
`{"command":"ledcolors","subcommand":"ledstream-start"}` streams the actual per-LED values, which is
how all of the above was established. Raw RGB is rejected outright with `Unsupported image`; it loads
images through Qt, so BMP works and needs no encoder dependency.

## `cargo build` says nothing about what is on your PATH

A field was added to `orbitctl`, the build succeeded, and the new output did not appear. The natural
conclusion was that the daemon was not sending it. In fact `command -v orbitctl` resolved to
`~/.local/bin/orbitctl`, **eight hours old**; the fresh binary was sitting in `target/release`
unused. The daemon looked current only because it happened to be launched by explicit path.

This is the same shape as the stale-APK mistake and the extension-needs-a-logout one: a successful
build step misread as a deployed artefact. `tools/install-daemon.sh` now installs both binaries and
`cmp`s them against what PATH resolves to, failing if they differ.

## Android will not let a background service read the clipboard

Since Android 10 (API 29) `ClipboardManager.getPrimaryClip` returns nothing unless the calling app has
focus or is the default input method. A foreground *service* does not count — the notification does not
give the app focus.

So "watch the phone's clipboard and sync it" cannot work as a background feature, and no amount of
permission-granting changes that. Text sync from the phone happens when the app is in the foreground;
images go through a share. Worth knowing before it is filed as a bug against the sync loop.

## A phone photo is not the shape it says it is

Phone cameras store the sensor's framing and add an EXIF orientation tag saying how to turn it. The
scans off this phone are 4000x3000 with orientation 6 — really 3000x4000 portrait. `Image.open()` does
not apply the tag.

The failure is not a visibly sideways image, which would be obvious. It is that the *corner detector
succeeds*: it finds a beautiful landscape page, warps it, and returns a confident, correct-looking,
sideways scan. `ImageOps.exif_transpose` on every read, in one helper, and let stored coordinates mean
"upright original pixels" so the question can never be asked twice.

## Concurrent processes appending to one JSON file lose all but one write

Pages of a document are sent as they are photographed, so four transfers complete at nearly the same
moment and four separate `orbit-doc.py add` processes each did load → append → save on `meta.json`.
All four read `pages: []`. The draft ended up with **one** page while four notifications each said
"1 page received".

An in-process mutex would not have been enough: `orbitctl doc set` is a different process again and can
run while a page is landing. The fix is `flock` held across the whole read-modify-write cycle. If two
processes can touch a file, the lock belongs in the file, not in one of the processes.

## OCR confidence is worth reading before trusting OCR output

Tesseract returns text for anything, including cursive handwriting, and that text is fluent-looking
nonsense: `"Poo fr29-e Lo SMe j /2o vice"`. Its `tsv` output carries a per-word confidence, and the
separation is not subtle — mean **37.0** on a page of handwritten notes against **95.9** on a printed
page.

So a text layer is embedded only above a confidence floor. Embedding low-confidence text is actively
worse than embedding none: the document advertises itself as searchable, searches for its real contents
fail, and the garbage silently contaminates anything that copies text out of the PDF.

## A foreground service can stop while its process keeps running

Found on the office network, and it is the worst failure shape in the project so far. The app's process
had been alive for over an hour, the notification listener was bound and working — and `OrbitService`,
which owns the link, was **not running**. No session on the laptop, no error anywhere, and nothing on
the phone to look at, because a service that is not running posts no notification. Everything sent in
that state goes nowhere silently.

`dumpsys activity services <pkg>` listed only the listener. `START_STICKY` does not help: it covers the
*process* dying, not the service being stopped under a living process. The per-iteration `catch` in the
main loop does not help either, because the loop was never reached.

What fixed it is choosing the right watchdog. A `NotificationListenerService` is bound by the system and
rebound after a kill, which is precisely why it was still alive, and being a listener it is also an
exempt caller for starting a foreground service from the background. So the listener polls a flag and
restarts the service. Measured: force-stopping the whole app, the system rebound the listener and the
link was back **~5 s later with no user action**.

The cause of the original stop is still unknown — logcat had rotated — and Samsung battery management is
only a guess, so the restart count and downtime are now recorded to turn the next occurrence into
evidence rather than another guess.

## A fixed discovery interval is a fixed outage after every network change

The daemon announced every 60 s regardless of state, so a phone that had just changed network could not
find the laptop for up to a minute. Measured on a real move between networks: the phone waited ~46 s,
then connected **3 s** after a manual `orbitctl announce`. The mechanism was never broken; the cadence
was.

The interval now follows whether anyone is connected — 5 s with no session, 60 s with one. The fast rate
applies exactly when nothing is working, and costs a few hundred bytes of LAN broadcast that the phone's
radio was already listening for. Same move, now ~3 s.

## `am startservice` cannot start a service you correctly did not export

Testing the phone's "finish the document" path from the shell fails with
`Requires permission not exported from uid`. That is the service being properly private, and exporting
it to make a test convenient would be trading a real security property for test tooling.

The right split is to drive the far side from the synthetic peer — which verified the daemon's handler,
the notification and the PDF — and leave only the on-device tap for a human. A test that requires
weakening the product is a test that is measuring the wrong thing.

## The daemon had the same half-open blindness as the phone

Fixed on the phone earlier, then found in the daemon in exactly the same shape. `read_line` on a dead
TCP connection blocks for ever — no FIN, no RST, no error — so the session stayed in the map and looked
healthy. Measured: `session open` logged at 11:08:40, its `session closed` not until **12:27**. For 78
minutes everything addressed to that phone went into a socket nobody would ever read.

Worse, `Sessions::insert` *overwrote* the map entry for a device without closing the old session, so
every reconnect leaked a socket and its writer task. Three established connections to one phone were
observed, two of them corpses.

Three separate fixes, all the same principle — nothing waits for ever:

* Each session records the time of the last packet **received**, probes a quiet peer with a Ping, and is
  torn down after 45 s of total silence.
* `insert` closes the session it displaces. A device has one link by definition.
* The TLS handshake and the identity read each have a 15 s deadline. A peer that opens TCP and says
  nothing used to hold a task for ever — verified against the fix by connecting and staying silent:
  dropped after exactly 15.0 s.

The teardown also checks it is still the registered session before removing itself from the map. A
superseded session evicting its own replacement would leave a live socket with no session — the same
silent hole, reintroduced from the other direction.

## Cancellation safety decides where a timeout can go

The obvious fix for a blocking read is to wrap it in `timeout`. But `AsyncBufReadExt::read_line` is not
cancellation-safe: dropping the future mid-line can lose buffered bytes, so a timeout that fires during
normal traffic would silently corrupt the stream.

So liveness lives in a separate task that decides *whether* to kill, and the read loop selects on a
kill signal. Cancellation then only ever happens when the session is being torn down anyway, where a
lost partial line does not matter. `Notify::notify_one` rather than `notify_waiters`, because the former
stores a permit — a kill issued while the read loop is busy must not be dropped.

## A full resync re-announced every notification the user had already seen

Reported from real use: "every time a connection is made it shows all the notifications again". The
phone resends its whole shade on reconnect, which is correct — our view is stale after a gap. The bug
was on this side: `replaces_id` was looked up in an **in-memory** map, so after a daemon restart every
resynced notification was posted as brand new. Since these bubbles are posted with no expiry, they were
still sitting in the tray, and the user's entire notification history was re-announced.

Now a hash of what was shown is persisted, and an unchanged notification is not re-posted at all.
Controlled A/B across a daemon restart: **0** `Notify` calls with the record present, **10** with it
deleted.

Two details that stop the fix becoming a worse bug. The record stores the notification server's D-Bus
owner name: when gnome-shell restarts it takes a new name and its tray is empty, so stored ids are
meaningless and everything must be shown once more — skipping would *lose* notifications rather than
merely duplicate them. And `close()` forgets the record, so a repeated reminder with identical text is
not mistaken for one already on screen.

## `android:noHistory` made the whole document-scan flow dead code

This is the answer to "I scanned a document and nothing arrived", repeated over a whole day of
debugging in the wrong place.

`ScanActivity` was declared `android:noHistory="true"`. That attribute finishes an activity as soon as
it stops being visible, and Android documents that `onActivityResult` is **never** delivered to such an
activity when the activity it launched returns a result. The camera is opaque and fullscreen, so the
activity was destroyed the moment the viewfinder appeared.

The photo still landed in `Pictures/Orbit`, because the MediaStore row is created in `onCreate` *before*
the camera launches. Everything after that — queueing, the offer, the transfer — never ran. Which matches
the evidence exactly: photos present on the phone, outgoing queue empty, no `queueing` log line, no
session-ended line. It also made the process-death recovery unreachable, because the activity was not
being recreated at all; it was being finished.

The lesson is not about this attribute. It is that every plausible explanation was downstream: a
transfer bug, a permission, a link drop, a `purpose` mismatch. The one measurement that would have found
it on day one was "does `onActivityResult` run at all", and it was never taken because the flow *looked*
like it was working up to the point where the photo appeared in the gallery.

## Reviewing your own new code finds much less than a second reader does

Seven plugins were written in one session and reviewed only by their author. Three independent read-only
reviews then found, among others: a UTF-8 byte-slice panic reachable from any command whose output
exceeds 4 KiB and contains a multi-byte character; a `timeout` whose doc comment claimed it killed the
process while `wait_with_output` had already consumed the child, so nothing was killed; a Stop button
that stopped the notification and the volume but not the sound, because the alert loop never consulted
the state; and a `get`-then-`remove` on a session map with an `.await` between them, which let a session
delete its own replacement and leave a live socket with no session and no way to self-heal.

None of these were subtle once pointed at. All of them survived the author reading the code twice.

## OTA to the Orbit Node is unreliable, and the failure looks like your fault

Measured 2026-08-23 while pushing a one-constant change. The **first** OTA of the day succeeded; the next
**seven** attempts all failed, with no code difference between them.

The link is why, and it is measurable rather than a hunch:

```
ping 192.168.1.105 -c 6  ->  16.7% packet loss, rtt avg 85ms, max 410ms, mdev 162ms
```

That is the same flakiness `docs/WORK_IN_PROGRESS.md` records for this strip ("roughly one request in three
stalls", LAN ping peaking at 1055 ms). A 1.27 MB upload over it is marginal, so whether a flash lands is
close to a coin toss.

**Read the failure mode correctly, because two of the three look like success and one looks like a crash:**

| espota says | What actually happened |
|---|---|
| `Unexpected response from device: '992'` | **Succeeded.** The device rebooted before sending its final ack. |
| `[Errno 104] Connection reset by peer` at the very end | Ambiguous — check the uptime. |
| `[Errno 32] Broken pipe` mid-upload | **Failed.** The device closed the socket. |

**The only reliable check is `uptime` in `/json/info`.** A small value means the new build booted; a value
that kept growing means the old one is still running. Never trust espota's exit message. ArduinoOTA only
commits after a full verify, so a failed upload is safe — the running firmware is untouched.

**Things that help, in the order worth trying:**

1. **Stop the realtime stream first.** `orbitctl ambient off`. The engine sends ~20 UDP frames/sec at this
   device and that alone was enough to starve an upload — the failure was immediate and repeatable while it
   ran. Remember to put it back afterwards.
2. **Background the phone app.** Its Lights screen polls room state every 2 s while it is open, which
   reaches this device through the daemon.
3. **Raise espota's socket timeouts.** They are hardcoded at 10 s and 30 s, which is short against 410 ms
   RTT spikes. Copy `espota.py` out of the toolchain and edit the copy — do not patch the installed one.
   This did *not* fix it here, so it is third on the list, not first.

**What did not help and is worth not re-trying:** none of the above made the seven attempts land. The
honest conclusion is that this is a link-quality lottery, and the fix is either a better AP position or
doing firmware changes by USB while the board is accessible. Batch cosmetic firmware changes rather than
pushing them one at a time.

## A 3.3V ESP cannot reset a 5V Pro Mini through the DTR capacitor

Measured 2026-08-23, and it cost a wrong instruction to the user before it was understood. The advice
"wire NodeMCU D2 to the Pro Mini's DTR pin, the on-board 100 nF is already there" is **correct for a 3.3V
Pro Mini and wrong for a 5V one.**

The arithmetic, which is the whole story. A capacitor holds its voltage across a transition, so
`V_reset = V_esp + V_cap`. With the ESP pin idling at 3.3V and RESET pulled to 5V by the board's 10 kΩ:

```
steady state:  V_cap = 5.0 - 3.3 = 1.7 V
ESP drives 0:  V_reset = 0 + 1.7 = 1.7 V      <-- as low as it can ever go
```

The ATmega328P datasheet gives `V_RST` as **0.2 VCC min, 0.9 VCC max** — so at VCC = 5 V a reset is only
*guaranteed* below 1.0 V, and *guaranteed not* above 4.5 V. **1.7 V sits in the indeterminate band**, which
is exactly the behaviour observed: the pulse fires, the endpoint reports success, and the Arduino carries
on running. No software change can fix it — 3.3 V is the largest negative step the pin can produce, so
there is no pulse shape, pre-charge or pulse train that reaches below 1.7 V.

With a 5 V USB-serial adapter the same circuit works, because its DTR swings the full 5 V: `V_cap` is 0 in
steady state and driving DTR to 0 takes RESET to 0 V. That is why every FTDI-style adapter resets it fine
and an ESP does not.

**Distinguishing this from a bad solder joint** matters, because the observable is identical (nothing
happens). Multimeter, continuity between NodeMCU D2 and the Arduino's DTR pin: continuous means the wire is
good and this note is your problem; open means fix the wire first.

**Two fixes, both hardware:**

1. **A transistor pull-down on RESET** (preferred). ESP GPIO → 1 kΩ → NPN base, collector → Arduino RESET,
   emitter → GND. Or an N-channel MOSFET, gate/drain/source likewise. RESET is pulled to ~0.2 V, well below
   threshold, and **the ESP pin never touches the 5 V node at all** — which also retires the original
   concern that made DTR attractive (ESP8266 GPIOs are not 5 V tolerant, 3.6 V absolute max). Connect to
   **RESET**, not DTR; the coupling capacitor stops being part of the story.
2. **Drive DTR through a 3.3 V → 5 V level-shifter channel.** This board already has a shifter for the
   Arduino-TX-to-NodeMCU-RX path; a spare channel gives DTR a full 5 V swing and the existing on-board
   capacitor then works as designed.

**What was already proven working, so do not re-debug it:** the bridge itself. With `avrBridge?on=1` and a
TCP connect, `to_arduino: 2` and `to_client: 13` — bytes move in both directions over `Serial2` (TX, D5)
and `stateSerial` (RX, D1). The 13 bytes coming back were garbage (`0xE0`…), which is itself the
confirmation that the Arduino was still running its **sketch at 9600** while the bridge listened at 57600.
Reset is the only missing piece.

### And do not create a third SoftwareSerial instance

The first v1.6 build made `SoftwareSerial avrSerial(D1, D5)` alongside the existing `Serial2(D6, D5)` and
`stateSerial(D1, -1)`, calling `end()` on those two first. It crashed the board with `Exception` the instant
avrdude connected — `boots` went 30 → 31. EspSoftwareSerial permits several instances but a new one
claiming a pin another instance holds an ISR on does not survive `end()` cleanly.

The fix is to create nothing: re-`begin()` the two existing instances at the bootloader baud, TX through
`Serial2` and RX through `stateSerial`, then put both back to 9600. Fewer parts, no pin owned twice, and
verified not to crash (`boots` held at 32 across a connect).

- **HyperHDR averages screen regions in *linear light*, and averaging the gamma-encoded bytes
  instead is a real, large error — not a stylistic choice.** `ImageColorAveraging::calcMulticolorForLeds`
  decodes every pixel through the sRGB EOTF into a 16-bit table, sums in `uint_fast64_t`, divides
  once, and hands back linear floats. Byte 128 is 21.4% of full light, not 50%, so an arithmetic mean
  of encoded bytes is not the average colour of a region under any definition. Measured: a region half
  pure red and half black gives `(127, 0, 0)` in gamma space and `(188, 0, 0)` in linear — a third of
  the brightness thrown away, on every region containing any dark area, which is nearly all of them.
  Orbit's `ScreenGrid::mean` did exactly this until 2026-08-25 and it was the main cause of "the
  colours are not rich enough".
- **HyperHDR's `imageToLedMappingType` has four enum values and only two code paths.**
  `ImageToLedManager::mappingTypeToInt` returns 1 for `"unicolor_mean"` and **0 for everything else** —
  `"multicolor_mean"`, `"advanced"` and `"weighted"` are the same function. So there is no
  dominant-colour reduction, no histogram, no quantisation and no saturation weighting anywhere in
  HyperHDR, and `"advanced"` in a config is just the default string `mappingTypeToStr` prints. Do not
  go looking for the clever algorithm; the quality is in the linear averaging and the output curve.
- **Read HyperHDR's shipped schema defaults before treating a value in `hyperhdr.db` as a user
  preference.** Its config rows are written out in full at first run, so every key looks deliberate.
  Checked against `sources/base/schema/schema-*.json`, *every* value in this machine's `color`,
  `smoothing` and `blackborderdetector` rows was the shipped default — gamma 1.5, saturationGain 1,
  luminanceGain 1, backlightThreshold 0.0039, `time_ms` 150, and `blackborderdetector.enable`
  **false**. Only `ledConfig` (the LED-layout wizard) and `device` (the strip's host) were ever
  touched. The useful conclusion is the opposite of the obvious one: the look the user liked came from
  HyperHDR's defaults, so reproducing the defaults is the whole job.
- **`blackborderdetector` ships *disabled* in HyperHDR 22, and linear averaging does not substitute
  for it.** Both facts matter and they point the same way. Measured on a synthetic 2.39:1 letterbox
  over 16:9: the bars are 314 px deep and the top band is 15% of 1080 = 162 px, so the band lies
  *entirely inside the bar* and reduces to black under every arithmetic — linear averaging changed the
  top LEDs by 0 counts. Averaging only helps regions that *mix* black with content. So letterboxed
  video darkens the top and bottom of the strip, that is what HyperHDR did too, and border detection
  is the only thing that would change it.
- **`GetCurrentState`'s `is-builtin` is the way to tell a laptop panel from an external display; the
  connector name is not.** `eDP-`/`LVDS-`/`DSI-` are internal and `HDMI-`/`DP-` usually are not, but
  `DP-` is how some laptops expose their own panel, so a prefix list is a thing to keep updating for
  ever. Mutter already answers it. Read it with an explicit `Value::Bool` / `Value::Value(Bool)` match
  rather than `bool::try_from`: `a{sv}` values arrive at either nesting depth, and a wrong-typed read
  of a D-Bus value returns `None`, not an error — so the failure mode is *every* monitor silently
  reported as external and a preference that quietly stops applying. Verified live on 2026-08-25:
  `eDP-1 builtin:true active:false`, `HDMI-1 builtin:false active:true primary:true`.
- **A logical monitor's `primary` flag is the wrong question for bias lighting.** The strip is behind
  one physical screen, and "primary" follows where the user put their windows. The two agree only
  because a shut lid leaves one logical monitor which is primary by default — so ordering by primary
  looks correct indefinitely and breaks the moment the lid opens or a dock appears. `mirror_order`
  (primary first, for "show me your screen") and `screen_capture_order` (external first, for "which
  screen is the strip behind") are deliberately two functions over one probe.
- **`pkill -f '.local/bin/orbitd'` kills the shell that ran it.** The pattern matches the invoking
  shell's own command line, which contains the string. Cost a killed daemon and a confusing exit code
  144 on 2026-08-25. The service is `orbit-daemon.service` (not `orbitd.service`) — use
  `systemctl --user restart orbit-daemon.service`.
- **The strip's DHCP lease moves.** On 2026-08-25 it was on **192.168.1.103**, not the 192.168.1.105
  that older notes give, and HyperHDR's own `device.host` still records a third address
  (192.168.1.30). `wled.rs` defaults to `wled.local` and mDNS resolved it correctly, so the code is
  fine — but any hardcoded address in a note or a test script is a time bomb. Check
  `getent hosts wled.local` before concluding the strip is offline.
- **`RecordMonitor` delivers ZERO frames under an unredirected fullscreen window.** Not a slow trickle —
  nothing at all. Mutter scans a lone fullscreen surface out directly and there is no composited stage to
  copy from. Measured 2026-08-25 on HDMI-1 with a 60 fps video: `RecordMonitor` 39.2 fps windowed, **0.0
  fps fullscreen**, and a mid-capture toggle showed 40 fps → 6.7 s of nothing → 40 fps. `cursor-mode`
  makes no difference (0/1/2 all dead). Raising *any* window above the fullscreen one restores frames
  instantly, which is what identifies the cause. **`RecordArea` over the same rectangle gives 39.0 fps
  through the same fullscreen video** — an area recording forces the offscreen composite. Anything that
  must keep receiving frames regardless of what the user is doing (bias lighting) must use `RecordArea`;
  `RecordMonitor` is fine only for mirroring, where a black phone screen during a fullscreen video is
  merely annoying rather than a broken feature.
- **The portal is not a way around it, and HyperHDR does not survive fullscreen either.** HyperHDR uses
  `org.freedesktop.portal.ScreenCast` (`strings /usr/lib64/hyperhdr/libsmart-pipewire.so` names the portal
  interfaces and no Mutter one), and `xdg-desktop-portal-gnome` implements a monitor source by calling that
  same `RecordMonitor`. Driven directly with HyperHDR's own stored restore token
  (`~/.config/HyperHDR/db/hyperhdr.db`, `auth.portal_token`), the portal path delivered 17.8 fps idle and
  **0 frames in 10 s** against a fullscreen video. Do not spend a session porting to the portal expecting
  fullscreen to start working.
- **And now the reason, from Mutter's source: nothing in the screencast path inhibits unredirection.**
  `meta_compositor_disable_unredirect()` exists for exactly this — its own doc comment says "useful in
  situations where having unredirected windows is undesirable like when recording a video" — and it is public
  API (`src/meta/compositor.h`), so a screen recorder *could* hold it. It guards a refcount
  (`disable_unredirect_count`, `src/compositor/compositor.c` around lines 127 and 1335-1382). Grepping
  Mutter `main` for callers finds the drag-and-drop feedback actor (`src/compositor/meta-feedback-actor.c`)
  and two test files, and **nothing else** — no stream source, no session, no portal backend. GNOME Shell
  does not hold it either: extracting every `.js` out of `/usr/lib64/gnome-shell/libgnome-shell.so` with
  `gresource` and grepping gives **zero** hits for `unredirect`. So an unredirected fullscreen window is
  genuinely absent from what a monitor stream copies, by omission rather than by design, and no stream
  *option* can change that — only a compositor that was asked to keep compositing. Note the one thing that
  does inhibit it is a *content* drag-and-drop, which is a different operation from dragging a window.
- **`orbitctl ambient status`'s `last rgb` cannot tell you whether the screen grab is live.** It is a
  whole-frame mean, and a whole-frame mean is nearly invariant under *translating* a window: polling it
  across a 6.8 s window drag gave a dead-constant `[10,11,13]`, which looks exactly like "the grabber is
  frozen" and proves nothing. Use the `grabbed` counter (arrivals) instead. `frames` is no good either —
  it counts *ticks* and is 20/s whether or not the picture moved.

## Two reasons a phone says a device is offline when it is not

Both found on 2026-08-25 while building the status rings, both produced a confident red ring pointing at a
perfectly healthy device, and both are invisible from the laptop — which is why they survived a code review.

### 1. Android cannot resolve `.local`

The daemon reports the strip's host as `wled.local`, and the laptop resolves that fine through Avahi. **The
phone cannot.** Verified on the device:

```
adb shell ping -c 1 wled.local   ->  ping: unknown host wled.local
adb shell ping -c 2 192.168.1.30 ->  0% loss, 28-134 ms
```

Android does **not** resolve mDNS through ordinary DNS calls. It needs `NsdManager`, which
`HttpURLConnection`, `Socket` and everything else built on `InetAddress` know nothing about. So any host the
phone inherits from the daemon has to be checked before it is used: a `.local` name must be discarded rather
than tried, because trying it and reporting the failure paints a working device red.

Note the asymmetry that hides it: the *daemon* works perfectly with `wled.local`, so nothing on the laptop
side ever reveals the problem.

### 2. HTTP is not a liveness test for a device you are streaming to

> **CORRECTED 2026-08-25, later the same day.** The diagnosis below is **not what was happening**, and the
> real cause is §3. Kept because the reasoning is sound *in general* and the conclusion (use a TCP connect)
> happened to be right — but it was right by accident, and believing this entry would send the next person
> looking at the ESP32-C3 when the fault was in the Android app.
>
> What actually blocked it: `res/xml/network_security_config.xml` permits cleartext HTTP to
> `192.168.1.20` **only**, so every request to the strip at `.112` was refused by Android's own network
> policy before a packet left the phone. Proven by a control the first diagnosis never ran: with the daemon
> stopped and *nothing streaming*, `nc` fetched `/json/state` from the strip fine while
> `HttpURLConnection` failed in the same second — and the ESP8266 worked throughout.
>
> The lesson is about method, not networking: **a plausible cause plus a matching symptom is not a
> diagnosis.** Streaming contention was real, present, and known to the project, which is exactly what made
> it convincing. One control — try it with the streaming stopped — would have killed it immediately.

The replacement probe issued a `GET /json/info` and **still** reported the strip offline — `IOException`
every time, while the same phone pinged it in 28 ms.

The cause is the strip itself. While screen-following runs, the daemon sends **~35 DRGB frames a second**
over UDP, and the ESP32-C3 serves HTTP from a **single-threaded `loop()`**. It cannot assemble a response
while keeping up with that, so an HTTP probe times out **precisely when the device is most alive**. The
project had already hit this from the daemon's side — reads of `/json/state` time out during streaming,
which is why the phone's source list needed a separate never-absent block — but the implication for a
*liveness* check was missed.

**Use a bare TCP connect.** A handshake is completed by the network stack, not the application, so it
succeeds while the web server is saturated. It asks *"is something there"* rather than *"are you free to
talk"*, and for a status indicator those are very different questions.

Its one blind spot, accepted deliberately: a board whose firmware has hung will still complete a handshake.
That is a better failure than a red ring every time the lights are working hardest.

**The same trap applies to writes.** An HTTP write to the strip will fail for exactly this reason while
ambient is streaming — so anything that actuates the strip directly from the phone must be tested with
screen-following **running**, not only with it stopped. The ESP8266 is unaffected; nothing streams at it.

### 3. The cleartext allowlist, not the streaming, is what blocked the phone's HTTP to the strip

Found 2026-08-25, while adding direct *writes*. Entry 2 above is right that a busy ESP32-C3 cannot answer
HTTP, and that is a real behaviour of that device seen from the daemon. **It was not what was happening to
the app**, and the correction matters because the two have completely different fixes.

Every request from `OrbitDirect` to `192.168.1.30` failed with a bare `IOException`. Measured at the same
moment, with the daemon stopped and **nothing streaming at the strip**:

```
adb shell 'printf "GET /json/state HTTP/1.0\r\n\r\n" | nc -w 4 192.168.1.30 80'
   ->  HTTP/1.0 200 OK, Content-Length: 299, body intact
same phone, same second, HttpURLConnection      ->  IOException
same phone, HttpURLConnection to 192.168.1.20  ->  200
```

Works over a socket, fails over the HTTP stack, and only for one of the two devices. That is not a device
being busy — it is `app/src/main/res/xml/network_security_config.xml`. Android 9+ refuses cleartext HTTP,
the project deliberately keeps that default, and the single exception is scoped to the **ESP8266's**
`192.168.1.20`, added long ago for the WAKE button. So the platform refused every request to the strip
before a packet left the phone, with `Cleartext HTTP traffic to 192.168.1.30 not permitted` — which
surfaces as a plain `IOException` and reads exactly like a device that is not answering.

Two things make it hard to see:

* **The exception looks like the network.** No mention of policy in what gets logged, unless you print
  `e.message` rather than the class name — which is what finally exposed it.
* **The other device works.** A single allowlisted address makes the failure look device-specific, which is
  exactly what sends you looking at the device.

**The fix is not another line of XML.** It would have worked today and broken on the next DHCP lease: the
strip's address has moved four times in this project, which is why nothing in `OrbitDirect` hardcodes an
address — and a network security config *cannot* follow it. It takes literal domains, no ranges, fixed at
build time. So `OrbitDirect` writes HTTP/1.0 over a raw `Socket`, which the policy does not govern, and can
therefore talk to whatever address the daemon reports. At two microcontrollers on the same subnet that is
less code than it sounds: no TLS, no redirects, no pooling, and HTTP/1.0 has no chunked encoding, so there
is no framing to parse — read to EOF and that is the body.

What still stands from entry 2: use a **TCP connect** for liveness, and expect HTTP to the strip to fail
while it is being streamed to. That contention is real; it just was not this.

### 4. Only `/api/setRelay` goes through the firmware's stagger queue

`handleSetRelay` calls `enqueueAction`, so relay commands are paced by `processActionQueue` at `staggerDs`
(1.5 s) no matter how many clients are firing — proven on hardware, see `WORK_IN_PROGRESS.md`.

**`/changeSpeed` and `/dim` do not.** Both `Serial2.println` straight down the wire the moment the request
arrives:

```
void handleFanSpeed() { ... Serial2.println("{\"fanSpeed\":" + String(speed) + "}"); ... }
void handleDim()      { ... Serial2.println("{\"dim\":" + String(mode) + "}"); ... }
```

And both switch mains. The fan drives the winding-selection relays (`relayState[3..5]`, which is what
`inferFanSpeed` reads back), and `dimPower()` flips whichever relays are live. `daemon/src/integration/esp.rs`
knows this — it classifies both as `Actuation::Relay` and paces them in its own worker — but **that spacing
exists only in the daemon**. Nothing on the device enforces it.

So "the firmware serialises, therefore a second client is safe" is true for relays and **false for fan and
dimmer**. Any second client must hold the 1.5 s gap itself for those two endpoints; `OrbitDirect.staggered`
does, and covers all three rather than only the two that need it. Worth remembering that the ESP's own web
UI, the VC-02 voice module and the physical fan knob have always been unpaced writers here, so this is a
pre-existing property of the room rather than a new hazard — but do not add another one that assumes the
firmware is covering it.

### 5. A caption that expires on wall-clock time needs its own timer

The route line on the Lights screen names the last command for ten seconds and then falls back. The first
version had no timer, on the reasoning that the room polls every two seconds and would recompose it anyway.
It stayed stale indefinitely, still claiming the last tap had gone via a laptop that was by then stopped.

Two reasons compounding, both worth knowing: **`MutableStateFlow` deduplicates on equality**, so a room
that is not changing emits *nothing* and there is no recomposition to piggyback on (the same fact `Room.nonce`
exists to work around) — and the composable read `lastSent`, not the room, so the room's emissions were never
going to reach it regardless. Anything whose rendering depends on `elapsedRealtime()` needs something to wake
it: a `LaunchedEffect` keyed on the record, which is one coroutine per event and none at rest.

## The drag "freeze" was four band averages, not four thousand frames

Found 2026-08-25 and **corrected the same day**. The previous version of this entry claimed Mutter freezes a
screencast during a window drag. That claim does not survive a measurement of frame *content*, and the
correction matters more than the original, because the original was itself written as the fix for two passes
that measured the wrong thing.

**What was actually measured the first time.** Five `tools/grab-region.py` grabs during a drag, compared by
the mean colour of the four LED bands:

```
drag_1..drag_5   top(30,33,38) bot(29,30,31) left(31,33,35) right(26,27,29)
drag_released    top(30,33,38) bot(29,30,31) left(31,33,35) right(15,16,129)
```

Written up as "byte-for-byte identical in every band", which is true and says almost nothing. **Four
integer averages agreeing is not four frames agreeing.** A window sliding *outside* the sampled bands
changes no band mean at all, and the released frame differs in **only the right band**, jumping straight to
blue — which is the signature of the window landing in (or snapping to) the right-hand band on release, not
of a stream thawing. The daemon's `last rgb` was cited as independent corroboration; it is the whole-frame
mean, which this same file already records as nearly invariant under *translating* a window. It is the same
useless statistic a second time, not a second witness.

**The measurement that settles it**, `tools/capture-diff.py`, which hashes the **whole buffer** per frame
and reports the longest run of byte-identical consecutive frames. Drag driven through
`org.gnome.Mutter.RemoteDesktop`, and confirmed to be a real `MetaWindowDrag` by grabbing the screen before
and after: the target window's solid block moved from columns 360-1559 to 180-1379. GNOME 50.4, Wayland,
HDMI-1 1920x1080 at scale 1.0.

| capture | during the drag | longest identical run |
|---|---|---|
| `RecordArea` 0,0,1920,1080, cursor-mode 1 | 129 frames / 3.94 s, **115 of 128 transitions changed** | 5 frames / 0.12 s |
| `RecordMonitor` HDMI-1, cursor-mode 1 | 148 frames / 4.40 s, **108 of 147 transitions changed** | 5 frames / 0.11 s |
| `RecordArea` cursor-mode 0 (the daemon's), motion injected at ~250 Hz not ~33 Hz | 49 frames / 1.47 s, **34 of 48 transitions changed** | 7 frames / 0.17 s |

**Both paths follow a drag, and they follow it about equally well.** The hypothesis that `RecordArea` and
`RecordMonitor` have opposite blind spots is true for fullscreen and false for drags.

**The tool can see a freeze when there is one** — that is the control, and it is in the same runs: the
*idle* stretches after each release gave longest identical runs of **71 frames over 3.14 s** and **61 frames
over 2.85 s**. A frozen stream looks nothing like a dragged one under this measurement.

**And a fresh session's first buffer is not stale**, which had to be checked because `grab-region.py` opens
a new session per invocation and stale first buffers would have explained five identical grabs on their own.
A control window changed its background every 1.5 s and logged each change; eight fresh `RecordArea`
sessions each read only their *first* buffer, got it 0.11-0.17 s after opening, and every one showed the
colour that was current at that instant. So per-invocation sessions are not the explanation either.

**What is left unmeasured, and it is the only thing left:** a **hand** drag. Every drag above was injected
through Mutter RemoteDesktop, which is the compositor's own virtual input device and does start a genuine
window drag — far closer than the `xdotool` drag an earlier pass used, which on Wayland cannot reach a
native client at all and so never entered the drag path. But it is still not a mouse. Until someone drags by
hand with `tools/capture-diff.py` running, "there is no drag freeze" is strongly indicated and not proven.

**The lesson survives the correction, sharpened.** Measure whether the *pixels* differ — and then check
that the thing you compared can actually tell you that. Frame rate cannot. Four band averages cannot. A
whole-frame hash can, and the tool that computes one is `tools/capture-diff.py`.

## HyperHDR's `smoothing.time_ms` does nothing on the default interpolator

`time_ms` sits at the top of HyperHDR's smoothing config, is the most prominent number in the UI, and looks
exactly like the settle time you would derive a smoothing coefficient from. On the **default**
interpolator — `HybridRgbInterpolator`, which is what a stock install uses — it is **dead**.

`setTransitionDuration` stores it as `_initialDuration`; that is used only to compute `_targetTime`; and
`_targetTime` is never read anywhere in the class. Neither is `_startAnimationTimeMs`. Verified by grep over
`sources/infinite-color-engine/InfiniteHybridRgbInterpolator.cpp` at tag `v22.0.0.0beta2`. The motion comes
entirely from `stiffness` and `damping`.

Orbit derived its old screen-smoothing constant from `time_ms` and got a filter that could not be tuned into
the right behaviour no matter what the number was, because the number it was reading has no effect on the
thing it was imitating. Two passes were spent on it.

**Same trap, two other fields in the same config row:** `y_limit` (the schema marks it as depending on
`YuvInterpolator`/`HybridInterpolator`, and `HybridRgbInterpolator` never overrides
`setMaxLuminanceChangePerFrame`, so the base-class no-op runs) and `smoothingFactor` (real, but it is an EMA
on the *target* rather than on the output, and the shipped default is 0 — off).

**The lesson, and it is the same one as the frozen-buffer entry above:** a stored config value is not
evidence that the code reads it. Before porting a parameter, grep the member it lands in and confirm
something consumes it. Three of the six values in this one row do nothing on the interpolator that was
actually running.

## In v22 HyperHDR's smoothing is not `LinearColorSmoothing`

Searching for `LinearColorSmoothing` in a current checkout returns nothing — it does not exist under that
name. Since v22 the smoothing pipeline lives in `sources/infinite-color-engine/` as `InfiniteSmoothing`,
with the interpolators split out per strategy (`InfiniteHybridRgbInterpolator`, `InfiniteYuvInterpolator`,
and four more). Documentation, older issues and older forks still say `LinearColorSmoothing`, so a search
that comes up empty means the version is newer than the docs, not that the file was missed.

Related: when reading HyperHDR to reproduce behaviour someone *liked*, check out the tag matching the
installed package (`rpm -q hyperhdr`) rather than the default branch. Here the installed
`hyperhdr-22.0.0~44~beta2` maps to tag `v22.0.0.0beta2`, and that copy of the interpolator differs from
master (timestamps moved `float` → `long long`). That particular delta turned out not to change behaviour,
but establishing that took one diff and would otherwise have been an assumption.
- **A public GET does not make its path public.** The automation API's gate asked `is_public(path)` and
  nothing else, which was correct only while every allowlisted path was read-only. The moment a route had
  a public GET *and* a mutating POST at the same path, the POST inherited the exemption:
  `POST /desk/prefs?key=show-battery&value=false` with no header at all returned `{"ok":true}` and really
  changed the key. `POST /lock` — lock-on-leave — was reachable the same way. Three routes had that shape
  before anyone noticed. The allowlist grants a **read**; a mutating method must never ride on it, whatever
  the path. Invisible in the code, one `curl` to find.
- **A colour written underneath a stream survives about 50 ms.** Screen-following and the music modes send
  every LED roughly twenty times a second over realtime UDP and the last packet wins, so `/light/color` and
  a preset apply both reported success while the wall did not change. The *brightness* stuck — nothing
  streams brightness — which made it look like a half-broken feature rather than a lost race. An explicit
  colour has to take the strip first. A **timed** colour must not: that is a flash, it restores itself, and
  evicting a stream it is only borrowing from would be worse than the bug.
- **`source_report()["strip_source"]["source"]` does not exist.** `strip_source` is a wrapper the *snapshot*
  builds, not a key at that level. The lookup returns `None` silently, so the first fix for the paragraph
  above shipped doing nothing while `switched_from: null` made it look considered. Ask the engine
  (`ambient.is_running()`, `ambient.mode()`) rather than a JSON report that can be reshaped underneath you.
- **The extension's GSettings schema is not installed system-wide.** `gsettings get
  org.gnome.shell.extensions.orbit …` answers *"No such schema"*; every call needs `--schemadir
  ~/.local/share/gnome-shell/extensions/orbit@rohit.local/schemas`. Prefer the installed copy over the
  repo's: that is the schema the running Shell loaded, so it is the one whose changes it is watching. And
  unlike changed extension **JS**, a GSettings write needs no logout — the extension's `changed::` handlers
  pick it up at once.
- **A new tile `kind` needs a case in `_onTap`, and nothing will tell you.** The quick-settings grid grew
  a `live` kind whose state comes from the daemon, and the switch in `_onTap` was never extended. The
  three tiles built on it — tray, lock-on-leave, remote control — drew correctly, read their state
  correctly on every menu open, and **did nothing at all when tapped**. Everything about them worked
  except the part that was the point, which is exactly why reading the code did not catch it. Same class
  as the volume bar caching a zero width: the visible half was right.
- **A tile that discovers it cannot work must stop firing, not just grey out.** `unavailable` was a
  static *kind*, so a `live` tile that learned at read time that hibernation is impossible still called
  `Hibernate()` on tap. The check belongs on `tile.live.unavailable`, ahead of the kind switch.
- **`CanHibernate` returns `na`, not `no`, when the machine simply cannot.** logind answers with one of
  four words — `yes`, `challenge` (allowed, polkit will prompt), `no` (refused by policy), `na` (the
  kernel or hardware cannot). Treating anything non-`yes` as "not allowed" would have reported a policy
  problem for what is actually a swap problem. On this laptop swap is zram, which lives inside the memory
  hibernation would have to write out, so `na` is correct and permanent.
- **Shut down through gnome-session, never logind.** `org.gnome.SessionManager.Shutdown()` raises GNOME's
  own confirmation dialog with its countdown; `org.freedesktop.login1.Manager.PowerOff` goes down
  immediately. On a two-column tile grid the difference is whether a mis-tap is recoverable.
- **`custom-keybindings` is a shared list and `paths.len()` is not a free index.** GNOME's custom
  keybinding indices need not be contiguous — deleting `custom1` of three leaves `custom0` and
  `custom2` — so allocating `custom{len}` hands back a path that is already live and overwrites
  somebody else's shortcut. Choose by *absence*, and rewrite the list from the list you just read plus
  or minus one path, never from your own idea of what should be in it. This laptop had three unrelated
  entries in that list before Orbit ever touched it.
- **A command in a GNOME keybinding must be an absolute path.** gnome-settings-daemon runs it with the
  session's environment, and `~/.local/bin` reaches PATH through a profile script that a D-Bus-activated
  service never sourced. A bare `orbitctl` silently does nothing when the key is pressed — which looks
  exactly like the shortcut never having been registered.
- **A browser cannot capture `<Super>`.** The compositor takes it first, so a "press your shortcut" box
  on a web page silently refuses the one modifier most desktop shortcuts want. Type the accelerator.
- **Judge a colour swatch at the size it will be seen, and that size is the wall.** The strip's `red`
  swatch was `#FF2040` for weeks. At 44 dp on a dark screen, 64 counts of blue are invisible and the
  square reads as red; across ninety-nine LEDs it is plainly pink. The report came in as *"the grb is not
  configured well"* — a reasonable guess, and wrong: `config.h` already recorded `GRB` as *verified, red
  displays as red*, and `Light::set_color` applies no correction at all (the gamma work is confined to the
  screen-following path). Check what is being *sent* before suspecting how it is being rendered.
- **A fallback chain ending in `firstOrNull { paused }` picks by enumeration order, not by recency.** The
  Media card jumped to another source the instant you paused the one you were listening to: pausing drops
  a player to the same rank as every other paused player, and the laptop's stable sort then hands back
  whichever MPRIS listed first. A "what played last" tiebreak fixes it — and it must **not** be cleared on
  pause, which is precisely when it is needed.
- **Collapsing a list of one stops being free the moment its rows carry a control.** `SourcePicker`
  hid itself below two sources, correctly, while a row was only a *choice*. Once each row also carried
  that source’s volume, hiding the list removed the only way to reach the level — and one source is the
  common case, so the control was missing nearly always. When adding a control to a repeated row, re-check
  every empty and single-item case that row was allowed to disappear in.
- **HyperHDR's black-border detector ships disabled, and the user's own database had it off.** So band
  depths alone were doing all the work in HyperHDR too. Copying somebody's configuration faithfully — the
  15%/5% depths came straight out of `hyperhdr.db` — copies their blind spots with it. When a report says
  "it worked in the old tool", read the old tool's *config*, not just its code: `blackborderdetector.enable
  = false` reframed the whole fix.
- **A 15% top band cannot clear a 12% letterbox bar.** On the 96x54 capture grid that band is 8 rows and
  the bar is 6–7 of them, so about four fifths of the top LEDs' average was black while the sides' 5% band
  never left the picture. Deepening the band is the wrong lever — it also changes full-screen content,
  which was never broken. Crop the bars and let the existing depths measure from the picture.
- **In border detection, "everything I looked at was black" is not "there is no border".** It is *no
  information*, and it happens constantly — every fade, every dark scene. Treating it as "no border"
  uncrops mid-film and re-crops a second later. Ignore the frame and keep the last belief.
- **A frame-count hysteresis is a different control at every frame rate.** The screen capture runs 4.6 fps
  idle and ~30 fps animating, so HyperHDR's 50-frame default would be 1.7 s or 11 s depending on how busy
  the screen is. Hold for a duration.
- **A settings POST that sends the whole object silently reverts everybody else.** `/light/calibration`
  merges one named parameter at a time into what is stored. A page that read the object, changed one field
  and POSTed all nine would undo anything altered from `orbitctl` or the phone between the page loading and
  the slider moving — and it would look like the other surface's change never happened.
- **A "colour temperature" that is not normalised is a brightness control.** HyperHDR's `custom` white
  point takes three multipliers; dividing by the largest is what makes `[255,255,255]` and `[128,128,128]`
  mean the same thing. Without that, turning the white point "up" just brightens the strip, and the user
  has two brightness controls that fight.
- **Never apply gamma twice.** Orbit's screen path already gamma-shapes in `ScreenGrid::mean`, in linear
  light. A calibration stage that also carries a gamma field — HyperHDR's `channelAdjustment` does — must
  leave it out, or every colour is squared.
- **HyperHDR's "LUT calibrator" does not calibrate the LED strip.** The name invites the assumption and I
  made it, and recommended porting it on that basis. It calibrates the *capture path*: you play a specially
  authored test MP4 through a media player into an HDMI grabber and it solves for YUV range, BT.709 vs
  BT.2020 primaries and the transfer curve (`BoardUtils.cpp:37-41` carries the `ffmpeg` lines that build the
  SDR/HDR variants; `LutCalibrator.cpp` mentions YUV/BT.709/BT.2020/HDR 117 times). It never measures an
  LED. Irrelevant to Orbit, which captures known-format full-range RGB from the compositor through
  PipeWire — there is no colour space to solve for. Read a component before recommending it, not after.
- **Hands-Free `0000111f` is the *gateway*; `0000111e` is the *unit*.** The phone is the gateway and every
  headset is a unit, so matching the wrong one finds all the headsets and never the phone. Identifying "the
  phone" by advertised profile beats name-matching or a stored MAC: it is exact, and it survives a rename.
- **A Bluetooth audio card can be `Connected: true` and carry no sound.** If the card sits in its `off`
  profile — WirePlumber missing a role — BlueZ reports a healthy connection and nothing is audible. Read
  the card's `active_profile` (`pactl -f json list cards`) as well as `Device1.Connected`, or the status is
  green for a link with nowhere for audio to go. On this laptop a working link reads `audio-gateway`.
- **`Device1.Connect` beats `ConnectProfile`** for "use the laptop as the phone's audio device": it brings
  up every profile both ends agreed, so media *and* call audio arrive. Naming one profile silently excludes
  the other.
- **BlueZ connect took a measured 9.4 s** against this phone from idle, which is longer than zbus's default
  call timeout — so it needs an explicit one — and long enough that a UI must say it is working before
  calling, or the button reads as dead.
- **`192.168.1.105` is not the LED strip.** The strip resolves to **192.168.1.30** (`wled.local`), and the
  packet-loss figures recorded against `.105` describe some other device on the LAN. Measured 2026-08-29
  against the real address, with the pixel stream running: **0% loss over 20 pings, 2.5 ms average, and
  5/5 HTTP requests answered in under 26 ms.** The old "16.7% loss, one request in three stalls" numbers
  were taken over 2.4 GHz Wi-Fi; this laptop is on `enp0s31f6` — wired — now. Resolve `wled.local` before
  quoting any link measurement, and say which interface it was taken on.
- **An idle ESP32 drops ICMP.** Pinging the node with nothing streaming to it gave *worse* loss than
  pinging it mid-stream, because Wi-Fi modem sleep parks the radio when there is no traffic. Ping is the
  wrong instrument for "is this device healthy"; ask its HTTP API, or read the daemon's own delivered-frame
  counters.
- **A flash needs a start time, not just an expiry, if anything is going to animate it.** Deriving an
  animation phase from a frame counter makes it travel at a speed set by the frame rate — and the screen
  source runs 4.6 fps idle against ~30 fps animating, so the same ripple would take six times longer on a
  still desktop. Store the start and use elapsed time.
- **A level gate cannot tell music from speech, and that is the whole reason wake-word work needs VAD.**
  Loudness alone holds the gate open for the entire length of a film. openWakeWord takes a Silero VAD
  threshold in its constructor, which gates the wake-word models on frames containing speech — so music
  raises the level without raising the VAD. Measured: 6 s of chords produced no detection, while the wake
  word over that same music at half voice level scored 0.83.
- **openWakeWord 0.6's `Model()` takes `wakeword_model_paths` (full paths), not `wakeword_models`.**
  Passing the older name raises `AudioFeatures.__init__() got an unexpected keyword argument`, which
  points at the preprocessor and not at the real mistake. The models are not in the wheel either — they
  land in `site-packages/openwakeword/resources/models/`.
- **espeak-ng test audio is harder than a real voice, so treat its scores as floors.** The project already
  recorded this for Whisper (`small` misheard "fan speed two" as "fun speed 2" on synthesised input). A
  wake word scoring 0.73 on espeak should do better on a person.
- **"Hey Orbit" does not exist as a prebuilt wake word.** Shipped: alexa, hey_jarvis, hey_marvin,
  hey_mycroft, timer, weather. A custom phrase needs openWakeWord's `train.py` and synthetic TTS data.
  Build the plumbing against a prebuilt word and accept an absolute model path so the custom one is a
  file swap rather than a code change.
- **A muted microphone is not quiet, it is bit-exact zero — and everything reports healthy.** `pw-record`
  against a muted source runs indefinitely and delivers peak 0, rms 0; the wake listener said `listening`
  while nothing could possibly be heard. Third instance of this class in this project, after the stream
  byte counter and `AudioLevel`. Test for *exactly* zero, never a threshold: a real microphone in a silent
  room reports a noise floor, and a threshold would call that broken.
- **`pgrep -c -f "<pattern>"` matches its own shell command line.** It returned 1 for a `pw-record` that
  had already exited, because the pattern appeared in the `bash -c` string running the check. Milder
  cousin of the `pkill -f` incident that killed this session three times. Use `pgrep -af` and eyeball it,
  or match on the program name without `-f`.
- **Never ask the Arduino I2S wrapper for more than a short timeout can deliver.** `readBytes(buf, 1024)`
  at 16 kHz needs 16 ms of audio; with `setTimeout(2)` it returns 0 — **and consumes the DMA bytes it
  already dequeued**. A loop faster than the frame duration therefore captures nothing, for ever, while
  `begin()` reports success and status says `mic: true`. This is why the Orbit Node's microphone had never
  produced a sample. Read in chunks the timeout can actually satisfy (32 samples = 2 ms) and accumulate.
- **GCC will delete a large static array it can prove nothing reads, even one passed to a socket write.**
  A 16 KB capture ring vanished entirely: `nm` showed no symbol, and doubling its size changed reported
  RAM by zero bytes, while every scalar around it survived. `__attribute__((used))` is the fix. Check a
  buffer actually exists — `nm -S | grep`, or change its size and watch the RAM figure — before flashing
  code whose whole job is to fill it.
- **`WiFiClient::availableForWrite()` is not reliable on the ESP32 core.** Gating sends on it meant zero
  bytes ever left the device while the ring overflowed past 215,000 dropped samples. Attempt a bounded
  write and believe the return value instead. Same lesson as the I2S wrapper's `available()`, which
  returns a constant.
- **The node's music modes never used the node's microphone.** They run in "source mode": the laptop
  computes the FFT from its own output and sends the bands. So a working strip proves nothing about the
  microphone, and `mic: true` only means `i2sMic.begin()` returned success.
- **`distance("light", "night")` is 1, and that is enough to fire a mains relay.** The intent matcher's
  fuzzy budget for a five-letter anchor is one edit, so the word "light" satisfied a `night` anchor and
  every "…light on" phrase matched the night-light relay at a full 1.0 score. English is full of anchors
  one edit apart; the rule that keeps them apart is that **a token exactly matching an anchor in one group
  may not fuzzy-match a different group of the same intent**. Check any new anchor against the other words
  in its own intent before trusting it.
- **A guard checked after `try_recv` is not a guard.** The wake listener set a "capturing" flag and then
  drained pending detections *after* trying to receive one — so the next iteration picked up a detection
  and started a second capture before the drain ran. Two wake words 2.2 s apart broke both captures. Check
  the guard first, then receive.
- **A timeout handler must only clear its own request.** The capture timeout cleared whatever was parked,
  so a request that timed out destroyed a newer one that was still filling. Tag requests with an id.
- **Awaiting a handler inside the loop that feeds it is a deadlock, and it can be introduced by changing
  where the data comes from.** `on_wake` was awaited in the audio pump, which was fine while it opened its
  own recorder and fatal once it started reading the pump's stream. The comment justifying the await
  described the old world and read as reassuring. When a data source moves, re-read every comment that
  mentions it.
- **A one-edit fuzzy budget on a three-letter word reaches most of the language.** "can"→"fan",
  "not"→"off", "in"→"on". It matched `fan.speed` at a full 100% for "can you turn on the lights", and
  extracted speed 2 from "too". Require exact matches for short anchors and list the genuine measured
  confusions ("fun" for "fan") explicitly — that keeps the rescue and drops the collateral.
- **`distance("please", "release")` is 2.** Any polite sentence matched `lights.off`. Politeness and
  filler words belong in a stopword list before matching: they can never raise a hits-over-groups score,
  only collide with something.
- **Homophone number rescue is right for a command and wrong for a sentence.** "to"/"too"→2 saves "fan
  speed to", and ruins "it's *too* dark in here". Gate it on utterance length.
- **A voice capture that starts on wake-word *detection* contains the tail of the wake word.** That tail
  set the noise floor to the level of a human voice — so the command that followed could never exceed the
  speech threshold — and satisfied "speech has been heard", so the pause before the command ended the
  capture. Symptom: `recorded 1.2s … heard ""` and whether it worked depended on how long you paused.
  Ignore the first ~500 ms of every capture completely.
- **Build the live trace first, not last.** `orbitctl trace` found the capture bug in one reading, after
  hours of inferring behaviour from experiment matrices. Any pipeline with four stages needs a way to
  watch all four at once before it needs a fourth improvement.
- **Measure model choices on the real signal.** `tiny` and `base` produced identical output on
  espeak-synthesised audio, so tiny was chosen for being 0.6 s faster. On real room audio tiny returned
  "He is the alms" where base returned "Hey Jarvis" — and base was not slower, because `vad_filter` trims
  what it decodes. Clean test audio hides exactly the property that matters.
- **Asking after something's state contains every word needed to change it.** "is the main light on"
  matched `relay.main.on` at a full 100% and switched the light on. Any command grammar that also answers
  questions needs the two families separated — an interrogative test, not better anchors.
- **Ducking for a spoken reply must duck the sink *inputs*, not the sink.** The reply comes out of the
  same sink as the music, so lowering the sink quietens the reply too. Read the streams before playback
  starts, or the reply's own stream ends up in the list and ducks itself.
- **`cargo test --bin X` does not rebuild `target/debug/X`.** It builds the test harness. Installing after
  a test run therefore ships a stale binary, and the symptom is a fix that passes its tests and does
  nothing on the machine — twice in one session. Always `cargo build --bin X` before `install`.
- **Resolving "which noun" is a sensible default; resolving "which verb" is not.** A tie preference over
  light intents happily turned "kill the ceiling light" into `relay.main.on`, because on and off tied and
  `on` was listed first. Only resolve ties where every candidate agrees about the action.

## An endpointer that learns in a fixed window learns from the speaker

Orbit's command capture learned the room's noise floor in the ~320 ms just after the wake word's tail.
People speak immediately after the acknowledgement chime, so that window contained their voice: the
floor was set to the level of a human speaking, the speech threshold to 2.5x that, and "speech was
heard" therefore never became true — after which the endpointer could only ever say "keep recording".
Every capture ran to its 5-6 s hard cap, and the user felt seconds of dead air after finishing.

Nothing about this is visible in the code, which reads perfectly sensibly. It is visible in one line of
the journal, repeated: `captured a command secs="5.0"`, never a shorter number. **If a level-based
decision has a learning phase, either it must be provably free of signal, or the decision has to be
made retroactively over the whole recording.** Orbit does the latter now, and the trace prints the
floor, peak and threshold so the numbers can be read rather than inferred.

## `mlock` fails silently at 8 MB

`use_mlock=True` on a 2 GB model appears to work and does nothing: systemd's default `LimitMEMLOCK` is
8388608 bytes, llama.cpp warns on a stream nobody is reading, and the model stays swappable. On a
machine with several GB in zram this showed up as the assistant answering in 2 s most of the time and
25 s occasionally — the weights had been paged out between commands. `LimitMEMLOCK=infinity` on the unit
is the other half of the change, and without it the first half is a no-op.

## Whisper's cost does not scale with the length of the audio

5.8 s of audio and 3.4 s of audio cost the same ~1.9 s, because Whisper always processes a 30-second
window. So shortening a capture does *not* make transcription faster — it only removes the waiting.
Anything that wants recognition to feel immediate has to use an online decoder that is fed audio as it
arrives; the accuracy conversation and the latency conversation are separate, and a bigger model loses
both.

## More threads made it slower

On this i5-8350U (4 cores, 8 threads, 15 W) asking faster-whisper for all 8 threads took decoding from
1789 ms to 2672 ms. Two threads on one core fight over one set of execution units and a 15 W part has
no headroom to win back. Both CPU sidecars are now pinned to the *physical* core count, detected from
`thread_siblings_list` rather than `os.cpu_count()`.

## A flat unquoted `key=value` log line cannot be parsed unambiguously

`orbitctl trace` showed `heard=Can you turn off the light?` as `Can`, because the parser stopped at the
first space. Running the value to the next `key=` instead fixes the real cases but cannot fix all of
them: a value containing `x=4` is indistinguishable from the next field. The durable fix is at the
emitter — log free text with tracing's `?` (Debug, which quotes) rather than `%` (Display, which does
not). The parser's unquoted path is now only for journal lines written before that change.

## The INMP441 gives you 24 bits and it matters where you cut them down

Left-justified in a 32-bit I2S slot, so `>> 8` recovers the 24-bit sample and `>> 16` gives a 16-bit
one. Taking the 16-bit one *first* and amplifying afterwards is the trap: a distant voice sits ~60 dB
below full scale, which leaves about 6 of 16 bits carrying signal, and any later gain amplifies the
quantisation staircase equally with the audio. Apply gain in the 24-bit domain, then truncate. The
symptom is audible hiss and grit on a recording that is technically not clipping and technically not
silent — and a recogniser doing much worse than a human listening to the same file.

Related: a gain stage on a 24-bit sample needs a **64-bit** multiply. Full scale times 64x is 1.4e11,
against int32's 2.1e9. It wraps to an opposite-sign full-scale spike, which sounds like a click and
reads as a consonant. Real input never reaches full scale, so this fails only on the one loud noise.

## openWakeWord's training notebook has rotted in four separate places

All four cost time, none are in its documentation, and it is worth knowing before starting:

* `tensorflow-cpu==2.8.1` is pinned and unavailable on modern Python — but it is **only** used for the
  tflite export. Anything loading ONNX does not need it at all.
* `piper-sample-generator` needs `piper-phonemize`, which has no Python 3.14 wheel. The installed
  `piper` package exposes the same `speaker_id` / `length_scale` / noise knobs against the same
  904-speaker libritts_r voice, so a ~100-line drop-in for the one imported function is enough, and
  `train.py` then runs unmodified.
* AudioSet's `data/bal_train09.tar` is a **404** — the dataset was repacked as parquet shards. The audio
  bytes are a plain field that `soundfile` reads directly, so `datasets` (and its `torchcodec`
  requirement) can be skipped entirely.
* `torchaudio.info` was removed in torchaudio 2.9, and `openwakeword.data` calls it for clip durations.
  Only `num_frames`, `sample_rate` and `num_channels` are ever read, all of which `soundfile` reports
  from the header.

Two of these were fixed with a `sitecustomize.py` on a directory of its own — the shims must reach the
**subprocesses** `train.py` spawns, and a patch applied in the parent process does not.

## A partial augmentation run is silently skipped on the retry

`openwakeword/train.py` decides whether to skip feature computation from a **single** existence check,
but the stage writes **four** files (positive/negative x train/validation). A crash after the first
leaves a state where the retry reports "Openwakeword features already exist, skipping" and then trains
with **no negative features at all** — a model that fires on everything, from a run that looked clean.
Always pass `--overwrite` after any failed augmentation, and count the `.npy` files before trusting it.

## An OOM kill is not the same cost as a stall, and mlock trades them at the wrong rate

`use_mlock=True` on the 2 GB language model fixed a real problem — the kernel was paging the weights out
between commands and the next question waited ~25 s to fault them back in. But mlock tells the kernel it
may **never** reclaim those pages. On a 15 GB machine already several GB into zram, with an editor and a
browser running, that removed the last slack in the system: the next large allocation had nowhere to come
from and the OOM killer took VS Code's cgroup, which is where the Claude Code extension lives.

It is conditional now — `MemAvailable` is checked at load and the lock is only taken if 3 GB of headroom
remains afterwards, logging which it chose. A slow answer and somebody's unsaved work are not comparable
costs. Related: run long training jobs under `systemd-run --user --scope -p MemoryMax=...` so that a job
that grows can only kill itself.

## Waveform correlation is the wrong tool for finding delay through a room

Measured on a real capture of the laptop's speakers by the ESP microphone: waveform correlation between
the played signal and the recording peaked at **0.069** — indistinguishable from noise. The audio was
unambiguously there; the speaker's response and the room's reverberation had destroyed the phase.

Correlating **energy envelopes** (20 ms frames) on the same pair gives **0.603** at a plausible 40 ms.
Reverberation smears energy in time but does not move it, so the envelope survives what the waveform does
not. Use envelopes to find the bulk delay, then let a filter handle the fine structure.

## A least-squares canceller cannot diverge; an adaptive one can, silently

Two attempts at echo cancellation for Orbit. The hand-written frequency-domain adaptive filter returned
**-66 dB** — it amplified the echo — and produced no diagnostic saying so; a step size, a leakage term
and a running power estimate are three things to get wrong and none of them announce themselves. The
per-block least-squares fit that replaced it minimises the residual by construction, so its worst case
is "no cancellation" rather than "loud noise", and that property can be asserted in a test.

For anything running unattended on a user's audio, prefer the formulation whose failure mode is
degradation to the one whose failure mode is damage — even at the cost of adapting once per second
instead of continuously. In a room where the speakers, microphone and walls do not move, continuous
adaptation buys nothing anyway.

## Zero-mean test signals are not a detail

A test asserting that echo cancellation preserves near speech failed at 1.3 dB fidelity against a
predicted 19 dB. The cause was the test's own noise generator: `x/2^31 - 1.0` spans [-1, 0), not
[-1, 1], so every "random" signal carried a constant -0.5. Reference and near speech were then
correlated through their shared DC, and the filter correctly cancelled part of the signal it was
supposed to protect.

The filter was right and the test was wrong, which is the dangerous direction — a passing test would
have hidden nothing, but a failing one sent me looking at working code. Check that a synthetic signal
has the statistics you think it has before trusting what it tells you about an algorithm.

---

## Muting the source end (#62)

- **`AudioManager.adjustStreamVolume(…, ADJUST_MUTE, 0)` is reference counted per client, and the count
  cannot be read back.** Two mutes and one unmute from the same app leave the stream muted. So an
  *absolute* mute op — which is what `protocol/mute.rs` is, for the same reason the relays are — has to
  make a repeat a genuine no-op, or a laptop that sends `mute true` twice (two surfaces, or one retry
  after a reconnect) would need two unmutes to come back, and the second surface's single unmute would
  look ignored. `OrbitMedia.mute` reads `isStreamMute(STREAM_MUSIC)` first and only issues the adjust when
  the state actually differs. `setStreamMute` is the deprecated older spelling of the same trap.
- **Android releases an app's stream mute when that app's process dies.** So a mute made through Orbit does
  not outlive `OrbitService`, and there is nothing to be done about it — it is the platform's contract.
  Not papered over: the next `state` packet reports `music_muted: false` honestly and the laptop's glyph
  follows it. Do not add a "re-assert the mute on start" supervisor; an automatic action must not restore a
  silence nobody asked for at that moment.
- **A stream mute has no public callback.** A mute made from the phone's own volume keys is therefore not
  *announced* — the laptop learns of it on the next media event. Polling for it would be a wake-up every
  half second to discover nothing changed, which is the exact cost the `media` plugin's whole design
  exists to avoid. Accepted, and documented on the field rather than hidden.
- **`JsonPrimitive.booleanOrNull` in kotlinx-serialization reads the *string* `"true"` as `true`.** It
  only inspects the content, so it does not care that the value was quoted. Rust's `Value::as_bool()` does
  care and refuses it. Two parsers for one wire op that disagree on this is the nastiest kind of protocol
  divergence — a body honoured on the laptop and refused on the phone works on one link and not the next,
  and nothing in either log says the shapes disagree. `OrbitMedia.parseMute` is deliberately stricter than
  the codebase's own `bool()` helper for exactly this, and `OrbitMediaMuteTest` pins it.
- **A mute is a boolean, so an optimistic hold matters *more* than it does for a level, not less.** A
  slider that shows a stale number for one round trip reads as lag, which is forgivable. A mute glyph that
  flips back to unmuted for 180 ms and then to muted reads as the tap having failed and then somehow
  succeeded — there is no in-between value to soften the wrong frame. `DeskPlayers.settleMute` holds the
  tap over the reply with the same settle-or-expire rule the volume slider uses.
- **"The laptop did not say" is a third state and must not render as "not muted".** `master_muted` is
  absent from an older daemon build, and absent when `wpctl` cannot read the sink at all. A speaker glyph
  confidently saying "sound is coming out" when nothing knows is the failure the whole item is about, so
  `masterMuted` is a `Boolean?` all the way to the glyph and the row falls back to the level test on null.
  The same rule on the other side: `PhoneAudio::muted` is an `Option<bool>` and `orbitctl media` prints
  "unknown" rather than "not muted".
- **Do not couple mute to routing, however helpful it looks.** Sending the laptop's sound to the phone
  captures the sink's **monitor**, which keeps working while the speakers are muted, because a monitor taps
  what is mixed rather than what is amplified; the phone's `AudioPlaybackCapture` behaves the same way.
  That is the property that makes the feature useful. Two switches, never one, and nothing automatic —
  someone who wants both ends audible is not making a mistake.

## `is_alphanumeric()` is false for Devanagari combining marks

The virama U+094D, which joins a consonant cluster, is Unicode category `Mn` and returns **false** from
`char::is_alphanumeric()`. Anything that tokenises by splitting on "not alphanumeric" therefore cuts
Devanagari words apart mid-syllable: `क्या` becomes `क` + `या`, `बत्ती` becomes `बत` + `ती`.

The visible symptom was a question about a mains relay being executed as a command, because the Hindi
question marker `क्या` no longer existed as a word by the time the question test looked for it. The fix
is a `word_char` predicate that also accepts combining marks. Any script that builds syllables from a
base plus marks is affected the same way, so this is not a Hindi-specific fix.

## A prompt is a request; a safety rule belongs in code

The anchor matcher had always restricted a question to read-only intents. The natural-language tier had
no such constraint, and returned `relay.main.on` for "बत्ती जली है क्या" — *is the light on?* The
temptation is to add "never answer a question with an action" to the system prompt. That is a request to
a 3B model, not a guarantee.

Checking the model's *answer* in code costs one comparison and holds in every language the model
understands, including ones no anchor list will ever cover. Constrain the output, not the instructions.

## `cargo test --bin X` does not rebuild `target/debug/X` — a fourth time

Recorded again because I hit it myself while verifying a *safety* fix: the guard that stops a question
switching a relay appeared not to work, and the reason was a stale binary. `cargo test` builds a separate
test harness; the normal binary is untouched. Always `cargo build --bin orbitd` before `install`, however
recently the tests ran.

## The relay stagger lives in the ESP8266, not the daemon

Worth knowing before building anything that issues two relay changes close together. `processActionQueue`
in `firmware/nodemcu/NODEMCU_v1.6/NODEMCU_v1.6.ino` holds a 12-deep action queue and spaces actions by
`staggerDs` (1.5 s by default), and the spacing is measured **from when an action actually runs** — so
even a stalled loop drains the queue paced rather than dumping it. The daemon cannot violate the
inrush rule by sending two commands quickly; the device serialises them.

Two consequences. A feature that issues several relay changes (multiple commands in one sentence, a
scene, a schedule) is safe by construction, but it must **report honestly** that the later ones take
effect seconds later. And any *second* stagger added in the daemon or a UI is not belt-and-braces, it is
a duplicate delay on top of the real one.

## Anchor coverage must be symmetric across an on/off pair

Adding anchors to one half of a pair and not the other silently biases the matcher, because reach decides
ties. Devanagari anchors were added to `relay.main.on` and not `relay.main.off`, and Hindi input then
leaned towards switching things **on** — "मेन लाइट बंद कर दो", *turn the main light off*, matched
`relay.main.on` at 67%.

The fix worth keeping is the test, not the anchors: `every_on_off_pair_covers_the_same_scripts` fails if
one half of a pair has non-ASCII anchors and the other does not. Any property that decides which way a
relay moves deserves an assertion rather than care.

## A five-letter command word has a large neighbourhood

Four separate misfires this project has now paid for, all of them one edit distant:
`can`->`fan`, `please`->`release`, `right`->`night`, `step`->`stop`. The last two were found only because
someone said an ordinary sentence — "the light is on right" switched a night light on; "strip ko neela kar
do" paused the music at 100%.

An edit budget of 1 on a short word reaches a lot of ordinary English, and every word in that
neighbourhood is a misfire waiting for the right sentence. Before giving an anchor fuzzy reach, ask what
else is one edit away and how often a person says it. `NEVER_FUZZY` holds the words that must never
*reach* an anchor; exact matches are unaffected.

## Whisper translates Hindi rather than transcribing it, and it does so confidently

With `language="en"`, `base` renders "मेन लाइट बंद कर दो" (main light **off**) as *"Turn on the main
light."* — the opposite instruction, matching `relay.main.on` at 100%. Seven of sixteen Hinglish
utterances produced a wrong intent that would have fired.

This is worse than a transcription error, because the output is fluent, plausible English that the
matcher scores highly. A recogniser that *refuses* is safe; one that confidently inverts an instruction
is not. Weigh a model for this pipeline on its wrong-intent rate, not its WER.

## `pw-record --target=<monitor>` can record silence and tell you nothing

On this PipeWire setup, `pw-record --target=@DEFAULT_MONITOR@` and `pw-record
--target=alsa_output....analog-stereo.monitor` both produce **silent** captures while audio is playing —
RMS 8, against RMS 347 from `parecord --device=@DEFAULT_MONITOR@` on the same device during the same
playback. No error and no warning; it records some other node.

Use `parecord` for monitor capture. And more generally: **verify a capture by its energy, not its
header.** The silent file had the correct length, sample rate, channel count and sample width — every
field that a sanity check usually looks at was right, and only the contents were wrong.

## A component that fails to "do nothing" fails invisibly

Orbit's echo cancellation is deliberately built so that every failure degrades to "no cancellation"
rather than to damaged audio — a least-squares fit cannot diverge, a refused alignment cancels nothing, a
missing reference passes audio through. That property is why it is safe to run unattended.

It is also why three separate bugs sat undetected: the delay estimator was handed 80 ms of audio when it
needs 2 s, then 1 s when it needs 2 s, and in both cases it correctly returned `None` and the pipeline
correctly carried on. The only symptom was a log line that never appeared, which is not something anyone
notices.

If a path is designed to fail quietly, log the quiet failure at least once. "Working" and "silently
declining to work" must not look the same from outside.

## The strip's bottom edge is two index runs, and three files already said so before a fourth needed it

The top edge is `30..=60`, one range. The bottom edge is `79..=98` **and** `0..=11` — 32 pixels adjacent on
the desk and at opposite ends of the index space, because the strip enters the frame 12 LEDs in from the
bottom-right corner. Anything that lights "the bottom" as a single range lights 20 of its 32 pixels and 12
pixels of nothing.

By the time the keyboard light (#63) needed it, the same fact was already written three times — the bottom
walk in `led_region`, `BOTTOM_MID_SPLIT` for the stereo split, and a literal `(79..99).chain(0..12)` inside
an existing test. That is the shape of geometry bugs on this strip: the fact keeps being re-derived because
it is not where anyone looks for it. `wled::bottom_edge()` is now the one to use, and its tests assert
agreement with all three of the others rather than restating the numbers.

## A realtime frame sent to a strip that is `on: false` is accepted, counted, and invisible

Not a guess and not stock WLED behaviour inferred from the manual — the node's own firmware says so, in
`firmware/orbitnode/ORBITNODE_v0.1/state.h`: *"`on == false` collapses to zero rather than being handled
separately, and it applies to realtime frames too… if ambient lighting appears to do nothing, the usual
reason is that the strip is `on: false` and the frames are arriving and being scaled to black."* The same
holds for a low master brightness, because `effectiveBrightness()` scales realtime frames by it.

So anything that must be *seen* has to check the strip's power first, not merely send successfully. The
daemon's frame counter climbing is not evidence of light. The keyboard light switches the strip on and
floors `bri` at 64/255 for exactly this reason, and `apply_source` already had the same note for the
streaming modes — worth knowing that it applies to every UDP frame, including a one-shot colour.

## Anything that must survive "nothing is streaming" needs a keeper, because the hold is 2.4 s

`HOLD_SECS` is 2 s in the packet and the node adds `REALTIME_GRACE_MS` = 400 ms, after which it hands the
strip back to its own effect. That is the property the daemon *relies* on to release the strip without
saving state — and it is fatal to any override that is supposed to be permanent. The keyboard light's
keeper re-sends every 700 ms while nothing else is sending.

The cheap way to answer "is anything else streaming" is the **frame counter**, not a timestamp: if it has
not moved since your own last frame, nothing else is sending. Measured: 1.4 Hz keeping an idle strip, and
exactly 20.2 fps with screen mode running — i.e. zero added frames, because the keeper yields on the tick
after somebody else's frame.

And the cost that cannot be avoided on this hardware: while realtime holds, the node runs **no effect at
all** (`render()` in `ORBITNODE_v0.1.ino`), and `/json/info` reports `maxseg: 1`, so parking a permanent
region in its own segment is not available either. An always-on override therefore always means the daemon
owns the strip.

## Measure performance in the build you deploy

Orbit's daemon is installed with `install -m755 target/debug/orbitd`. A real-time budget test for the
echo canceller was run with `cargo test --release` and reported **0.36x realtime**; the same code in the
deployed debug build runs at **3.72x** — ten times slower and far over budget. The symptom was glitched
audio with added latency, and the number that would have predicted it existed and said the opposite.

Two habits follow. Install a **release** build of anything with a real-time constraint — there was never
a reason for a deployed service to be unoptimised. And where a component has a deadline, have it
**measure itself and degrade** rather than trusting a benchmark: `Canceller` tracks its cost and switches
off above a limit, which caught a *second* case the release build alone did not fix (0.70x under real
load, because the machine also runs training and two decoders).

## Correlating noise against noise can clear a confidence threshold

Orbit's echo-delay estimator refuses alignments below 0.35 normalised envelope correlation. With the
speakers idle it still returned **980 ms at 0.41** — against a 1000 ms search window, where real playback
measures 80 ms. There was no echo to align to; the peak simply landed wherever the noise was highest, and
the confidence test could not tell the difference.

Two cheap guards, both worth copying to any correlation-based estimator: **do not estimate when the
reference has no energy** (the question is meaningless, not merely hard), and **refuse a peak at the edge
of the search range** — that is the search running out of room rather than a measurement. Note the edges
are not symmetric: a peak at zero lag can be legitimate, and rejecting it broke the case where two
signals genuinely coincide.

## Disabling a feature must stop paying for it

Orbit's wake word can be switched off in config, and doing so left the daemon starting three voice
sidecars anyway — 3.9 GB between them, including a 3.4 GB language model with 2 GB `mlock`ed and therefore
unreclaimable. A quarter of a 15 GB machine, held for a feature that could not be used, because the
"warm the model so the first command is fast" optimisation ran unconditionally at boot.

Pre-warming is an optimisation for a feature **in use**. Gate every eager start on the feature actually
being enabled, and let the lazy path handle the disabled case — it already existed here
(`Understander::ensure`), so the gate cost nothing and freed 4.7 GB.

Worth checking for the same shape elsewhere: anything started in `main` that exists to make a feature
faster should ask whether that feature is on.

## Granting a notification listener by writing the secure setting removes every other one

`enabled_notification_listeners` is a single colon-separated string. Writing it with
`settings put secure` **replaces the whole list**, silently. On the Galaxy A17 that would have removed
Android Auto, the One UI launcher, a third-party app and Samsung Smart Mirroring — four working listeners,
with no error and no obvious symptom until something else stopped working.

Use `adb shell cmd notification allow_listener <pkg>/<cls>`, which appends. Read the existing list first
regardless; it takes one command and it is the only way to know what would have been lost.

## Samsung's One UI battery management is separate from Doze, and wins

`dumpsys deviceidle whitelist +<pkg>` exempts an app from Android's Doze. It does **not** touch Samsung
Device Care (`com.samsung.android.lool`), which keeps its own "sleeping" and "deep sleeping" app lists and
is more aggressive. It will kill a companion app's socket with the Doze exemption in place and a
foreground service running.

There is no ADB equivalent — it needs *Settings → Battery → Background usage limits → Never sleeping
apps*, by hand. On any Samsung this is the most likely explanation for "it worked and then stopped",
ahead of anything in the code.

## A safety guard that watches the clock will break correctness tests under load

Orbit's echo canceller measures its own cost and switches off above 0.5x realtime — a good property in
production, and the reason a debug-build regression was caught. It also made a *correctness* test
load-dependent: run alone it passed, and in the full parallel suite the machine was busy enough that the
guard fired, the canceller became a pass-through, and the test measured no cancellation.

The test was not wrong and the guard was not wrong; sharing one test between them was. Give the guard an
explicit opt-out for correctness tests, and test the guard itself by driving it directly — feeding it
timings — rather than by making the machine slow enough to trip it.

## An enabled notification listener already has Do Not Disturb access, without the toggle

Muting `STREAM_RING` or setting the ringer mode needs notification-policy access from API 23 on, and the
obvious conclusion is that the laptop's Silence button needs a special-access grant the user has to make in
Settings. On this phone it did not, and the reason is worth knowing because it is a *free* capability
nobody would think to look for:

    adb shell settings get secure enabled_notification_policy_access_packages   → null
    adb shell settings get secure enabled_notification_listeners               → …/OrbitNotificationListener
    NotificationManager.isNotificationPolicyAccessGranted()                    → true

An **enabled `NotificationListenerService` is granted policy access implicitly**, so it is absent from the
policy-access list and still passes the check. Orbit has held that listener grant since Phase 3 for
notification mirroring. Two consequences: check `isNotificationPolicyAccessGranted()` rather than reading
the settings list, and do not send a user to a Settings screen they do not need. It also means the ringer
mute stops working the day somebody revokes the *notification listener* — which is not where anyone would
look for it — so the refusal names Do Not Disturb access explicitly.

## `TelecomManager` gives an ordinary app the calls, but not the ringer

Worth stating together, because the three sit next to each other in the same class and only two are
reachable:

* **`acceptRingingCall()`** — `ANSWER_PHONE_CALLS`, a runtime permission. Available. And a no-op when
  nothing is ringing, unlike `KEYCODE_HEADSETHOOK`, which with no call is a media button that can redial.
* **`endCall()`** — same permission, added API 28, **deprecated API 29** in favour of an `InCallService`
  that only the default dialer may register. AOSP still enforces it against `ANSWER_PHONE_CALLS`. Keep a
  fallback rather than trusting it on an OEM build.
* **`silenceRinger()`** — enforced against `MODIFY_PHONE_STATE` *or* being the privileged dialer.
  **Unreachable at any grant a user can give.** Mute `STREAM_RING` through `AudioManager` instead, which
  is what KDE Connect's telephony plugin does.

Also: `adb shell cmd telecom` does not exist on this Samsung, and driving Telecom over Binder means
encoding a transaction whose numbering changes between Android releases. The claim that "a laptop can only
reach a call through ADB" came from generalising `phone_control`'s note about **input injection**, which is
genuinely privileged. Calls are not.

## `main.rs`'s notification dispatcher errors on an unrecognised `call-` action

`local:call-*` is matched against `answer`/`reject`/`hangup` and anything else posts a bubble saying there
is no such call action. So a fourth button on the call notification cannot simply be named `call-mute`: it
would look broken to the user until `main.rs` grew a matching arm. A name *outside* that prefix is logged at
debug and ignored, which leaves it free for a plugin to dispatch itself — `plugin/call.rs`'s Silence button
is called `ringer-mute` for exactly this reason and subscribes to `ActionInvoked` through
`DesktopNotifier::watch_local_actions`. Two subscribers to one broadcast D-Bus signal is fine; the collision
is in the *names*, not the subscription. There is a test asserting the prefix, because a well-meaning rename
is what would break it.

## A stream mute does not stop the vibration

Muting `STREAM_RING` silences the ringtone that is playing and leaves the phone buzzing on the table, which
reads as the Silence button not having worked. `RINGER_MODE_SILENT` is what stops the vibration, and
`Vibrator.cancel()` is not an alternative — it only cancels vibrations *this app* started, never the
system's ringer. So both are set, and both are restored from one recorded value. Record it **before**
touching either: the opposite order loses the restore if the process dies in between, and the failure mode
of that is a phone that has quietly stopped ringing.

## A cache keyed on "do I know?" never notices that it was wrong

Orbit asked the phone what it was capable of and stored the answer as `Option<bool>`, asking again only
when the value was `None`. Granting `ANSWER_PHONE_CALLS` and relaunching the app therefore left the
laptop holding `Some(false)` for ever — reporting the permission missing and routing through the USB
cable when it no longer needed to.

The failure is quiet because it is *conservative*: falling back to the cable looks like correct careful
behaviour, so nobody goes looking. Invalidate a capability cache when the thing that produced it could
have changed — for a peer that means **on session open**, since a reconnect is exactly when the peer has
restarted with different grants.

## `adb shell` re-expands `$` — and one real listener component contains one

`enabled_notification_listeners` on this phone includes:

```
com.google.android.projection.gearhead/…SharedNotificationListenerManager$ListenerService
```

That `$ListenerService` is a Kotlin/Java inner class, and `adb shell` hands its arguments to the
**device's** `sh`. So the obvious read-modify-write —

```bash
CUR=$(adb shell settings get secure enabled_notification_listeners)
adb shell settings put secure enabled_notification_listeners "$CUR:$NEW"   # WRONG
```

— survives the local quoting and is then expanded *again on the phone*, where `$ListenerService` is
undefined and becomes empty. Android Auto's listener is silently rewritten to a component that does not
exist. Nothing errors; the setting still looks plausible, one class name short. Done on 2026-09-08 and
noticed only because the entry was read back and compared.

Quote for the remote shell as well when a value must be passed through at all:

```bash
adb shell "settings put secure enabled_notification_listeners '$FIXED'"
```

**But the real lesson is that `ADB_SETUP.md` already said not to do this**: *"Use `cmd notification
allow_listener`, never `settings put secure enabled_notification_listeners`"* — because the setting is a
whole-list replace. `allow_listener` appends, touches nothing else, is idempotent, and cannot be
corrupted by `$`. The documented rule was right, ignored, and the ignoring found a second failure mode
underneath the first. Generalises to any `settings put` of a value read back off the device.

## A device admin granted over ADB cannot be removed over ADB

`adb shell dpm set-active-admin <component>` succeeds on a production build. Its inverse does not:

```
$ adb shell dpm remove-active-admin --user 0 <component>
java.lang.SecurityException: Attempt to remove non-test admin ComponentInfo{…}
```

`remove-active-admin` is restricted to *test* admins, so on a `user`/`release-keys` build only the user
(Settings → Security → Other security settings → Device admin apps) or the app itself can deactivate one.
Until they do, the package will not uninstall — `DELETE_FAILED_DEVICE_POLICY_MANAGER`.

Two practical consequences. **The grant is not symmetric**, so treat activating a device admin as needing
the same consent as anything else that is awkward to undo, even when the policy is as narrow as
`<force-lock/>`. And the Samsung screen for it does not answer the documented intent —
`android.app.action.DEVICE_ADMIN_SETTINGS` fails to resolve on One UI 8; the component that works is
`com.android.settings/.Settings$DeviceAdminSettingsActivity`.

## Standing up esp-matter: four traps, and one number that is not what it says

Paid for on 2026-09-08 setting up ESP-IDF v6.0.2 + esp-matter for the ESP32-C3.

**A cited size was not an image size.** esp-matter's `docs/en/optimizations.rst` gives "Used Flash
1,476,960" for the esp32c3 `light` example, and that is *code + rodata*. DRAM `.text` also lives in
flash, so the flashed `light.bin` is ~108 KiB larger — measured at 1,638,640 B. The Matter feasibility
estimate had been built on the smaller figure and understated itself by that much. **Build it and
`ls -l` the `.bin`; never budget from a documentation table.** Same shape as the `1442 + 1244` double
count the plan had already corrected once: measurement settles this, arithmetic on other people's
metrics does not.

**The IDF version pin is in CI, not in the docs you find first.** `main` and `release/v1.6.1` both pin
**v6.0.2** (`.gitlab-ci.yml:41`, `IDF_CHECKOUT_REF`); only two narrow jobs use v5.5.5. A v5.2/v5.3 guess
costs a full clone before it fails.

**Fedora's Python is too new, and the failure is indirect.** `python3` is 3.14 here; IDF v6.0.2's
`tools/detect_python.sh` prefers bare `python3` but its candidate list stops at 3.13. The fix is a shim
directory of 3.12 symlinks prepended to `PATH` — `~/esp/pybin`. The venv is named
`idf6.0_py3.12_env`, so **that shim must be on PATH for every `export.sh`**, not just at install time,
or the tooling hunts for a py3.14 env that does not exist. `~/esp/orbit-matter-env.sh` does both
exports in the right order; use it rather than sourcing `export.sh` by hand.

**`esp-matter/install.sh` does not init its own submodules.** Before running it:
`git submodule update --init --depth 1`, then
`connectedhomeip/connectedhomeip/scripts/checkout_submodules.py --platform esp32 linux --shallow` —
note the doubled path. Otherwise bootstrap fails partway. And **order matters**: source
`esp-idf/export.sh` *before* `esp-matter/install.sh`, because install.sh's closing
`pip install -r requirements.txt` (jinja2, lark, for the Matter IDL codegen) must land in the IDF venv.

**Host tools are not built by `--no-host-tool`.** `chip-cert` and `chip-tool` are therefore absent, and
`chip-cert` is required by `esp-matter-mfg-tool` for factory partitions. Building them later is a long
native build: `./install.sh --ninja-jobs 3`, and keep the job count low because memory is tight.

Harmless noise, so nobody chases it: `Kconfig:903: the choice symbol SEC_CERT_DAC_PROVIDER is defined
with a prompt outside the choice`.

## Media control that lags by "about a minute" is a stale browser long-poll, not the network

Reported 2026-09-10: controlling media from the phone over Wi-Fi felt delayed by roughly a minute.
Restarting the browser fixed it immediately, and the log then showed a command queued at
`18:25:06.373` and acted on at `18:25:06.461` — **88 ms**.

What to check before suspecting Wi-Fi, in this order, because the first two are free:

1. **Session churn** — `journalctl --user -u orbit-daemon.service | grep -E "session open|superseded"`.
   Seven events in thirty minutes is normal (each daemon restart makes a few). Constant supersedes
   would be two transports fighting; that was *not* the cause here.
2. **The link itself** — the daemon answers `Ping` locally and instantly regardless, so that proves
   nothing. Look at the timestamp gap between "queued a browser-tab command" and the following
   "media playing" line instead. That gap is the real latency and it is normally under 100 ms.
3. **The browser.** `BROWSER_TTL` is 90 s and the extension's helper holds a **long poll** — one
   request parked open. A browser that dies or suspends without closing it leaves the daemon
   believing that player is still there, so tab commands are routed at something that will not answer
   until the TTL expires. That is where "about a minute" comes from, and restarting the browser is
   the cure.

**The shape worth remembering:** the number *is* the diagnosis. A delay that matches a configured
timeout is a timeout being waited out, not a slow link — a slow link is slow by tens of milliseconds
and jittery, never by a flat sixty seconds.

Not fixed: nothing detects a long poll whose far end has gone. A heartbeat, or expiring the player
when its poll is not renewed, would turn a minute into a second. Logged rather than built because it
changes routing behaviour and the user had already worked around it.

## `nautilus-python` is installed and `gi.require_version('Nautilus', '4.0')` still fails

Fedora 44 ships `Nautilus-4.1.typelib`, not 4.0. Every nautilus-python example on the internet asks
for `'4.0'`, which raises `ValueError` — and the error reads exactly like the package is missing, so
the obvious next move is to install a package that is already installed.

Ask for the versions in descending order and take the first that works:

```python
for v in ("4.1", "4.0", "3.0"):
    try:
        gi.require_version("Nautilus", v); break
    except ValueError:
        continue
```

Check what is actually there with `ls /usr/lib64/girepository-1.0/ | grep -i nautilus` before
believing any error about the package.

## A Shell keybinding that will not bind is usually a schema the *running process* has not got

`Main.wm.addKeybinding` returning `Meta.KeyBindingAction.NONE` has two plausible causes and they need
opposite fixes: something else holds the accelerator, or the settings object's schema does not contain
the key at all.

The second is the common one after adding a new hotkey, and it is invisible from outside: the compiled
schema on disk *does* have the key (`gsettings --schemadir … list-keys` proves it), while the
gnome-shell process is still using the `gschemas.compiled` it mapped at startup. Only a logout
re-reads it — the same rule as extension JS, for the same reason.

**Distinguish them in the failure branch rather than guessing**, because guessing cost an hour here
checking for an accelerator conflict that did not exist:

```js
const known = this._settings.list_keys().includes('my-hotkey');
```

`list_keys()` reports what *this process* has. If the key is missing, it is the stale schema and a
logout is the only fix; if it is present, it is a genuine grab refusal and the conflict is real.

## A Dell that boots Windows under Secure Boot may still refuse Debian's shim

**2026-09-14, on the OptiPlex 3060 (`orbit-hub`).** A remote install was staged so Secure Boot could
stay on: Microsoft-signed shim → Debian-signed grub → Debian-signed kernel, with a one-shot UEFI
boot entry made from Windows via `bcdedit /copy {bootmgr}`. The machine rebooted and never came
back.

**The trap:** "Secure Boot is on and Windows boots" does not imply a shim will load. UEFI firmware
carries *two* Microsoft certificates and they are enrolled independently — the **Windows Production
CA**, which signs `bootmgfw.efi`, and the **Microsoft third-party UEFI CA**, which is what signs
every Linux distribution's shim. A machine shipped with the third-party CA disabled boots Windows
perfectly and rejects shim without a word. `Confirm-SecureBootUEFI` returns `True` either way, so
the check that was run could not have caught it.

**How to read the aftermath from the network**, which is the only instrument left on a headless box:

| Symptom | Means |
|---|---|
| ARP answers, ICMP dead, every TCP port shut | The NIC is powered; no OS owns an IP stack |
| Wake-on-LAN changes nothing | It is **not** asleep — WoL only acts from S3/S4/S5, so the machine is *on* and halted |

Together those say "powered on, sitting at a firmware screen" — and with no keyboard attached, a
Dell waiting on `F1` waits forever.

**The diagnostic that needs no monitor:** point grub's default entry at
`/EFI/Microsoft/Boot/bootmgfw.efi` with `timeout=0` and arm the one-shot entry again. If Windows
comes back, shim *and* grub both ran and the fault is further along (kernel, initrd, or the
installer's network). If nothing comes back, shim never executed and it is the certificate. One
reboot, one bit of information, nothing written to disk.

Related: the same ARP-without-ICMP signature already fooled this project once, during the
Wake-on-LAN work — see the entry above. ARP offload is not a sign of life.

## ArduinoOTA to the ESP32-C3 fails at 97.8% flash, and the failure point moves

**2026-09-19.** A one-constant firmware change (`MIC_MAX_READS_PER_LOOP` 8 -> 12) compiled fine —
1,281,728 bytes against a 1,310,720-byte `app0`/`app1` slot, so **2.2% of headroom and it genuinely
fits** — and could not be delivered over the air in three attempts.

The failure is always `[Errno 32] Broken pipe`, meaning the **device** closed the TCP connection, and
it happens at a **different point every time** (99%, 100%, then ~20%). That is what rules out the
obvious explanations:

* not a size problem — the image fits the slot, and `Update.begin()` would fail immediately rather
  than mid-stream;
* not an espota timeout — patching every `settimeout(10)` and the per-attempt 30 s to 120 s made it
  fail *earlier*, not later;
* not contention — the strip was switched off and the laptop's ambient stream stopped for attempts
  2 and 3, with no improvement;
* not the radio dropping — `boots` stayed at 36 and uptime kept climbing throughout, so the node
  never reset and never lost Wi-Fi.

There is **no HTTP update endpoint** on this firmware (`/update`, `/ota`, `/api/update` all 404), so
ArduinoOTA on 3232 is the only remote path.

**What this costs:** the C3 keeps reading the microphone at 14,848 samples/s against 16,000 produced,
so about 7% of audio is never captured — see `HUB.md` for the measurement. Tolerable, not ideal.

**Flashed over USB on 2026-09-19 and it took in eleven seconds** — 1,281,728 bytes written, "Hash of
data verified", `boots` 37 -> 38. The same image that would not go over the air three times went over
the cable first try, which is the clearest possible statement of where the problem is.

The serviceability cost is exactly what `HARDWARE_REDESIGN.md` §6 predicted: the board had to be
physically reached, BOOT held and RESET pressed. That is the argument for bringing USB to the
enclosure edge, not for retrying OTA.

**Do not keep retrying OTA on a 97.8%-full image.** A half-written image bricks the room's LED
controller, and recovering it needs the same USB session the fix does — so the downside is real and
the upside is 7% of audio.

---

## A comment can claim a guarantee the control flow does not give

`capability::laptop::probe_ambient()` set `wled_reachable` on this line:

```rust
// Probed regardless of HyperHDR's answer: the two are independent routes to the same strip, and the
// manifest should say which of them is available rather than only asking about one.
a.wled_reachable = crate::integration::wled::Wled::new().addressable().await;
```

The comment is right about the intent and the line is in the wrong place. It sat *after* the
`TcpStream::connect("127.0.0.1:19444")`, after the `write_all`, after the read loop — **three early
returns** stand between the top of the function and it. So it is probed regardless of HyperHDR's
*answer*, and not at all when HyperHDR does not *listen*.

Invisible on the laptop, which runs HyperHDR. Found the first time the daemon ran on a host that does
not: the hub logged *"ambient lighting: no LED backend answered — … the strip did not resolve
directly"* while `curl http://192.168.1.30/json/info` from that same host returned HTTP 200 in
**20 ms**.

Fixed by moving the probe above the connect. The general shape is worth keeping: **an early return
added later silently un-does an unconditional statement made earlier**, and the comment asserting the
guarantee is what makes it hard to see, because it reads as a claim already checked.

Note also what `addressable()` actually tests — `lookup_host` on the UDP target. For a literal IP
that is a parse, not a reachability test. It answers "do we have an address for the strip", which is
what the manifest field means; it is not evidence the strip is powered.

## Two `orbitd` instances cannot make two relays latch together — but not for the reason in the daemon

`integration/esp.rs` documents its enforcement point clearly:

> ONE worker, draining sequentially. This is the enforcement point for constraint 2: with a single
> consumer there is no arrangement of callers that can make two relay commands leave here at the same
> moment.

That is true and it is **per process**. Running a second daemon on the hub creates a second worker
with its own `last_relay` clock, and the two know nothing about each other. A filesystem lock would
not help either — they are on different machines.

The invariant survives because the **device** enforces it. `handleSetRelay()` in `NODEMCU_v1.5.ino`
does not drive the pin:

```c
// Through the queue, not straight down the wire: enqueueAction() applies the inrush stagger,
// which is the whole reason relays are not allowed to latch together on a shared supply.
enqueueAction(on ? (uint8_t)(relay) : (uint8_t)(relay + 4));
```

Every HTTP relay request from any controller lands in the one queue that `loop()` drains no faster
than `staggerDs` (15 ds measured live on the node). So the hardware rule holds for N controllers,
and the daemon-side spacer is a second layer rather than the load-bearing one.

**This was already the situation before the second daemon.** `orbit-room.py` on the hub has been
firing relay HTTP requests independently of the laptop's daemon since the voice work started. The
device queue is why that was never a hazard.

**The residual is a dropped action, not an inrush.** The ESP's queue is 12 deep and each daemon caps
itself at `MAX_PENDING = 8`, so two saturating daemons can offer 16 and the device will refuse four.
That is a lost command with a reason, which is the right failure.

---

## A second daemon on the LAN silently steals the phone's session

**Cost: the phone/laptop link, for roughly a day.** Symptoms as the user reported them: the phone
shows a laptop connected, the laptop shows no device, no media information, no unlock prompt.

What had happened is that the phone was connected to **`orbit-hub`** and had been for hours —
reporting battery to it every five minutes — while the laptop had logged *zero* contact from the
phone in an hour. Two daemons announce on the same LAN, both answer the phone's broadcast, and the
phone attaches to one of them. Nothing arbitrates.

**Why it presented as "the laptop is broken" rather than "the phone connected to the wrong host":**

* `protocol/discovery.rs:28` hard-codes `device_type: DeviceType::Laptop`. It is not derived from
  anything. So the hub announced itself to the phone **as a laptop**, and the app had two entries
  that both looked like the laptop. (`DeviceType::Desktop` exists and is never constructed.)
* Every plugin the user would have noticed is one the hub genuinely cannot serve, so the link looked
  dead rather than misdirected: no MPRIS players on a headless box, so no media; no
  `/etc/orbit/unlock.pub`, so no unlock prompt.

**The diagnosis that works, and it is two commands.** `orbitctl peers` on *each* host, and the
phone's device id is either under a live fingerprint or `<not connected>`. Comparing the two is
instant and unambiguous; reading the laptop's log alone only tells you the phone is absent, which is
the symptom and not the cause.

**Recovery:** stopping the hub's daemon returned the phone to the laptop in **10 seconds**, with no
action on the phone at all. So the phone does re-elect — it simply has no reason to prefer the right
host.

**The general rule.** `protocol::Identity` carries `tcp_port` with a comment saying it is there so
several instances can run, and the two daemons did discover and announce to each other correctly.
Peer-to-peer discovery working is not the same as *arbitration* existing. Before running a second
instance again, the hub needs a way to be a room controller without presenting itself to phones as a
general peer — that is a feature, not a setting.

---

## The USB cable poisons the remembered address, and only ever shows up off the LAN

`OrbitService.connectCandidates` puts a loopback address **first**, correctly: `127.0.0.1` in a peer's
advertised list means an `adb reverse` tunnel is open, that is the fastest route in the house, and
unlike every other candidate it cannot hang — the kernel accepts or refuses in microseconds.

Then `openLink` ends with `rememberPeer(peer, addr)`, and `addr` is whatever worked. Plug the phone
in, and the laptop's remembered address becomes **`127.0.0.1`**.

The daemon's own comment already says what that is worth to anyone else:

> `127.0.0.1` means the *peer's* loopback, so to any device not on the other end of the tunnel it is a
> refused connection and a wasted attempt.

So after the cable comes out, the phone's "try the remembered address first" fast path can only ever
fail, and every reconnect falls back to waiting for a UDP broadcast.

**On a LAN this is invisible** — the broadcast arrives a moment later and everything works. It is
fatal exactly where the remembered address is the only mechanism there is: **over Tailscale, where
the broadcast never arrives at all.** A bug whose entire visible surface is the case you cannot test
from your desk.

Found while checking whether `#51` Phase 2 already worked. Read straight out of the phone's prefs:

```xml
<string name="last_addr_1dabe30…">127.0.0.1</string>   <!-- the laptop -->
<string name="last_addr_69c5d79…">192.168.1.10</string> <!-- the hub, which has no cable -->
```

Fixed by not letting a loopback connection overwrite the stored address — ids and port are still
recorded, so only the address survives the cable. Verified both ways: with the tunnel dropped the
phone relearned `192.168.1.101`, and with the tunnel restored it linked over the cable and *kept*
that address, logging `linked over the USB tunnel; keeping the previously known address`.

## A link can be up while the phone believes no laptop is paired

`lastKnownPeer()` refuses to return a peer whose certificate was never pinned, and it is right to:

> a remembered address for a device whose certificate was never pinned is not something to reconnect
> to unprompted

But `OrbitTls.TofuTrustManager` only *records* the fingerprint it saw. Nothing pins it. The only call
to `client.pin()` in the whole app is in the Trust flow in **More**, so a phone that has been talking
to its laptop for weeks over TOFU still has **no `pinned_fingerprint_*` key at all**.

Two consequences, and neither looks like its cause:

* The home card reads **"No laptop paired"**, `linked to null`, transport `no route` — while the chip
  beside it says `linked` and the battery and media figures on the same card are live and correct.
* **The remembered-address fast path never runs.** It is gated on the pin, so every reconnect waits
  for a broadcast. On a LAN that costs seconds; over Tailscale it is the difference between working
  and not.

Not fixed in code, deliberately. Auto-pinning on first use would make the app trust a certificate
nobody compared, and the whole point of the Trust screen is that a human compares fingerprints. The
fix is one tap by the user; the bug is that nothing ever tells them it is needed.

---

## The ESP8266 can go deaf outbound while staying perfectly articulate inbound

**Symptom, as reported:** "the app can't send any command, but if I change the state otherwise — from
the ESP or physically using the switch — the app does react to show the state."

That is an exact description of the fault and it points at the wrong layer, because a UI that shows
live state *looks* connected. The break was `NodeMCU → Arduino` only. `Arduino → NodeMCU` never
stopped.

**The one command that settles it, and it does not involve the phone or the daemon at all:**

```
curl "http://192.168.1.20/api/setRelay?relay=2&on=1"; sleep 5; curl http://192.168.1.20/api/state
```

If the reply is `{"ok":true}` and `relays` does not move, everything above the ESP is exonerated in
one step — app, daemon, link, Tailscale, all of it. Checking `/toggleRelay` too costs one more line
and rules out the endpoint: both go through `enqueueAction`, so if *neither* moves a relay, the ESP's
own web page cannot work either, and no amount of looking at Orbit will help.

**What misleads, in order:**

* `esp command sent` in the daemon log is printed **only on HTTP 200**, so it proves the ESP
  *accepted* the command, not that anything happened.
* The ESP's own log ring records `Night light on` from `handleSetRelay`, which runs `addLog` next to
  `enqueueAction` — again before anything actuates.
* `q: 0` looks like a drained queue and is: `runAction` ran and wrote to `Serial2`. The bytes simply
  went nowhere.
* Read the log ring from the **right end**. It is newest-first; skimming its tail shows hour-old
  entries and invites the conclusion that nothing was received at all. That misread cost a diagnostic
  round here.

**What it was not**, each eliminated: baud (9600 both sides), protocol (`{"ON":n}`, and `ARDUINO_v1.5`
parses exactly that, so the v1.5/v1.6 skew is not it), and the AVR bridge (`armed:false,
streaming:false` — it re-`begin()`s both instances at 57600 and restores 9600 on close, and in any
case `stateSerial` was decoding 9600 fine throughout, which it could not do at the wrong rate).

**The fix was a power cycle of the ESP**, by the user, after the above had been eliminated. `boots`
88 → 89. The board had been up 9.4 hours and its previous reset reason was `Exception`. So the
working theory is that the `Serial2` SoftwareSerial TX instance degrades or stops after a fault while
the separate `stateSerial` RX instance carries on — consistent with `avrbridge.h`'s own warning that
multiple EspSoftwareSerial instances on this board are delicate enough that a third one crashed it
outright.

**Therefore: reboot the ESP before inspecting wiring.** A loose `D5 → Arduino RX` jumper produces an
identical signature, and this was very nearly diagnosed as one — which would have meant opening the
enclosure of a mains-wired box to fix a problem a power cycle clears.

---

## `org.gnome.ScreenSaver.SetActive(false)` unlocks the session. It does not raise a prompt.

**This shipped as a remote unlock bypass for about nine hours on 2026-09-21, in `screenmirror.rs`.**

The reasoning that produced it was plausible and entirely untested:

> `unlock` does not unlock anything. It asks GNOME to drop the screensaver shield, which starts the
> greeter's PAM conversation, which is where `orbit-unlock-helper` lives — so the phone gets its
> ordinary fingerprint prompt and the human authorises it exactly as if they had touched the laptop.

Measured, with the state checked at every step rather than only at the end:

```
lock-enabled=true, lock-delay=0, session 2 (wayland)
  after `loginctl lock-session`      LockedHint=yes   ScreenSaver=true
  one SetActive(false)               LockedHint=no    ScreenSaver=false
  unlock plugin counters             0 prompts raised, 0 signatures returned
```

`LockedHint` is logind's own view, so this is not a screen blanking or a shield animation — the
session genuinely went from locked to unlocked, with no fingerprint, no PAM, no challenge.

**Why, and it is structural rather than a GNOME bug.** The session bus is *inside* GNOME's trust
boundary: anything already on it is by definition the person sitting at the machine. The daemon lives
on that bus. Exposing one of its operations to a network peer silently converts "the user is here"
into "a paired phone said so" — and in this case replaced a hardware-backed, biometric-gated,
replay-protected unlock with nothing at all.

**The general rule this is an instance of:** a daemon on the session bus holds the user's full local
authority. Every op it exposes to the network has to be read as *"would I let a remote peer do this
with no further proof?"* — not as *"is this a reasonable thing for the daemon to do?"*, which is the
question that was asked here and which has a different answer.

**Two process failures worth naming, because the bug needed both:**

* The doc comment asserted the safety property in detail and confidently. Prose that explains *why*
  something is safe reads like evidence that it was checked.
* The first test of it checked `LockedHint` only *afterwards*, saw `no`, and nearly concluded the
  session had never locked. The user asked "are we sure it gets locked? maybe it just turns off the
  screen" — which is exactly the right question, and answering it properly is what turned a vague
  suspicion into the measurement above.

Removed on both sides. A remote unlock is still wanted; the shape it must take is the daemon
verifying a fresh signature against `/etc/orbit/unlock.pub` — the same check `orbit-unlock-helper`
already performs — and only then touching the screensaver.

---

## A systemd *user* service could not exec a setuid helper, and the reason was never found

`orbit-greeter-wake` is installed in a system path and opens `/dev/uinput`, which is root-only. The
obvious design — setuid-root, following `orbit-unlock-helper` — worked from a shell and failed from
the daemon with `cannot open /dev/uinput: Permission denied (os error 13)`, every time.

Eliminated, in this order, each by measurement rather than reasoning:

| suspect | result |
|---|---|
| `NoNewPrivileges=yes` in the unit | removed; runtime `NoNewPrivs: 0`; still failed |
| `RestrictSUIDSGID=yes` (documented as implying the above) | removed; still failed |
| filesystem mounted `nosuid` | `/` is `rw,relatime` in both namespaces |
| SELinux | both `unconfined_t`, `ausearch` shows no AVC denials |
| setuid bit lost in the daemon's mount namespace | `-rwsr-xr-x root root` when read through `/proc/PID/root` |
| `/dev/uinput` replaced in that namespace | the real device, `crw------- root root` |

Isolated far enough to be maddening and no further: under `systemd-run --user`, **plain worked**,
`--property=RestrictSUIDSGID=yes` failed, `--property=NoNewPrivileges=yes` failed. Yet with both
removed from the real unit, and `NoNewPrivs` reading 0 on the running daemon, it still failed.

**Resolved by not needing privilege at all.** A udev rule gives the device to the desktop user:

```
KERNEL=="uinput", SUBSYSTEM=="misc", OWNER="rohi-s", MODE="0600", OPTIONS+="static_node=uinput"
```

`OWNER=` rather than a group, deliberately: adding the user to `input` needs a full logout before an
existing session sees it, and this has to work on a machine nobody can log in to. The helper is now
an ordinary 0755 binary, and the daemon's `NoNewPrivileges` and `RestrictSUIDSGID` are **back on**,
because nothing needs them off any more.

**What it costs, stated plainly:** any process running as this user can now synthesise input,
including at the lock screen. That is a real widening of what a compromised user process can do. It
is bounded by being one file — `rm /etc/udev/rules.d/99-orbit-uinput.rules`, reload, trigger.

**The lesson for next time:** when a privileged mechanism fights the process manager, ask whether the
privilege is needed at all before spending an hour on the fight. The udev rule was reachable from the
start and is the design most tools in this space (ydotool, wtype) already use.

## Where an unlock button belongs is not where the unlock is needed

First implementation put "wake the greeter" behind the *mirror* flow: request a capture, get told the
screen is locked, be offered an unlock. It was built there because that is where the lock was first
noticed, which is a bad reason. The user's correction:

> this feature shouldn't work only when mirroring, but can have buttons on home screen or somewhere
> to trigger that action, so that even for other control, i don't have to go to mirroring first to
> prompt for unlock

Right, and obviously so in hindsight: the usual reason to unlock a laptop remotely is the *trackpad*,
or a command, or simply that it is locked. Routing that through a mirror is a detour through a
feature you did not want.

It is now a tile on Home. Safe to press at any time because the daemon refuses it unless the screen
is genuinely locked — without that guard the helper's Escape and Space would type a space into
whatever has focus, which is how an always-visible button becomes a document editor.

**The related trap, which cost two failed test rounds:** the mirror viewer opens the bulk stream
*directly* and never sends the `request` packet, so a lock check added to the `request` handler did
nothing for the real flow. The capture actually fails much deeper, in `stream/mod.rs`, as Mutter's
`Session creation inhibited`. Checking a condition on the path you read is not the same as checking
it on the path that runs.

## The microphone settings were right; the room changed under them

**2026-09-24.** Wake detection stopped completely. Every counter said the service was healthy —
`stream_ok: true`, `datagrams` climbing, `recent_rms` 370–1100 — and the detector scored **0.000 on
every frame** for hours with nothing logged.

Four things were ruled out by measurement, and the numbers are worth keeping because each is a
tempting place to stop:

| suspect | test | result |
|---|---|---|
| the wake model | reference clip straight into `Model.predict()` | **0.998** |
| the ffmpeg filter chain | same clip through the live `-af`, 48k stereo in | **0.998** |
| the signal level | same clip attenuated to peak 800 … 32493 | **0.998 at every level** |
| `speaking_now()` gating frames | `recent_rms` is written in the same block as the score | nonzero, so `predict` was running |

**The mixer had not drifted.** `Input Source`, `Headset Mic Boost` and `Capture` were all exactly
what `HUB.md` documents. What changed was the room: the floor at capture 45 measured **rms 1617**
against the **94** those settings were calibrated against on 2026-09-20. About **25 dB** louder.

That is enough to break everything downstream, because two thresholds were chosen against the quiet
room:

* **The wake score collapses.** Reference wake word mixed into the *real* current room noise and run
  through the *real* filter chain — the only test that measures the thing we actually care about:

  ```
  capture 45   quiet speech 0.247   normal speech 0.984      <- quiet speech MISSES (threshold 0.6)
  capture 36   quiet speech 0.980   normal speech 0.997
  capture 28   quiet speech 0.997   normal speech 0.998
  capture 20   quiet speech 0.999   normal speech 0.999
  ```

* **The speech gate sticks open.** Post-filter room floor against `SPEECH_RMS`:

  ```
  capture 45   median 1303   p95 2309   100.0% of frames over SPEECH_RMS=260   <- always "speech"
  capture 28   median  240   p95  642    46.8%
  capture 20   median   90   p95  282     8.1%
  ```

  At 100% the follow-up window opens a capture on room noise alone, `quiet_since` never sets, so
  every capture runs to the 8 s ceiling and Whisper is handed 8 seconds of noise. That is where
  `"Don't forget to like, comment, subscribe and share!"` came from — it was never a Whisper bug.

**Settled on capture 20 and `SPEECH_RMS` 400.** Note this *contradicts* the capture 45 in `HUB.md`,
and that is not a mistake in either place: 45 genuinely gave the best SNR in a quiet room, but SNR is
not the objective — wake score is, and more ADC gain buys nothing once the noise rises with it.

Three things worth carrying forward:

* **Calibrate against the objective, not a proxy.** Every earlier setting here was chosen by SNR.
  Mixing the wake word into real room noise and scoring it took ten minutes and answered directly.
* **Thresholds tuned to one room are not settings, they are measurements with an expiry date.** Both
  `SPEECH_RMS` and the capture gain silently stopped being right when the room got louder — and then
  the replacement constant stopped being right ten minutes later when it got quiet again. Measured
  post-filter floor on this one microphone inside a single hour: **1303, then 90, then 10.** No fixed
  number survives that, which is why the gate is now `max(3 x floor, SPEECH_MIN)` against a floor
  measured continuously. The two failure modes are mirror images and both were seen here: a gate
  under the floor opens a capture on room noise and hands Whisper 8 s of nothing; a gate over the
  speech level never sees the user at all and hands Whisper the same 8 s of nothing. The transcript
  is empty either way, so the symptom does not tell you which one you have — `noise_floor` and
  `speech_thr` in `/health` do.
* **After `systemctl stop orbit-wake` releases `hw:0,0`, a capture started within a second reads
  ~35 dB low** — `rms 269` where a settled read of the identical config gives `rms 15332`. That false
  reading cost an hour here and sent the diagnosis to the wrong pin entirely. Wait ~2 s before
  believing any level recorded off this card.

## "Free in the firmware" is not "free on the board"

**2026-09-25.** The C3's OLED went on GPIO 8 because nothing in the firmware claimed it: the encoder
holds 0/1/7, LED data is 3, the I2S mic is 4/5/6, and 9 is the download strapping pin. That reasoning
was sound and the conclusion was wrong — **on the C3 SuperMini, GPIO 8 carries the onboard blue LED**,
whose series resistor then sits across the I2C data line.

It does not fail cleanly, which is what made it interesting:

```
boot probe at 0x3C    ACK       -> the panel really did answer
rescan seconds later  nothing   -> the bus is dead
onboard blue LED      flickers  -> I2C traffic is toggling GPIO 8
```

A quiet bus works; a bus under sustained transfer does not. Either symptom alone is ambiguous — a
flickering LED looks like a status light, and a dead bus looks like a loose wire. Together they name
the pin. SDA moved to GPIO 2.

The rule: a pin table derived from source tells you what the *firmware* uses. What the *board* wires
to that pin is a separate question, and on cheap dev boards the answer is often an LED, a flash chip
or a strapping resistor.

## A driver's begin() is not a presence check

Same day, same display. `Adafruit_SSD1306::begin()` allocates its framebuffer, sends the init
sequence and returns true. It does **not** verify that anything acknowledged. With no panel wired at
all it returned true, the firmware rendered 20 frames a second into nothing, and `/api/face` reported
`"face":true` to the hub — so the user was told the display was working while holding an unconnected
cable.

The fix is three lines and should be the default habit for any I2C peripheral:

```cpp
Wire.beginTransmission(FACE_I2C_ADDR);
if (Wire.endTransmission() != 0) { g_faceOk = false; return; }   // nothing ACKed
```

Worth extending, as here, to scanning the whole 7-bit range and reporting the first responder: a
panel strapped to an unexpected address and an absent panel are indistinguishable if the only
question you ever ask is the address you expected.

## Counting files with a shell glob silently lies above ~30,000

**2026-09-25.** `ls dir/*.wav | wc -l` returned **0** for a directory holding **38,492** files. The
glob expands to one argument per file and the expansion exceeded `ARG_MAX`, so `ls` never ran; the
`2>/dev/null` that was there to suppress "no such file" hid the error too.

Acting on that zero produced a completely wrong diagnosis: that openWakeWord's `--generate_clips`
wipes its output directory and regenerates from scratch, that the stage is therefore not resumable,
and that doubling a corpus costs the full generation time. **All three were false** — the stage was
topping up normally, from 30,799 toward 60,000, exactly as upstream documents. An earlier revision of
this file asserted otherwise and is retracted.

Use `find dir -name '*.wav' | wc -l`, which passes no filenames as arguments, or `ls -U dir | wc -l`.
Both were correct here. The failure mode is worth remembering because it is silent, it only appears
at scale, and the wrong answer is a plausible number rather than an error.


## An ONNX model with external weights cannot be preserved by renaming it

**2026-09-25.** These wake-word exports keep nine tensors in a sibling `hey_orbit.onnx.data`, and the
path to it is recorded **inside the graph**. Two obvious ways to keep a copy both fail, and neither
fails loudly:

* Renaming only the 13 KB `.onnx` keeps a graph with no weights. The next training run rewrites
  `.onnx.data`, and the "preserved" model silently becomes the model that replaced it. This destroyed
  a 0.894-recall model here; it was noticed only because the restored copy scored 60% — identical to
  its replacement, which is exactly what should have been suspicious and wasn't.
* Renaming **both** files is equally broken. `hey_orbit.onnx.30k-best` still points at
  `hey_orbit.onnx.data`, so it loads whatever owns that name now. A comparison of two model versions
  run this way was **one model, scored twice**, and produced a table plausible enough to nearly get
  written up as a finding.

The only form that survives is a **directory per version with the canonical filenames inside**:

```
models/v30k/hey_orbit.onnx        models/v60k/hey_orbit.onnx
models/v30k/hey_orbit.onnx.data   models/v60k/hey_orbit.onnx.data
```

Check it by hashing the `.data` files. Distinct md5s mean genuinely distinct weights; identical ones
mean the comparison is measuring nothing. `tools/score-wake-honest.py` prints the hash beside every
result for this reason.

## A dry test set cannot see the failure the user is reporting

Every recording used to train and evaluate the wake word was made *for the recorder* — spoken
deliberately, close to the microphone. Measured on the same held-out clips, degraded synthetically:

```
dry, as recorded              82% recall   median 0.995
desk at distance, 12 dB SNR   71%          median 0.986
across the room, 6 dB SNR     59%          median 0.751
```

Reverb alone costs 11 points, attenuation alone costs 11, and together with noise they cost 23. The
median is the more useful number: it holds near 0.99 until the far-field case, then lands on the
threshold itself. **Up close the model is emphatic; across the room it is merely undecided** — and no
single threshold serves both, which is precisely the reported symptom.

A test set that contains only the easy condition will report a model as fine while the person using
it repeats themselves four times. `tools/score-wake-honest.py` scores at three distances for this
reason, and the far column should be read as a floor on the damage rather than a measurement of it —
convolution reproduces a room's reverberation but not microphone directionality or speaking angle.

## `boundsInRoot()` clips, and an overlay measured late is misplaced

Two traps met building the cover's flight from Home to Media (`ui/ArtFlight.kt`), each visible only in
a frame-by-frame screen recording:

* **`LayoutCoordinates.boundsInRoot()` is clipped to every ancestor.** A node on a pager page that is
  still off screen reports an empty rect at the origin, not its real place. Anything that animates
  *toward* a node should use `Rect(positionInRoot(), size.toSize())`.
* **An overlay that is composed together with the animation it draws measures its own origin one frame
  late.** Until then it places its content as though it started at the top of the screen — off by the
  camera cutout (100 px on the SM-A176B) since the app's content is now padded below it. Keep the
  container composed permanently and draw into it; an empty `Box` costs nothing and takes no touches.

## `Plugin::start` is never called

The registry registers and probes; it does not start. A plugin whose background work lives in `start`
simply never does it, with no error — `battery.rs`'s change loop sat unused for weeks while its doc
promised instant charger updates. Anything that must run in the background is launched from `main.rs`
after the registry is built (`deskmedia.spawn_watcher`, `dnd.spawn_watcher`, `battery_laptop.start`).

## `RecordMonitor` goes silent behind a fullscreen window — this bit twice

Measured for the strip on 2026-08-25 (0.0 fps) and hit again by the phone mirror on 2026-09-30 (82 s of
nothing). A fullscreen surface is scanned out directly; Mutter records that only for DMA-BUF streams, in
the pre-paint hook (`meta-stream-source-monitor.c`). A shared-memory `video/x-raw` stream gets frames
only when the stage is painted — a cursor move, a notification, leaving fullscreen. **Use `RecordArea`
over the monitor's logical rectangle for anything that must keep receiving frames.** Input binding is a
separate session and can stay on the connector.
