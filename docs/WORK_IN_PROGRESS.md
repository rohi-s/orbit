# Work in progress — known-broken, deliberately parked

Written 2026-08-21, when the project moved to the UI phase. Everything here is a real fault that is
understood well enough to fix and has been left on purpose, so that the UI work is not blocked behind it.

Each entry says what is wrong, how far the diagnosis got, and what it would take to finish. The point is
that none of these should have to be re-diagnosed from scratch later.

> **Reorganised 2026-08-24.** Completed items moved to `CHANGELOG.md`; the ordered list of everything still
> outstanding lives in `BACKLOG.md`. What remains here is the long-form detail for work that is **parked,
> in flight, or accepted as a limitation** — the things that need more than one line to explain.

---

## Phone as a webcam — WIP

Parked by the user: "the webcam still doesn't work really well, it needs its own fixes, but right now we
will park it."

**Fixed already and verified:** the `videorate` stall. MediaCodec emits no VUI timing, so `h264parse`
reported `framerate=0/1` and `videorate` held every frame waiting for a successor to rate it against,
pushing only at EOS — the device delivered exactly one frame ever. With `videorate` and the sink's
framerate caps removed, an independent consumer measured **29.5 fps** with three consecutive frames
differing, so the pipeline itself now works.

**What is still wrong:**

- `/dev/video9` belongs to OBS. `card_label="OBS Virtual Camera"`, pinned by
  `/etc/modprobe.d/99-phoneintegration-v4l2loopback.conf`. So Orbit's camera appears under OBS's name in
  every application, which is very likely why it was reported as absent rather than mislabelled, and it
  collides with OBS if that is ever running.
- `exclusive_caps=1` means the node advertises no capture side until Orbit is streaming, so an app opened
  *before* the webcam starts can never list it. Correct behaviour for the module, wrong order of
  operations for a person.
- `max_buffers=2` starves consumers — GStreamer read 28.8 fps against ffmpeg's 22.5 on the same stream.
- PipeWire and portal-based apps see nothing at all: WirePlumber probed the node at boot while it was
  output-only, so it holds a Device with no Source node and never re-probes.
  `systemctl --user restart wireplumber` while streaming does create the Source — a workaround, not a fix.
- The phone's `cameraserver` sometimes dies mid-session (`Binder died unexpectedly`). Orbit re-acquires
  the camera and frames stop, while `orbitctl streams` still reports `pipeline=running`.

**To finish:** give Orbit its own loopback node (`devices=2 video_nr=9,10`,
`card_label="OBS Virtual Camera","Orbit Phone Camera"`, `exclusive_caps=1,0`, `max_buffers=4`) which
needs root, *plus* a daemon change — `capability::laptop::probe_virtual_camera` takes the first loopback
node it finds and would keep choosing OBS's.

## Frame and stream health count the wrong thing — WIP

Not user-visible on its own, but it is why the webcam bug survived for weeks and why a dead camera still
reports healthy. `Status::bytes` counts bytes written into a child process's *stdin* and
`pipeline_running` only asks whether that child is alive. Neither can see a pipeline that accepts input
and emits nothing.

**To finish:** count frames leaving at the far end — frames written to the V4L2 device, frames decoded by
the viewer — and have a stalled producer fail loudly instead of reporting `pipeline=running`.

## Merge `com.rohit.roomcontrol` into the phone app — decided, not started

**Decided 2026-08-21**, by the user, unprompted and unambiguously: "its a definite yes btw". This closes
the question `PROJECT_PLAN.md` had left open since the plan was written.

So the copy in `legacy/roomcontrol-android/` is now a **source to merge from**, not something parked
pending a decision. It is Kotlin and already uses Compose, which is what the new app uses, so this is a
merge rather than a rewrite.

**Why it is listed here rather than done:** it lands squarely in the UI phase. Its screens are the room and
device controls, which is exactly the surface being designed now, so merging it before that design exists
would mean porting screens twice. Do it as part of the UI work, not before it.

Worth reading first: `docs/archive/RECON.md` §6.4, which assessed the extension counterpart and set the argument
this decision follows.

## Asked for on 2026-08-21, during the UI phase — not started

Three features the user raised while reviewing the UI design. Recorded here so they are not lost between
the design and the build.

### A pannable trackpad while mirroring the desktop

The user's words: "a pannable trackpad when mirroring the desktop. normally the trackpad works as pointer
and the bar as scrollbar, but when pan mode is on, the fingers works for panning, and the slide bar for
zooming."

So the trackpad gains a **pan mode** toggle. In it, the two existing surfaces change meaning rather than
gaining new ones: the pad pans the mirrored view and the right-edge strip zooms it. Worth noting the design
symmetry — the strip is already a one-axis control, so zoom is the natural second job for it, and the pad is
already a two-axis control, so panning is the natural second job for that.

This is a *view* transform on the phone, not input sent to the laptop, so it should need no daemon change
at all — which also means it can be built independently of everything else.

### "Same tab" for search-and-play — WIP

Opening a searched result in a **new** tab is trivial. Reusing the *same* tab means Orbit remembering which
tab it opened and replacing that one, which is a genuinely different mechanism. Shipping new-tab first and
marking same-tab as work in progress is the honest split, and that is how the UI shows it.

### Mute and Do-Not-Disturb, each device from the other — asked 2026-08-21, not started

Two related quick controls the user asked for, recorded together because they share a surface: a mute
toggle for each device reachable from the other's controller, and a DND switch so the laptop can be told
to stop popping notifications.

**Both directions are possible — checked, not assumed:**

| | mechanism | state today |
|---|---|---|
| Laptop mute | `wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle` — the same tool `deskmedia` already uses for master volume | trivial, nothing new needed |
| Laptop DND | `gsettings set org.gnome.desktop.notifications show-banners false` — this **is** GNOME's Do Not Disturb | read `true` on this machine; no permission needed, fully scriptable |
| Phone mute | `AudioManager` on the stream already being controlled | trivial |
| Phone DND | `NotificationManager.setInterruptionFilter()` | possible, but needs **`ACCESS_NOTIFICATION_POLICY`**, which Orbit does not currently declare. It is a special access the user grants in Settings, not a runtime prompt — so it needs its own row in the permissions list with an explanation, the way notification access already has one |

The user was unsure whether the phone half was possible: it is, with that one caveat about the permission.

**Design note for when this is built:** mute is a *toggle* and DND is a *mode*, and they should not look the
same. Muting is instant and reversible with no consequence; DND silences things the user may then miss.
Worth showing DND's state prominently while it is on, so it is never left on by accident — the same
reasoning that made the ongoing link notice a status line rather than a fire-and-forget action.

### Per-tab media players — NOT possible with Firefox. Measured 2026-08-21.

The design assumed one browser tab is one media player, so three tabs would give three independently
controllable players. **That is false for Firefox**, and it was measured rather than reasoned:

```
before:  org.mpris.MediaPlayer2.firefox.instance_1_2777      (one)
opened a second YouTube video in a new tab, waited 12s
after:   org.mpris.MediaPlayer2.firefox.instance_1_2777      (still one)
```

`orbitctl dm` likewise reported a single player throughout. Firefox publishes **one MPRIS instance per
browser process**, representing whichever media session is currently active — not one per tab. So a
per-tab player list cannot be built on MPRIS, however the UI is arranged.

**What is genuinely true, and worth keeping:** per-*application* targeting is real and already supported.
Firefox, VLC and anything else each publish their own MPRIS name, and `deskmedia`'s commands already take
an optional player id (`dm play [player]`). The "one plays at a time" behaviour also remains meaningful
across applications. It is only the *tab* framing that is wrong.

**Correction, same day.** The first version of this note said a browser extension was "a real piece of work
and a second install, which is why it is recorded rather than attempted". That was written without checking,
and it was wrong: a **WebExtension is already a planned deliverable**. `docs/ORBIT.md` lists it as
"WebExtension (Firefox + Chromium) — real in-player media control, **per-tab metadata**, exact playback
position for handoff, send-tab both directions", and `PROJECT_PLAN.md` marks it an "independent track, can be
built in parallel". So per-tab players are not impossible in this project — they are waiting on a component
that was always in the plan. The user caught this.

**Action taken, and it needs no UI compromise.** The list is built **source-agnostic**: it appears only when
two or more things are playing and otherwise collapses to a single focused player with the search field.
That behaviour does not care whether a source is an application or a tab, so it is correct today with
MPRIS-per-application and stays correct unchanged when the extension starts supplying per-tab sources. Only
the *label* was wrong — nothing says "tab" or counts tabs; each row names its source.

Because of that, no terminology had to be hidden and nothing needs revisiting when the extension lands: the
same list simply has more rows in it.

**What MPRIS alone can and cannot do**, for the record: one MPRIS name per browser *process*, so Firefox and
Chromium both report a single player each however many tabs are playing. Per-application targeting is real
and already implemented. Per-tab needs the extension.

### Two slider styles on one screen — cosmetic, found 2026-08-21

The Media tab shows both at once and they do not match. The playhead in `NowPlaying.kt` is hand-drawn — a
thin track with a round thumb and a deferred `offsetFraction` so a drag invalidates layout rather than
composition. The laptop-volume row a few dp below it uses Material 3's `Slider`, whose current design draws
an active track, a **gap**, a bar-shaped thumb, another gap, and a stop-indicator dot at the far end.

Worth writing down that this is not a bug and the first read of the screenshot was wrong: the vertical bar
is the M3 thumb and the dot at the right is the stop indicator, both correct. The problem is only that two
slider vocabularies sit on one screen.

**Fix, when it is worth doing:** extract the playhead's track into a shared `OrbitTrack(fraction, onSeek)`
and use it for both. It cannot be done with `SliderDefaults.colors` — the gap and the stop dot are
structural in M3, not tinted. Deferred because it is a refactor across two files for something nobody
reported, and the reported defects (landscape, the joystick) outrank it.

### Frequency-positioned brightness instead of flat halves — asked 2026-08-21, future task

The user's words: "can we make the half of rectangle to split color gradient based on the hertz like base and
treble and middle, right now entire half shows same color, but instead we can do something like that we will
lit entire strip but not with high brightness, the brightness will be on focused area based on the hertz,
that determines the position."

So instead of each half being one flat colour, the **whole strip stays dimly lit** and a **bright region moves
along it**, its position set by where the energy is in the spectrum — bass at one end, treble at the other,
mids between. Brightness becomes the carrier of information rather than colour alone.

Why this is a good fit for the hardware and this codebase rather than a novelty:

- The sidecar (`tools/orbit-ambient.py`) **already computes bands** — it does the FFT in numpy and reports
  three per channel, which is exactly the input this needs. No new capture work.
- The strip is addressed per pixel on the direct-WLED path (`set_halves` builds a full DRGB frame naming
  every LED), so a positional gradient costs the same bandwidth as a flat fill. It is only arithmetic.
- A dim floor plus a bright focus reads well on a bias light specifically, where the wall is doing the
  diffusing.

Things to decide when building it, all of which the existing geometry already answers:

- **Which axis is frequency.** With true per-edge splits now in place, each half is a path from the bottom
  through the side to the top, so "bass low, treble high" maps naturally onto the vertical — and it agrees
  with the edge-VU mode's existing metaphor rather than fighting it.
- **How wide the bright region is.** Too narrow reads as a dot chasing the music; too wide is the flat fill
  again. A gaussian falloff over roughly a fifth of the half is the obvious starting point.
- **Keep the stereo split.** The left half follows the left channel's spectrum and the right the right's, so
  a hard-panned mix still looks hard-panned — which is the property the current mode was built to have.
- **The floor is not zero.** "Lit but not with high brightness" is the whole idea: an unlit strip with one
  bright patch is a different, worse effect.

Deferred at the user's request — "the split you may edit now, but the color gradient, put it in future task."

### Notification ripple on the top edge — asked 2026-08-21, future task

The user's words: "when a notification pops in, its animation we will show only on the top edge of led,
led(s) moving from middle to far ends, you get what i am saying? rest of the led will stay as they are
acting."

So: a notification arrives and a pair of lit pixels runs **outward from the centre of the top edge to both
ends**, while every other LED carries on doing whatever it was doing.

**The geometry is already known.** The top edge is indices `42–72`… no — from the counted layout it is
`30–60`, 31 LEDs, and its centre is index **45**, with 15 pixels to each end. A pleasing coincidence worth
relying on: the left/right channel split falls between 44 and 45, so the top edge's centre *is* the screen's
centre. The two runs are `45 → 30` and `45 → 60`, mirrored.

**The architectural point, and it is the whole difficulty.** "The rest stays as it is" means this cannot be a
separate WLED command — it has to **composite into the ambient frame**. The direct path sends all 99 pixels
about twenty times a second, so anything written by a separate call is overwritten within 50ms. The effect
therefore belongs *inside* the frame pipeline: take the frame ambient was about to send, overwrite only the
top edge's affected pixels, send that. Anything else fights the frame rate and loses.

Consequences worth deciding up front:

- **It must work with ambient off too.** Then there is no frame to composite into, so the effect needs a
  base to draw over — the strip's current static colour is the honest choice, and it has to keep sending
  frames for the animation's duration or WLED's hold timer reverts to its local effect mid-ripple.
- **Overlap with edge-VU mode.** That mode uses only the two vertical edges, so the top is free and the
  two compose without conflict. Perimeter mode uses the top, so the ripple temporarily overrides it there —
  which is correct, and is why the effect is scoped to one edge rather than the whole strip.
- **Two notifications close together.** Either queue them or let the second restart the run; a half-finished
  ripple plus a new one starting from the centre reads as a glitch. Deciding this is cheaper than debugging it.
- **Which notifications.** Every mirrored notification would be constant motion on a busy phone. The
  notification plugin already classifies and demotes, so reusing that judgement beats inventing a second
  rule.

### The ESPs are independent of the laptop, and the UI should say so — specified 2026-08-23

The user, on finding that room control stops working when the laptop is off:

> this control doesnt work when computer is not connected, but i will tell you the esp8266 is independant of
> others and also esp c3 is independent of others. yes some feature are dependent but still we should be
> able to control the lights even if computer is not connected but esps are rechable.

**This is a real architectural point and it is currently wrong.** Everything routes through the daemon —
`OrbitRoom` sends over the paired session and `plugin::lights` talks to the hardware. That was a deliberate
choice with a good reason (the ESP has no authentication of any kind, so the daemon is the auth boundary and
the paired TLS session is the gate), and it also means the phone can control the room from anywhere it can
reach the *laptop*. But it makes the laptop a single point of failure for two devices that do not need it.

The honest tension: a direct phone→ESP path is exactly the "second client" that the relay stagger's brownout
guard warns about, **and** it puts an unauthenticated device back on the open network as the only gate. Any
fallback has to answer both. Options worth weighing when this is picked up:

* Direct HTTP only for *reads*, and keep actuation through the daemon. Cheap, safe, and covers "I want to see
  the state" but not "I want to turn the light on".
* Direct actuation with the stagger reimplemented on the phone. Duplicates a safety-critical rule in a second
  place, which is how the two drift apart.
* Firmware-side serialisation, so the stagger cannot be defeated by *any* client. The most correct answer and
  the only one that scales past two clients; it needs an ESP8266 firmware change, which is OTA-able.

**Deferred by the user** ("fixing the esp control not working when computer is off is also a thing of
future"). Recorded so the reason it is not simply an oversight is on the record.

### Traffic-light status rings around the settings button — specified, deferred

Three concentric rings (or one ring split in three) around the top-right settings button: innermost the
laptop link, middle the ESP32-C3, outermost the ESP8266. Bounce on state change, a rotating wave while idle
so they never sit still, bounce on press.

Extended 2026-08-23: on entering any screen, **that screen's own ring bounces and shows a text label to its
right** — outside all three rings, to keep the composition — saying online or offline in the appropriate
colour.

The data already exists: `plugin::lights` reports `esp_reachable` and the strip's state separately, and the
link state is on `OrbitBus`. So this is presentation only. Deferred by the user ("this ring thing is for
another time").

Note the design consequence worth keeping: **every control stays interactive even when its device is
unreachable.** The user is explicit — "we will be able to interact to any button even if they are not
reachable" — with the rings carrying the status instead of controls disabling themselves. That is the
opposite of the current behaviour, where an unreachable ESP replaces the whole pane with a notice.

### A sparkle transition on the strip's encoder button — asked 2026-08-23, for whenever the C3 is reflashed

> "when we press the button for the rotary encoder to turn it on or off. it should turn on or off in a
> pattern of sparckle, liek you know if turnign off random leds starts to turn off, make an efect is
> flickerrign of leds till everyone turns off. same for turing up. kind of sparkle."

So the encoder button's on/off is not a step but a **dissolve**: LEDs extinguish in a random order with a
flicker until the strip is dark, and fill back in the same way. Conditional on the ESP32-C3 being
reflashed, which it has not been — `firmware/orbitnode/ORBITNODE_v0.1/` compiles but its own README says
"never run on hardware", and the encoder's rotation is wired but unused by the currently-flashed WLED
(only its button is read). So this belongs in `orbitnode`'s `effects.h`/`ui.h` and costs nothing until the
flash happens.

Design notes so it is not rediscovered: a random *order* is what makes it read as a sparkle rather than a
wipe, so shuffle an index list once per transition rather than picking randomly per frame (picking per
frame makes the last few LEDs take unboundedly long). Keep the whole transition well under a second —
this is an acknowledgement of a button press, not an animation to watch. And it must be interruptible:
pressing again mid-dissolve should reverse from wherever it got to, not queue a second transition.

### A control panel for the browser extension — asked 2026-08-23, future task

> "to make teh browser extension a rich one. with control panel to control few things, like for example,
> the per tab volume currently lives in mobiel app only, but i want the control somewhere in teh laptop as
> well. so either the gnome pop up or the browser extension"

The asymmetry is real and worth stating: **per-tab volume and seek exist only as things the *phone* can
drive.** `browser/` reports per-tab state up and accepts commands down, but there is no laptop-side surface
for it at all — the laptop can only reach MPRIS, which cannot express a tab (one instance per browser
*process*, measured).

Two candidate homes, and they are not equivalent:

* **The extension's own popup.** Closest to the data — it already holds the per-tab list — and needs no new
  IPC. But it is only reachable while the browser is focused, and it dies with the temporary add-on load
  until AMO signing happens.
* **The GNOME popup.** Reachable from anywhere, and `quicksettings.js` already exists as a grid. But the
  per-tab list would have to travel extension → native host → daemon → D-Bus → Shell, which is four hops
  for a volume slider, and the popup is deliberately a *status* surface (`island.js` argues this itself).

Worth deciding against the settings-page work rather than in isolation: if the local settings page gets
built, a laptop-side media panel is another route on the same server and the hop count stops mattering.

### The wake button becomes a power button once the laptop is up — asked 2026-08-23, future task

Today's Wake-Laptop tile is only ever useful when the laptop is *off*, and it stays there looking
actionable when it is on. The user wants it to become the opposite control:

> "the wake pc button will cahgne to other option when the pc is on. that will be sleep button that makes
> the laptop to go to sleep. long pressing it will bouces it and instead ask tap again to hibernate. long
> pressign that will cancel it (or a delay of 10 seconds) or maybe the hibernate option can be shown as
> pop up with a clean icon, because below it we will give an optoin to shutdown instead, pressign that will
> change the hibernate icon (tappign the icon make it hibernate) to a shutdown icon (again tappign it will
> shutdown) and long pressign it will cancel the operation"

So one tile, state-dependent, with an escalation ladder. Two shapes were offered and the second is the
better one — a popup with two icons beats a hidden long-press chain, because the destructive options are
*visible* rather than discovered:

* Laptop **off** → the tile is Wake (unchanged, already works via the ESP's `/wakeSystem`).
* Laptop **on** → the tile is Sleep. A tap sleeps it.
* **Long press** → a popup, not an immediate action. It offers Hibernate and, below it, Shutdown. Each is
  an icon that must be tapped a *second* time to fire, and the first tap on Shutdown swaps the icon so it
  is unmistakable which of the two is armed. Long press, or a 10 s timeout, cancels.

The design rule worth keeping from the user's own wording: **the escalation is deliberately two-step for
everything irreversible.** Sleep is one tap because it costs nothing; hibernate and shutdown are arm-then-
confirm because getting them wrong costs an unsaved document or a trip to the desk. Same reasoning the
voice-command layer already applies — a command that drives hardware has to match completely.

Mechanism, so it is not re-researched: all three are `org.freedesktop.login1` calls on the system bus
(`Suspend`, `Hibernate`, `PowerOff`), which the daemon can already reach with zbus. **Check
`CanHibernate` before offering it** — it returns `no` on a machine without adequate swap, and an offered
button that cannot work is worse than an absent one. The daemon's existing "unavailable, with a reason"
convention covers this exactly. Note also that hibernate on this machine is unverified and Secure Boot is
disabled (Phase 0), so this needs one real test rather than an assumption.

Reachability is the other half: after a sleep the laptop is gone, so the phone must not treat the
disappearing link as a fault. The room controls' offline handling is the same problem and the two should
share whatever answer the traffic-light rings settle on.

#### Sparkle addendum, 2026-08-23 — the software half is NOT blocked on the flash

The user extended the request: *"i want the sprakle fade to work when we press teh physical button or turn
it on or off from software level."*

Those two halves have very different costs, and it is worth not conflating them:

* **Physical encoder button — blocked on the flash.** That button is read by whatever firmware is on the
  ESP32-C3, and the daemon is not in the loop at all. There is no way to make a local button press produce
  a daemon-rendered animation. So this genuinely waits for `orbitnode`, and belongs in its `ui.h`/`effects.h`.
* **Software on/off — buildable today, against stock WLED.** The realtime DRGB path already streams
  per-pixel frames at ~20 fps and `integration::light` now has an explicit per-pixel paint entry point
  (added while building screen-following). So a sparkle dissolve is just a short sequence of computed
  frames followed by the real `{"on":false}` — shuffle the 99 indices once, extinguish them in that order
  over ~400 ms with a little flicker, then send the actual power-off. On the way up, send `{"on":true}` at
  the strip's target brightness first and fill in from black.

The ordering matters in both directions and is the only subtle part: powering **off** must animate *before*
the off command (afterwards there is nothing lit to animate), and powering **on** must send the on command
*before* the fill (otherwise the frames land on a strip that is off and nothing shows). Note also that
`HOLD_SECS = 2` means the strip reverts to its own effect ~2 s after frames stop, so the final state write
has to be the last thing sent, not the first.

Doing the software half first is also the cheaper way to settle the timing and the shuffle, since it can be
iterated without a flash — and the firmware version can then copy a curve that is already known to look
right.

#### Correction, 2026-08-23 — Orbit Node IS flashed, and the sparkle belongs in firmware

Two errors to record, because both were confidently reported and both were wrong.

**1. "Orbit Node compiles but has never run on hardware" was stale.** It is flashed and has been running
since 2026-08-22. The device says so itself:

```
{"ver":"0.16.0-orbit","name":"Orbit Node","brand":"Orbit","product":"Orbit Node","orbit":"0.1.0",
 "arch":"esp32c3","core":"v5.5.5","leds":{"count":99,...},"fxcount":30,"palcount":13,
 "mac":"de:ad:be:ef:00:0a","uptime":114642,"ip":"192.168.1.105"}
```

The MAC matches `backup/README.md`'s exactly, the uptime (31.8 h) matches the recorded flash date, and
slots 100/101/102 really are `Orbit Room Level` / `Orbit Room Bands` / `Orbit Sunrise`. `fxcount:30` is
also the explanation for the "30 effects" the phone's catalogue has been showing all along — 30 non-RSVD
of 103 slots, exactly as `effects.h` intends.

**Two things hid it, and both are worth knowing.** The strip's IP moved to **192.168.1.105**, so every
probe of the hardcoded `192.168.1.30` failed — and because the docs record the strip's Wi-Fi as stalling
one request in three, the failures looked like the known flakiness rather than a wrong address. The daemon
was unaffected the whole time because it resolves `wled.local`. And orbitnode **deliberately keeps the
mDNS hostname `wled`** (`config.h`: so nothing downstream needs changing), so the hostname does not
distinguish the two firmwares either. The reliable discriminator is `/json/info`'s `brand`/`product`/
`orbit` fields.

**2. The sparkle transition does not belong on the laptop.** The earlier note here proposed rendering it
daemon-side over the realtime path, and said the physical-button half was blocked on a flash. Both wrong,
and for the same reason: put it in the firmware at the point where power changes and **one implementation
covers every trigger** — the encoder button, `/json/state`, the legacy `/win&T=`, the daemon, the WLED
app. A laptop-side version could only ever have covered the software half, because the encoder button is
read locally and the daemon is not in the loop.

Built as `setPower()` in `state.h`, now the single funnel every power change goes through (`ui.h`'s button
and knob, `api.h`'s four sites). Three details decide whether it reads as a sparkle rather than a wipe, all
noted in the code: the dissolve order is **shuffled once per transition** (picking randomly per frame is
the coupon-collector problem — the last few LEDs wink out long after the rest), it **reverses rather than
queueing** when interrupted, and **brightness is held up for the duration** because `effectiveBrightness()`
returns 0 the instant `state.on` goes false, which would make the whole off-dissolve invisible. The mask
composites *after* the effect or realtime packet has painted, so switching off during ambient lighting
dissolves the ambient image instead of cutting to black first.

Compiles at 62% flash / 15% RAM (`esp32:esp32:esp32c3` with `CDCOnBoot=cdc,FlashSize=4M,PartitionScheme=no_fs`),
essentially unchanged from before. **Not yet flashed** — it is OTA-able (ArduinoOTA, hostname `wled`,
password `admin`) but the animation cannot be judged without eyes on the strip.

## Screen-following bias lighting — WIRED UP AND VERIFIED ON HARDWARE 2026-08-23

The previous pass landed the hard parts and stopped before anything could turn them on: the capture
pipeline (`stream::pipeline::screen_grab`), the per-LED screen-region mapping (`integration::wled`) and
the per-pixel paint entry point (`integration::light::LightStream::set_pixels`) all existed and were
tested, and `ambient.rs` still knew only two modes. There was no engine, no mode, and no way to select
one. That is now done, and it was verified against the real strip (Orbit Node on the ESP32-C3 at
`wled.local` → 192.168.1.105) rather than reasoned about.

**`Mode::Screen`, and a second engine behind it.** The two music modes read the audio monitor; screen
mode reads a Mutter ScreenCast. Those are different captures, so `Mode::family()` names the distinction
and `Ambient::switch_mode` is the only place a restart can happen — within a family the mode is still an
atomic re-read on the next frame with nothing respawned. Verified both ways: `perimeter → edge` logged
one line and kept streaming; `perimeter → screen` logged "the new mode needs a different capture" and
was live 725 ms later.

**The engine keeps its own clock, and that is not optional.** Mutter emits a buffer on damage, not on a
timer — measured on this machine, capturing 1920x1080 on HDMI-1: **4.6 fps** against an idle desktop and
**30.7 fps** against animation. WLED reverts to its own effect 2 s after the last realtime packet, so a
consumer clocked by arrivals would drop the lighting whenever the picture held still. The engine ticks at
20 fps and re-sends the newest frame; measured at the strip end, **20.4 fps** delivered.

**Cost, measured, 20 s samples:** the grabber is 2.0% of one core idle and **12.2% of one core** while
the screen is animating — which independently reproduces the previous pass's `videoscale method=4`
figure (3.9 ms/frame × 30.7 fps). Two concurrent consumers of the same monitor cost 14.2% and 14.5%
each, so **nothing is shared** between screencast consumers. HyperHDR is out of scope now (disabled,
inactive, and the firmware it integrated with has been replaced by Orbit Node), so there is no second
grabber on this machine and nothing to stop.

**No connector is hardcoded.** The choice is `manifest.compositor.monitors.first()`, which the capability
probe already orders active-and-primary first for exactly this reason, overridable with
`ORBIT_SCREEN_MONITOR`. With the lid shut it selects **HDMI-1**, confirmed in the log. Both failure paths
were exercised: `ORBIT_SCREEN_MONITOR=eDP-1` reports *"Failed to record monitor: Monitor not active"* and
`=DP-9` reports *"names a monitor this machine does not have. It has: HDMI-1, eDP-1"* — in both cases
`screen` comes back `available: false` with that reason rather than failing on tap.

**Smoothing is derived, not picked.** `tools/orbit-ambient.py` uses ATTACK 0.55 / RELEASE 0.12 at 25
updates a second; a coefficient is per *frame*, so reusing those numbers at 20 fps would make screen mode
visibly slower than the music modes. `1 - (1-k)^(25/20)` gives 0.63 / 0.15, and a test pins the
derivation so a retune on either side is caught.

### The phone's source selector

`plugin::lights` now answers one question the daemon previously could not: *what is driving the strip*.
Three subsystems each held a piece and none of them is the answer — `derive_source` is that reasoning,
pure and tested. Two facts worth keeping:

* **"ambient is running" is not "music is driving the strip."** The audio path hands the strip back after
  1.5 s of silence and either path can spend 15 s failing every write, so liveness is derived from *when
  a frame last landed* (`Ambient::live_mode`), not from the frame counter — which counts attempts and
  keeps rising throughout an outage.
* **"the stream stopped" is not "off."** `HOLD_SECS` is 2 s and then the strip resumes its own effect, so
  only `{"on": false}` is off. `off` and `static` are separate sources for that reason.

**Two findings that only the hardware could give, both now fixed:**

1. **Availability must not be vetoed by a busy HTTP server.** With screen mode streaming to the real
   strip, `/json/state` stopped answering inside the 1.5 s cap — and inside 8 s — because the ESP32-C3's
   web server is starved by our own frames. Every source therefore read *"unavailable: the strip is not
   answering"*, including the one with an asterisk next to it marking it as currently running. Fixed:
   when frames are landing we have proof, and the strip-wide veto is lifted.
2. **`strip` is `null` exactly when the selector matters.** Same cause. So the source block is published
   twice from one computed value — merged into `strip` (the contract the phone codes against) and as a
   sibling `strip_source` that a silent strip cannot take away. Changing what `strip: null` means was the
   alternative and is worse: a null power flag rendering as *off* is a silent wrong answer.

**Fixed, and the reason a mode switcher would have hit it immediately:** `ambient off` straight back `on`
answered *"ambient audio is already running"*. `stop()` now wakes the loop through a `Notify` and waits
for it to be gone; `start()` waits out a draining engine rather than refusing it. Measured on hardware:
`off` returned in 24 ms and `on` succeeded 742 ms later.

**Also fixed, found by pointing a stub at it:** `ORBIT_WLED` is documented as accepting a test stub, but a
stub cannot bind port 80 without root — and `host:port` broke the realtime path only.
`format!("{host}:{REALTIME_PORT}")` produced `127.0.0.1:8080:21324`, which does not resolve, so ambient
lighting refused to start against a stub that was answering perfectly. `Wled::udp_target` strips the port
now (IPv6 literals included) and there is a test for it.

**`orbitctl light` now exists.** It never did, while `hyperhdr.rs::self_test` told the user to run
`orbitctl light clear` and the orbitnode README's bring-up checklist called for `orbitctl light status`,
`effect rainbow` and `selftest`. Every one of those instructions was unrunnable; the D-Bus methods behind
them have existed since Phase 4, so nothing was missing but the verb.

### The notification flash, honestly

`{"op":"notify_flash","on":bool}` gates `Light::flash`, persisted in `~/.config/orbit/lights.json`.

**Two things the brief got wrong, and they matter.** First, *nothing on the notification path calls
`flash`* — `plugin::notification` does not touch the lights, so this gates the HTTP and D-Bus flash entry
points and any future wiring, not an existing behaviour. Making a notification actually flash the strip is
a one-line change in `plugin/notification.rs`, deliberately not made because that file was outside this
task's files.

Second, the flash *was* invisible while streaming, exactly as suspected: realtime UDP has no priority
model, so a bare `set_color` was overwritten by the next ambient frame 50 ms later and the `clear()`
scheduled for later is a no-op on this backend by design. Rather than ship a toggle over nothing, the
flash is now recorded on `Light` and **composited into the ambient frames** — the only mechanism available
where whatever arrives last wins is to *be* what arrives last. Measured against a frame-counting stub
while screen mode streamed: **31 consecutive frames carried the flash colour, spanning 1.47 s** of a
requested 1500 ms, and the picture returned afterwards. With the toggle off, not one frame changed.

### Left unverified

* **Nobody looked at the wall.** Every claim here is from logs, frame counters and the strip's own
  `/json/state`; the *appearance* of screen-following on the 99 LEDs behind the monitor has not been seen
  by a human. The geometry it uses is the same unit-tested mapping as before.
* `LightStream::set_pixels` on the HyperHDR backend degrades to the frame's mean colour. Untested and now
  untestable here — that backend cannot start against this strip and HyperHDR is out of scope.
* The daemon under test was run from `daemon/target/release/orbitd`; `~/.local/bin/orbitd` is still the
  older build and was restarted as it was found. Installing is a copy.

### Screen bias lighting picks colour less richly than HyperHDR did — noted 2026-08-24

The user, after seeing the native screen-following mode on the wall: *"the scren bias system is not as rich
in picking colors as hyperhdr was, so will need to investigate later on."*

Recorded rather than guessed at, but the likely causes are worth writing down so the investigation starts
somewhere:

* **The sampling geometry is a flat average.** `wled.rs` gives each edge LED a rectangle `EDGE_DEPTH` (15%
  of the screen's short axis) deep and takes the mean. A mean is exactly what washes colour out — a region
  containing a saturated red object and a grey background averages to dull pink, where HyperHDR's default
  is closer to a dominant-colour choice. Worth trying a weighted or most-saturated-wins reduction before
  anything else.
* **No saturation or gamma treatment.** HyperHDR applies configurable saturation gain, gamma and a black
  threshold per channel. Orbit currently sends the sampled mean straight out, so mid-tones land dimmer and
  flatter than the eye expects on a wall.
* **The grid may simply be too coarse.** The capture is downsampled before it reaches the mapping (see
  `stream::pipeline::screen_grab`'s cell grid); if a cell is larger than an LED's region, several LEDs
  share one averaged value and the strip loses spatial detail.
* **Smoothing is derived from the audio path's ATTACK/RELEASE** (`0.63/0.15`), which was tuned for music.
  Screen content changes differently and the same constants may be over-smoothing.

None of this is measured yet. The first cheap experiment is to compare a screenshot's dominant edge colours
against what the strip actually shows, which needs no hardware access beyond a photo.

### The old roomcontrol GNOME popup had the better design — noted 2026-08-24

*"we gotta refer to one already installed snome pop up/button that was for the light control- its design is
much better thant he current one."*

That is `roomcontrol@rohit.local`, the extension `PROJECT_PLAN.md` §1.9 decided to fold in and
`WORK_IN_PROGRESS.md` records as "decided, not started". It has been cited three times in `extension.js`
as a *precedent* for teardown discipline and poll-only-while-open, but its **visual** design was never
mined — and the user's judgement is that it is better than what Orbit's popup has now.

So the merge is no longer only about removing a duplicate ESP poller. **Read its light-control UI before
redesigning Orbit's**, and treat it as the reference rather than starting from the current popup. Its
source is in `legacy/roomcontrol-android/`'s sibling — the Shell extension half, not the Android app —
and Phase 2's "menus need a visual pass" item is where this lands.

### The two-surface split, and naming the user-facing parts — proposed 2026-08-24

The user's architecture call, and it resolves a question the settings-page note left open:

> "create a simple console or quick control int eh gnome top bar/popup. but keep enriched setting or
> options or not daily used thing or the editor of scanned images in an anotehr window or browser on local
> port - which will be accessible by clicking on an icon or text of more options in teh gnome pop up."

So **two surfaces, split by frequency of use, not by subject.** The popup carries only what is touched
daily; everything else — the long tail of settings, the scanned-document editor, anything needing room to
breathe — lives on a page served on the existing loopback HTTP server, reached by one "more options"
affordance. That matches the settings-page note's own conclusion (another route on `automation`'s server,
not a new process or port) and it retires the phone's Settings screen too: both become links to the same
place rather than a second hand-built UI.

**Naming.** The user wants the user-facing parts named so they are easy to refer to. Recommendation, and
the reasoning matters more than the words:

| Part | Name | Why |
|---|---|---|
| The laptop-hosted rich page | **Barycentre** | The user's own suggestion and the better of the two they offered. A barycentre is the point two bodies mutually orbit — which is precisely what a hub for a phone, a laptop and two microcontrollers is. "Central Control" could be any product; this one could only be this project. |
| The top-bar capsule | **Island** | Already its internal name (`island.js`) and already the glanceable-status surface. Renaming it would cost the connection between the code and the conversation for no gain. |
| The quick-control popup under it | **Deck** | As in flight deck: the small set of controls you actually fly the thing with day to day. Short, and it contrasts cleanly with Barycentre — Deck is what you touch, Barycentre is where you configure. |
| ESP32-C3 (LED strip) | **Orbit Node** | Existing, flashed, already in the firmware's own strings. Leave it. |
| ESP8266 (relays, fan, IR) | **Relay** | It literally drives the relays, and a relay is also a comms hop — accurate in both senses, which is rarer than it sounds. |
| The performance matrix | **Telemetry** | It is already conceptually telemetry; the name just makes it sayable. |
| Schedules / alarms | **Ephemeris** | A table of future times — exactly what the ESP's ten alarm slots are. |

**One caution, deliberately recorded.** Every name is something to learn, and a name that does not map
cleanly makes conversation harder rather than easier. The user's scope is right: name the **surfaces a
person touches**, and resist naming internals. `orbitd`, the plugin registry and the transport layer are
better off staying descriptive — nobody says "the Barycentre is failing to reach the Relay's optocouplers"
and means it more clearly than the plain version.

Avoid **Bridge** for any UI surface: `avrbridge.h` already owns that word for the Arduino OTA path, and two
meanings of "the bridge" in one project is exactly the confusion naming is supposed to prevent.

### 2026-08-25 — v1.6 verified, three fixes, and three things parked by the user

**`ARDUINO_v1.6` is flashed and the relay-measurement defect is gone.** Measured with the same probe as
the original diagnosis, so the numbers are directly comparable:

| Condition | Before | After |
|---|---|---|
| Idle, 12 Hz polling | 9/293 = **3.1%** | **0/291 = 0.0%** |
| Two concurrent pollers + fan changes | 67/327 = **20.5%** | **0/668 = 0.0%** |

Zero spurious all-off readings under the exact load that previously produced one in five. Hoisting
`getOptoState()` out of the 50 ms gate was the whole fix. **The daemon-side filter in
`integration/esp.rs` is now redundant** — `Esp::suppressed_readings()` should stay at zero, and if it ever
climbs, something regressed. Keep it: it costs nothing and it is the detector.

#### Parked by the user, with the reasons, so none of these is revisited by accident

* **Arduino OTA — dropped.** *"dont bother about it. its a waste of time i feel."* Recording the one fact
  that was missing so it is not re-researched if this ever comes back: the board is **ATmega328P (5V,
  16 MHz)**, which is ATmegaBOOT at 57600, so `BOOTLOADER_BYTE_ADDR 0x7800` was **correct**. The bridge
  itself is built and proven to move bytes both ways; the untested step is whether the jump lands. Nothing
  is wrong with the work, it simply is not worth the remaining time.
* **The sparkle is finished.** *"its good, you may close that thread, the time is fine."* 900 ms and an
  8-LED flicker band stand.
* **AC screen — parked, and for a hardware reason rather than a priority one.** *"i am not really bothered
  about is because i knowt hat the ir led is broken right now. so the ui is not really gonna server any
  good purpose."* **The IR LED is physically broken.** That is worth knowing well beyond this screen: every
  AC path in the system — the 12 IR buttons, the `runAction` ids 15–26, the voice AC commands, any schedule
  chaining an AC action — is currently a no-op at the hardware. It will look like a software fault to
  anyone who tries it.

#### Fixed: the strip screens flickered, and no screen stayed interactive

Two symptoms, one cause, and it is the mistake worth remembering: **`onPacket` built a brand-new `Room()`
from every packet, so any field the device had not answered was erased.**

The user: *"the strip mode page glitches a lot? it says not avaiable, and screen flickers by hiding all
buttons and then coming back sayign nothign is replying to it."*

The strip's HTTP server **stops answering whenever the daemon is streaming pixels at it** — which is most
of the time anyone is looking at these screens. So `strip` arrived null every couple of seconds, every
strip field went null, and `StripScaffold` swapped the entire pane for "The strip is not answering", then
back, then away again.

The rule now: **a device that did not speak does not get to erase what it last said.** Retention is keyed
on the whole sub-object being absent, not on an individual field being null — if the ESP answers and says
the fan speed is unknown, that is a fact and it is kept. Only silence is papered over, and
`espReachable`/`stripAnswering` report it rather than pretending.

And the related complaint, now also fixed — *"i also want my app screen to be intereactive even when tehy
are not avialble. you didnt do it yet, keep that in mind"*, which was fair. `LightsPane` did
`return@Column` when the controller was quiet, deleting every control from the screen. It now shows the
notice and **carries on drawing the controls**. Nothing special was needed for the "discard on reconnect"
half of the original brief: a tap records a guess, the guess expires after `OPTIMISM_MS`, and a real
reading overwrites it. That behaviour was already correct — the bug was only that there was nothing to tap.

#### Built: the traffic-light rings

Three concentric rings around the top-bar settings button — innermost the laptop link, then the strip, then
the room controller, inside-out because the link is what the other two depend on.

Three states, not two. **`null` is *unknown*, and it is not offline**: with the link down the phone cannot
know what the ESPs are doing, so red would be inventing a fact and green would be worse. Unknown draws dim
grey, matching the `noDaemon` colour the extension already uses for "no daemon at all, which is a different
fact from disconnected".

One subtlety that would have shipped as an immediate false alarm: the strip's ring is driven by
`stripAnswering || stripLive`, **not** by freshness alone. The strip stops answering HTTP exactly while it
is being streamed to, so a ring keyed on the last read would sit red through every second of ambient
lighting. If frames are landing the strip is alive by definition, and that is the stronger signal.

**One deliberate deviation from the brief.** It asked for the label to sit to the *right* of the rings. The
settings button is the rightmost element of the top bar, so there is nothing to the right of it but the
screen edge — the label is immediately to the left instead, which keeps what the instruction protected (the
words outside the rings, composition around the icon untouched) and is the only side with room.

**Not yet seen running:** no ADB device is attached, so the APK is built but uninstalled. The rings, the
retention fix and the interactive panes are all unverified on a real screen.

#### The rings, refined the same day — arcs that turn, and a label that lines up

Two corrections from seeing it on screen, both from the user:

**1. Rotating arcs, not closed circles.** *"the ring should be curvy curcular when idle. rotating on its
axis. you know teh mordrn thing."* Each ring is now an open arc with a round cap, and the three turn at
**different rates in alternating directions** — three arcs sharing one rate read as a single rigid object
spinning, which is the opposite of the intended effect.

Motion now carries the state before colour does, which is the better ordering because a person notices
movement stopping faster than a hue changing:

| State | Reads as |
|---|---|
| healthy | turning, nearly closed arc — motion means working |
| unknown | still, dim, and a **wider gap** — incomplete information, drawn incompletely |
| fault | still, red, nearly closed, breathing — stillness plus a closed ring feels *stuck* rather than busy |

**2. The label was low, and too quiet.** *"the text should be centered and in alignment with the centre of
the ring"* — it was a direct child of the app bar's Row, which is `Alignment.Bottom` in portrait (correct
for a title sitting on a baseline, wrong for a label that must line up with the middle of a circle). Now
paired with the rings inside their own `CenterVertically` Row, which is the only arrangement where that
holds regardless of how tall the title block is. Size up to 13 sp semi-bold: it is the one element on the
bar that means something is wrong, and at caption size beside three coloured rings it lost that argument.

**Verified on the device**, both states. Healthy: three green arcs with gaps at differing angles. Fault
(daemon stopped): outer ring red with the label level with the ring's centre, inner two dim — *unknown*,
not offline, which is the distinction the whole three-state design exists for. Rotation confirmed by
pixel-diff rather than by eye: **1198 px changed in the ring region over 1.2 s while a static control
region changed 0**, so it is real motion and not capture noise.

**One thing the screenshot caught that a code read had not:** the header comment claimed the laptop link
was the *innermost* ring and the code had always drawn it outermost. The layout is kept and the comment
corrected — the code's order is the better one, because the link ring physically **encloses** the other
two, which is exactly the dependency: with the link down the inner two are unknowable rather than offline,
and a ring that contains them says so better than one nested inside them.

---

# 2026-08-25 — screen-following colour, and the connector choice

Two complaints, both about the native screen-following mode that replaced HyperHDR:

> "i tested it out and it doesnt work. it snot picking up the rigght color or what i don tknow. it snot
> rich enough, i want you to investigate hyperhdr in depth to get those colors back."

> "it stoped working yesterday when i switch to my external monitor. oof i want it to by default switch
> to my external samsung monitor whenever available. idk how but it is working right now"

## What HyperHDR's configuration actually contained

The install is still present (`hyperhdr-22.0.0~44~beta2-1.x86_64`, `/usr/bin/hyperhdr`, unit disabled)
and its database survived at **`~/.config/HyperHDR/db/hyperhdr.db`** — a SQLite file, not JSON, with one
row per settings group. The instance was last used 2026-08-24T13:30, i.e. right up to the switchover.

The headline finding is not any individual number, it is this: **checked against HyperHDR's own shipped
schema defaults, every value in the `color`, `smoothing` and `blackborderdetector` rows is the default.**
Those rows are written out in full at first run, so they all *look* deliberate. The only groups the user
ever edited are `ledConfig` (the LED-layout wizard) and `device` (the strip's address).

| Setting | User's value | Shipped default | Edited? |
|---|---|---|---|
| `color.imageToLedMappingType` | `advanced` | `advanced` | no |
| `color.channelAdjustment[0].gamma` | **1.5** | 1.5 | no |
| `color.channelAdjustment[0].saturationGain` | 1 | 1 | no |
| `color.channelAdjustment[0].luminanceGain` | 1 | 1 | no |
| `color.channelAdjustment[0].backlightThreshold` | 0.0039 | 0.0039 | no |
| `color.channelAdjustment[0].backlightColored` | true | true | no |
| `color.sparse_processing` | false | — | no |
| `blackborderdetector.enable` | **false** | false | no |
| `smoothing.type` | `HybridRgbInterpolator` | same | no |
| `smoothing.time_ms` | **150** | 150 | no |
| `smoothing.updateFrequency` | 50 | 50 | no |
| `smoothing.stiffness` / `damping` | 150 / 26 | 150 / 26 | no |
| `ledConfig.classic.hdepth` | **15** | 8 | **yes** |
| `ledConfig.classic.vdepth` | **5** | 5 | no |
| `ledConfig.classic.top/bottom/left/right` | 31 / 32 / 18 / 18 | 1/0/0/0 | **yes** |
| `ledConfig.classic.position` / `reverse` | 62 / true | 0 / false | **yes** |
| `device.host` / `type` / `colorOrder` | 192.168.1.30 / wled / rgb | — | **yes** |
| `systemGrabber.fps` | 20 | — | no |

`top + bottom + left + right = 99`, and `position: 62` with `reverse: true` — an independent
confirmation of `docs/LED_STRIP_LAYOUT.md` from a completely different source. The per-LED `leds` blob
agrees: 99 entries, bottom/top spans 15% of height, left/right spans 5% of width.

So there was nothing hand-tuned for this wall to recover. **The look the user liked was HyperHDR's
defaults**, and the job was to reproduce them.

## Which of HyperHDR's techniques mattered, and which did not

Read from source (`sources/base/ImageColorAveraging.cpp`, `sources/base/ImageToLedManager.cpp`,
`sources/infinite-color-engine/InfiniteProcessing.{h,cpp}`).

**Mattered, in order of size:**

1. **The average is taken in linear light.** `calcMulticolorForLeds` decodes each pixel through a
   16-bit sRGB EOTF table, sums in `uint_fast64_t`, divides once. Orbit was taking the arithmetic mean
   of the gamma-encoded bytes, which is not the average colour of a region under any definition. This
   is the core of the bug.
2. **A gamma of 1.5 applied *after* the linear→sRGB re-encode.** The order in
   `applyyAllProcessingSteps` is `srgbLinearToNonlinear` then `applyUserGamma`, so the effective
   transfer is roughly `byte ≈ 255·L^0.68`. Orbit was at `L^0.45`, which is *the* washed-out curve —
   it pushes every mid-tone toward white so the whole wall converges on one pale grey. A power > 1 also
   widens the ratios between channels, so it raises saturation with no saturation stage involved.
3. **Two band depths, not one.** `hdepth: 15` for the top/bottom rows (% of height) and `vdepth: 5` for
   the left/right columns (% of *width*). Orbit used 15% on both axes: 15% of 1080 is 162 px and fine,
   but 15% of 1920 is **288 px**, so a left-edge LED was averaging nearly a third of the way to the
   screen's centre. That is the "not picking up the right colour" half of the complaint — a positional
   error, not a colour one.
4. **Symmetric smoothing over 150 ms.** HyperHDR's default interpolator is a spring-damper; a spring
   has no idea which direction it is travelling. Orbit had attack 0.63 / release 0.15, derived from the
   audio sidecar. Fast-attack/slow-release is a VU meter: correct for a loudness estimate, a contrast
   destroyer for a picture. At 20 fps the release's time constant was 308 ms and it needed 700 ms to
   fall 90%, so every bright frame smeared forward over the dark ones after it and the strip sat
   *above* the picture's real level. Asymmetric smoothing does not average a signal, it biases it.

**Did not matter, with evidence:**

* **Dominant colour / quantisation / saturation-weighted averaging — HyperHDR has none of it.**
  `mappingTypeToInt` returns 1 for `"unicolor_mean"` and 0 for everything else, so
  `"multicolor_mean"`, `"advanced"` and `"weighted"` are all the same function. There is no histogram,
  no palette reduction and no weighting anywhere in the codebase. This was the leading hypothesis and
  it is simply not what HyperHDR does.
* **Black-border detection.** Ships *disabled* (`enable: false` is the default) so it was never running
  here, and measurement shows it would not have been a substitute for anything: with 2.39:1 bars 314 px
  deep and a top band of 162 px, the band is entirely inside the bar and reduces to black under every
  arithmetic. Linear averaging moved the top LEDs by **0 counts** on that frame. Averaging only helps
  regions that *mix* black with content. Letterboxed video darkens the top and bottom of the strip;
  that is what HyperHDR did too. Not implemented, deliberately.
* **`saturationGain` / `luminanceGain`.** Both 1, and `setBrightnessAndSaturation` disables the whole
  HSV stage when both are 1, so no HSV correction ran at all. All of the saturation gain came from the
  gamma curve.
* **Grid resolution.** Checked as asked: 96×54 against 31/32 LEDs across and 18 down gives every LED
  exactly 3 cells on its long axis, so no two LEDs share a value and the grid is finer than the strip.
  Measured grid-vs-full-resolution error over the 99 regions: mean 0.2–2.6 counts per channel on
  synthetic and video frames, max 10 on a dark low-detail frame. Left alone.
* **`sparse_processing`** is false (full quality) and **`automaticToneMapping`** is off. Nothing to copy.

## What changed

`daemon/src/integration/wled.rs`
* `SRGB_TO_LINEAR`, a 256-entry `LazyLock<[u16; 256]>` reproducing HyperHDR's
  `_srgb_uint8_to_linear_uint16_lut` entry for entry, and `linear_to_srgb` for the inverse.
* `ScreenGrid::region_color` — the new reduction: linear mean → sRGB encode → gamma → backlight floor,
  in HyperHDR's order. `ScreenGrid::frame_color` for the unmeasured-strip fallback. `mean`/`mean_all`
  kept for the status readout.
* `EDGE_DEPTH_PCT` split into `HORIZ_EDGE_DEPTH_PCT = 15` and `VERT_EDGE_DEPTH_PCT = 5`.
* `DEFAULT_SCREEN_GAMMA = 1.5`, overridable with **`ORBIT_SCREEN_GAMMA`** — the one number here that
  measurement cannot settle, so it must be adjustable without a rebuild. Lower is brighter and flatter.
* `BACKLIGHT_FLOOR = 0.0039`, applied to the whole colour rather than per channel. This is HyperHDR's
  `backlightColored: false` branch and a **deliberate** divergence: the per-channel branch the config
  selects turns pure red into `(255, 1, 1)`, which costs the "a pure colour stays pure" invariant. An
  invariant that only holds to within a count cannot be tested, and the property is worth more than the
  fidelity.

`daemon/src/ambient.rs`
* `SCREEN_ATTACK`/`SCREEN_RELEASE` → one symmetric `SCREEN_SMOOTH`, derived from
  `SCREEN_SETTLE_MS = 150` as `1 - 0.05^(tick/settle)`. At 20 fps that is 0.632 — the *same* value the
  old attack had, so the rising edge is unchanged and the whole change is that falling is now as fast.
* `screen_target` is now `async` and re-probes Mutter on every call.
* `watch_for_a_better_monitor` — a one-shot task per session that restarts screen following when
  `MonitorsChanged` implies a different connector.

`daemon/src/capability/mod.rs`
* `MonitorInfo { connector, builtin, active, primary }` and `probe_monitor_details`, one D-Bus round
  trip carrying every fact.
* `mirror_order` (primary first — the existing behaviour, unchanged) and `screen_capture_order`
  (external first). `probe_monitors` is now a thin wrapper over the former, so the mirror path is
  byte-for-byte unaffected.

`tools/screen-color-probe.py` — new. Reproduces the reduction in Python for both arithmetics against
the same source frame and prints saturation, value, chroma and cross-strip spread. Can capture the live
screen through `tools/grab-region.py`, pull a frame out of a video with ffmpeg, or A/B the two
reductions on the real strip over DRGB.

## Numbers

**Before/after over the 99 LEDs.** `chroma` is `(max−min)/255` — quoted in preference to HSV
saturation, which scores `(8,0,0)` as fully saturated and so cannot tell rich from dark. `spread` is
the standard deviation of value across the strip: the direct measure of "washed out".

| Frame | | HSV sat | value | chroma | spread |
|---|---|---|---|---|---|
| Real video (`video_base.mp4` @25 s) | before | 0.232 | 0.534 | 0.111 | 0.234 |
| | **after** | **0.309** (+33%) | 0.445 (−17%) | **0.137** (+23%) | 0.227 |
| Video, dark scene (71% dark cells) | before | 0.075 | 0.112 | 0.019 | 0.106 |
| | **after** | **0.088** (+17%) | 0.093 | **0.021** (+12%) | **0.128** (+21%) |
| Bright video (wedding clip) | before | 0.521 | 0.456 | 0.243 | 0.145 |
| | **after** | **0.648** (+24%) | 0.325 (−29%) | 0.212 (−13%) | 0.153 (+5%) |
| Saturated panels at the edges | before | 0.153 | 0.192 | 0.140 | 0.343 |
| | **after** | 0.170 (+11%) | 0.176 | **0.162** (+16%) | **0.367** (+7%) |
| Solid pure red | before | 1.000 | 1.000 | 1.000 | 0.000 |
| | **after** | 1.000 | 1.000 | 1.000 | 0.000 |

The consistent, honest summary: **saturation up 11–33% on every frame tested, cross-strip contrast up,
and overall brightness down 0–29%.** That is the trade HyperHDR's default curve makes — contrast and
colour are bought with brightness — and it is what "rich" rather than "washed out" means. It is also
reversible in one environment variable if the user disagrees.

Single-region numbers, which are easier to check by hand: a region half pure red and half black gives
`(127, 0, 0)` before and `(161, 0, 0)` after. Half red / half blue gives `(127, 0, 127)` before and
`(161, 0, 161)` after.

**End-to-end on hardware.** The strongest number here. With the new build installed and running, the
live screen captured through `grab-region.py` and pushed through the Python reference predicts a
whole-strip mean of **(10, 11, 14)**; `orbitctl ambient status` on the running daemon reports
**`last rgb: [10,11,14]`** — exact on all three channels. The same screen under the old build reported
`[30,32,35]`, and the reference predicts `(22, 24, 30)` for the old arithmetic. So the Rust is the
measured reduction, not an approximation of it.

**A/B on the strip.** `tools/screen-color-probe.py --video … --send 192.168.1.103` with the engine
stopped, alternating 5 s legs: whole-strip mean `(126, 117, 118)` chroma 0.111 before, `(106, 89, 86)`
chroma 0.137 after. Both legs were displayed on the real strip; the subjective call is the user's.

## The connector logic

Two bugs, as diagnosed.

**The list was a boot-time snapshot.** `Ambient::monitors` was captured during the capability probe and
`screen_target` read it forever. This is the same class of bug fixed for mirroring on 2026-08-24, and
the same fix applies: probe at request time. `screen_target` is now `async` and calls
`probe_monitor_details` on every call — once per "would this work?" question and once per session
start, nowhere near the 20 fps mapping loop. It falls back to the start-up list if the probe fails,
because a stale answer beats no answer. The snapshot field survives only as that fallback.

**A running session still could not follow a change**, which is the actual reported symptom: capture is
bound to one connector for the life of the ScreenCast, so plugging in the external monitor left the
strip lighting from the laptop panel until a restart. `watch_for_a_better_monitor` subscribes to
`DisplayConfig.MonitorsChanged` and, on each signal, re-resolves the target and compares it with the
connector being captured — restarting only when it actually differs. The signal carries no payload and
fires for resolution, scale and several times per plug event, so acting on the signal itself would
rebuild a pipeline for a brightness change and the restart is visible (the strip holds its last frame
while the new ScreenCast negotiates). The task is one-shot: `stop()` then `start()` goes back through
`start_screen`, which spawns a fresh watcher, and a watcher that kept running would leave two racing
after the first plug event and 2ⁿ after n.

**The preference order.** `screen_capture_order`:

1. active and **not** built-in, primary first among several
2. active and built-in — the laptop alone, lid up
3. everything else, external before built-in

`ORBIT_SCREEN_MONITOR` still overrides, now validated against the *live* list. Rung 3 is the part worth
justifying: those connectors cannot be captured, and they stay in the list so that naming one gets
"Monitor not active" rather than "this machine does not have that monitor" — the two Mutter errors send
you to opposite places (switch the display on, versus fix the typo), and `screen_target` now
distinguishes them explicitly before asking, including the all-inactive case.

Why not `primary`, which is what `probe_monitors` sorts by: the strip is behind one physical screen, and
primary follows where the user put their windows. An external monitor used as a second screen is
commonly not primary. The two questions agree only because a shut lid leaves exactly one logical
monitor, which is primary by default — which is precisely why the user's "idk how but it is working
right now" was true, and why it would have broken again the next time the lid was open.

Verified live: `eDP-1 builtin:true active:false`, `HDMI-1 builtin:false active:true primary:true`, and
the daemon captures HDMI-1. The two-monitors-both-active case is covered by unit test rather than
hardware — the lid was shut throughout and that is **not verified against hardware**.

## Tests

**348 passed, 0 failed**, from a baseline of 335. Thirteen added:

* colour reduction (7): pure colours survive fully saturated; a saturated colour against black keeps
  its strength; the curve raises saturation and not only brightness; the linear table is the real sRGB
  EOTF and round-trips; the side bands stay shallower than the top and bottom; the Python probe's
  constants match the module's; and the smoothing pair below.
* smoothing (2, in `ambient.rs`): it settles in HyperHDR's 150 ms, and it does not bias a flickering
  picture upward — the property the old attack/release pair got wrong, asserted as "the fixed point of
  an alternating signal is its actual average".
* connector preference (6, in `capability/mod.rs`): external preferred over a primary laptop panel while
  the mirror order is unaffected; a shut lid; the panel used when it is the only screen; inactive
  connectors listed last but never dropped; two externals broken on primary and stably; an empty layout.

The known `screenguard::tests::the_stored_form_contains_no_plaintext` flake did not fire in any of the
four full runs.

## Things left, and one intrusion to record

* **Not verified against hardware:** the two-active-monitor preference, and the `MonitorsChanged`
  restart. Both need the lid open or a cable event, and the lid was shut for the whole session. The
  logic is unit-tested and the live probe output is confirmed correct; the restart path is not.
* **`tools/hyperhdr.py`, `tools/hyperhdr-stub.py` and `daemon/src/integration/hyperhdr.rs`** are now
  the only readers of a backend that is not in use. Left alone — out of scope, and the client is
  deliberately kept.
* **I killed the daemon by accident**: `pkill -f '.local/bin/orbitd'` matches the invoking shell's own
  command line. It was restarted with `systemctl --user restart orbit-daemon.service` and is running
  the new build in screen mode on HDMI-1. A temporary `ORBIT_LOG=debug` drop-in was added to read the
  monitor probe output and has been removed; `systemctl --user show -p Environment` confirms
  `ORBIT_LOG=info`.

### Session pause — 2026-08-25

State at the pause, so nothing has to be re-derived.

**Healthy and verified at the moment of pausing:** daemon active with a clean environment
(`ORBIT_LOG=info` only, no debug drop-ins), room at `relays [1,0,1] fan 2`, ambient running in `screen`
mode on HDMI-1 with the frame counter climbing, phone linked. Strip is on **192.168.1.30** (bound by the
user); `wled.local` resolves there, so nothing needs changing in code.

**Landed this session, verified on hardware:**

* `ARDUINO_v1.6` flashed — the relay-measurement defect is **gone**: 0/291 idle and 0/668 under load with
  fan changes, against 3.1% and 20.5% before. The daemon-side filter in `integration/esp.rs` is now
  redundant; keep it as the detector and expect `suppressed_readings()` to stay at zero.
* Screen-following colour: saturation **+11–33%**, and the Python reference and the daemon agree exactly
  (`[10,11,14]` predicted and reported).
* Traffic-light rings, built and refined twice — rotating arcs, three states, label centred on the ring.
* Room state retention, so a silent device no longer erases what it last said; and both Lights panes stay
  interactive when a device is quiet.

**Open, and where each stands:**

* **Real-time / fullscreen screen-following** — the live piece of work when the session paused. Symptoms:
  nothing at all in fullscreen, no update during a mouse drag until release, general lag. The lead is that
  Mutter's stream is **variable-rate and therefore damage-driven** (`PROJECT_PLAN.md` §1.5), which is wrong
  for a bias light: it wants the screen *now*, not when Mutter thinks something changed. HyperHDR proves
  the hardware can sustain 20 fps continuously on this machine, so the capture API is not the limit — the
  strongest hypothesis is that HyperHDR pulls from PipeWire on **its own clock**, re-reading the latest
  buffer, rather than being driven by buffer arrival. HyperHDR's source is installed and is the reference.
  **Do not reach for `videorate`** — it is what made the webcam deliver exactly one frame ever.
* **Strip liveness during streaming** — the traffic ring cannot distinguish a powered-off strip from a busy
  one, because the realtime path is UDP (no delivery confirmation) and the strip's HTTP server stops
  answering while being streamed to. The phone side is now honest about this (unknown, not a false green);
  the daemon needs a slow ICMP or TCP probe that is independent of the busy web server.
* Everything else outstanding is in `BACKLOG.md`, ordered by effort.

**Naming proposed, not yet adopted:** **Albedo** for the screen-following mode — the fraction of light a
body reflects, which is literally what a bias light does, and it sits beside Barycentre, Node and Ephemeris.

---

## 2026-08-25 — screen-following: fullscreen delivers *zero* frames, and the cause is unredirection

Session paused mid-task. Everything below is measured; the code change is written, compiles, and passes
the full suite, but **is not installed** — see "next step".

### The four frame rates, measured at the point pixels reach the mapping

Harness: a Mutter `ScreenCast` session driving the daemon's exact `screen_grab` pipeline
(`pipewiresrc ! videoscale method=4 ! videoconvert ! video/x-raw,format=RGB,96x54 ! fdsink`), counting
complete 15,552-byte frames off the pipe. HDMI-1, 1920x1080@60, the only active monitor (lid shut).
Content for the video rows: a looping 60 fps `testsrc2` with a rotating hue, 1920x1080, x264.

| condition | `RecordMonitor` (what the daemon does today) | `RecordArea` over the same rectangle |
|---|---|---|
| idle desktop, 10 s | **0.9 fps** (9 frames; max gap 2.1 s) | **0.9 fps** (9 frames; max gap 7.3 s) |
| windowed 60 fps video, 10 s | **39.2 fps** (median gap 24 ms, p95 34 ms) | — |
| **fullscreen** 60 fps video, 10 s | **0.0 fps — zero frames** | **39.0 fps** (median gap 33 ms) |
| slow window drag, 6 s under a pointer grab | **~30 fps** (15 per 500 ms, sustained) | **~30 fps** |

Idle really is that low: one measurement got 3 frames in 14 s. Damage-driven means damage-driven.

### Symptom 1 — fullscreen: cause established, fix measured

**Unredirected fullscreen / direct scanout.** Mutter hands a lone fullscreen surface straight to the
display controller, and there is then no composited stage for `MetaScreenCastMonitorSrc` to copy from.
Four independent confirmations:

1. **The transition is instant in both directions.** One capture running across a scripted mpv fullscreen
   toggle: 40 fps → *nothing for 6.7 s* → 40 fps, with the gap starting at the fullscreen call and ending
   at the un-fullscreen call. Not a slow trickle; the max inter-frame gap equals the fullscreen period.
2. **`cursor-mode` is irrelevant.** 0 (hidden), 1 (embedded) and 2 (metadata) each delivered 0 frames in
   5 s against the fullscreen video.
3. **Any window raised above the fullscreen one restores frames immediately.** 0 fps for 13 s, then a
   300x200 mpv window was mapped on top and the rate went to ~35 fps within one second. Nothing about the
   stream changed — only whether one surface still covered the output alone.
4. **`RecordArea` over the identical rectangle delivers 39.0 fps through the same fullscreen video.**
   An area recording forces Mutter to composite that region into an offscreen buffer, so there is
   something to copy.

### What HyperHDR does differently: **nothing that helps, and this was worth finding out**

The brief's hypothesis was that HyperHDR pulls on its own clock and/or uses the portal, and that this is
why it survives fullscreen. Both halves are wrong.

* **HyperHDR uses `org.freedesktop.portal.ScreenCast`, not Mutter's private interface.** Established from
  `strings /usr/lib64/hyperhdr/libsmart-pipewire.so`, which names `org.freedesktop.portal.ScreenCast`,
  `…portal.Request`, `…portal.Session`, `CreateSession`/`SelectSources`/`Start` and a restore-token error
  string, and names no `org.gnome.Mutter.*` interface at all. `strings /usr/bin/hyperhdr` corroborates:
  `PipewireGrabber.cpp`, `PIPEWIRE_SYSTEM:`, and "Portal grabber is not recommended but it's forced by
  the user" — so *both* of its PipeWire grabbers go through the portal.
* **`xdg-desktop-portal-gnome` implements a monitor source by calling this same `RecordMonitor`.**
  `strings /usr/libexec/xdg-desktop-portal-gnome` names `RecordMonitor`, `RecordArea`, `RecordWindow`,
  `RecordVirtual` and `org.gnome.Mutter.ScreenCast`. A monitor pick lands on `RecordMonitor`.
* **Measured, not inferred: the portal route is equally dead in fullscreen.** HyperHDR had a stored portal
  restore token in `~/.config/HyperHDR/db/hyperhdr.db` (`auth.portal_token`), which let the portal flow run
  with no dialog. Portal `ScreenCast` version 5, `SelectSources` types=MONITOR cursor_mode=HIDDEN
  persist_mode=2, `OpenPipeWireRemote` → `pipewiresrc fd=… path=…`. Against an idle desktop: 17.8 fps.
  Against the fullscreen video: **0 frames in 10 s.** The token came back unchanged, so HyperHDR's stored
  authorisation was not consumed.

**Conclusion: HyperHDR does not work in fullscreen on this machine either.** It was never the reference for
this symptom. §1.8's "continuous 20 fps" is about its *own clock*, which Orbit already has — the engine has
ticked at `SCREEN_FPS` and re-read the newest frame since screen mode was written. `RecordArea` is not a way
of catching up with HyperHDR; it is a way past it.

### Symptom 2 — "no update until I release the mouse": NOT reproduced at the capture layer

A scripted 6 s window drag under a real pointer grab (Mutter `RemoteDesktop`
`NotifyPointerMotionRelative` + `NotifyPointerButton`) delivered a sustained **~30 fps** throughout the
drag, both via `RecordMonitor` and via `RecordArea`. So the frames are arriving; whatever the user saw is
downstream of the grabber, or their drag was of a *fullscreen* Firefox (which symptom 1 fully explains).

**An end-to-end attempt was inconclusive and the reason is worth recording**, because it will waste the
next person's time otherwise: `orbitctl ambient status`'s `last rgb` is a **whole-frame mean**, and a
whole-frame mean is very nearly invariant under *translating* a window. Polling it across a drag showed a
dead-constant `[10,11,13]` for 6.8 s — which looks exactly like the reported bug and proves nothing. Use
the new `grabbed` counter instead (below), never `last rgb`, to ask whether pixels are moving.

### Symptom 3 — "not real time": capture is not the culprit

**Capture-to-consumer latency is ~50 ms**, measured 10 times: a maximised GTK window flipped
black↔white on a timer and printed the wall-clock time of each flip; the probe printed the wall-clock time
the captured 96x54 frame's mean brightness crossed. Median 50–51 ms, worst 69 ms, and that includes the
application's own render. Via `RecordArea`.

The remaining budget is therefore the engine's, and it is roughly: 0–50 ms waiting for the next
`SCREEN_TICK` (mean 25 ms at 20 fps) + `SCREEN_SETTLE_MS` = 150 ms for the smoothing to close 95% of the
distance. ~200–250 ms total. **Not yet acted on** — see next step.

One thing found while reading and *not* changed: `WledDevice::send_frame` passes a **hostname string** to
`send_to`, so every realtime frame re-resolves `wled.local`. Measured `getaddrinfo` on this machine:
median 1.3 ms, p95 1.5 ms, max 12.3 ms over 40 calls — cached, so it is 26 ms of blocking-pool work per
second rather than a stall. Real but not the cause of anything reported. Caching the resolved `SocketAddr`
for a few seconds would be cheap and pairs naturally with Task 2's liveness probe.

### What changed in the tree (compiles, 348 passed / 0 failed — baseline held)

* `daemon/src/capability/mod.rs` — `MonitorInfo` gains `logical: Option<LogicalRect>`, the monitor's
  rectangle in Mutter's **logical** coordinate space. Mutter reports a logical monitor's *position* but not
  its extent, so the size is derived from the connector's `is-current` mode divided by the scale, with the
  axes swapped for transforms 1/3/5/7 (a monitor stood on its side).
* `daemon/src/stream/screencast.rs` — new `Target::Area { x, y, width, height }` → `RecordArea`. Carries
  the whole experiment above in its doc comment, including why the portal is no escape.
* `daemon/src/stream/mod.rs` — the mirror path's `Target` match gains the new arm (it never builds one).
* `daemon/src/ambient.rs` — `screen_target()` split so one probe yields connector *and* rectangle
  (`resolve_screen_target`); `start_screen` now opens `Target::Area` over that rectangle, falling back to
  `Target::Monitor` with a warning if Mutter reports no mode. New `grabs` / `last_grab_ms` counters and
  `grab_age()`, incremented **in the reader task where new pixels exist** — deliberately separate from
  `frames`, which counts ticks and is 20/s whether or not the picture moved.
* `daemon/src/bin/orbitctl.rs` — `ambient status` prints `grabbed` and `last px : N ms ago` for screen mode.

### Next step, exactly

1. `bash tools/install-daemon.sh` (release build + install + verify), then
   `systemctl --user restart orbit-daemon.service`, then `orbitctl ambient on screen`.
2. **Re-take the four numbers from inside the daemon** by sampling `orbitctl ambient status`'s new
   `grabbed` counter at 1 Hz — idle, windowed video, **fullscreen** video, drag. Expect fullscreen to go
   from 0/s to ~39/s. That is the acceptance test; nothing else proves the fix landed.
3. Report CPU cost: `RecordArea` forces an offscreen composite that `RecordMonitor` did not, so the number
   in `pipeline.rs` (7.8% of one core at 20 fps for `videoscale method=4`) is now a floor, not the total.
   Measure with `systemd-cgtop`/`/proc/<pid>/stat` on both `orbitd` and `gnome-shell`.
4. Only then decide the latency constants. The user has explicitly accepted CPU cost, so raising
   `SCREEN_FPS` from 20 is on the table — but `SCREEN_SMOOTH` is a per-tick constant derived for 20 fps and
   **must** be recomputed from `SCREEN_SETTLE_MS` and the real tick, or the smoothing gets faster as a side
   effect. §1.8 also measured that ~50 realtime packets/s starved the ESP32-C3's web server; 40/s is
   probably safe on Orbit Node firmware but is a change to make deliberately and verify.
5. **Task 2 (strip liveness) was not started.** No code written. The design in the brief still stands: a
   TCP-connect or ICMP probe every few seconds, independent of the busy HTTP server, surfaced as its own
   snapshot field — not merged into `live`.

**Not installed, so the daemon is still running the pre-change binary and screen mode still dies in
fullscreen.** That was deliberate: an unverified capture change in the live daemon was the worse risk at a
pause.

**Harness kept** in the session scratchpad (`fps.py`, `portal_fps.py`, `drag.py`, `lat.py`, `flash.py`,
`colorwin.py`). Nothing was promoted to `tools/` — `fps.py` and `portal_fps.py` are the two worth keeping
if this recurs.

### The three devices are now genuinely independent — 2026-08-25

The user, for the third time and with visible patience running out: *"again i am telling you, i want my
laptoa nd esp8266 and esp32 to be independent."* Two concrete symptoms: *"it still doesnt show red if only
my esp are down"*, and *"it completely stop motion of all ring if only my laptop is down nbut the esp is
up."*

Both were the same fault, and it was mine. The ring logic read:

```kotlin
val roomUp:  Boolean? = if (!facts.up) null else room.espReachable
val stripUp: Boolean? = if (!facts.up) null else if (room.stripAnswering) true else null
```

Every ESP ring was **gated on the laptop link**, because every fact about the ESPs arrived through the
daemon. So a sleeping laptop turned two healthy devices grey and stopped their motion — reporting "unknown"
about two microcontrollers sitting on the same Wi-Fi as the phone, answering perfectly. That is not
unknown, it is *unasked*.

**`OrbitDirect` now asks them from the phone.** A 5 s probe of the ESP8266's `/api/state` and the strip's
`/json/info`, no laptop involved.

#### Why direct reads are safe, which was the thing blocking this for weeks

The reason everything funnelled through the daemon was real: `integration/esp.rs` is the auth boundary for a
device with no authentication, and a second HTTP client is what the relay stagger's brownout guard warns
about. **Both concerns are about writes.** A GET actuates nothing, so there is no inrush to stagger; and the
auth boundary exists to stop a hostile LAN client changing the room, not to stop the owner's own phone
reading it.

The load objection has also been *measured away*: `ARDUINO_v1.6` fixed the sampling starvation that made a
second poller harmful. Two concurrent pollers plus fan changes now give **0 bad readings in 668**, where the
same test gave 20.5% before. The rule was correct when written and is no longer true.

**Writes are still not done directly** — deliberately. They are probably fine, because the firmware queues
and staggers actions itself (`enqueueAction` honours `staggerDs`), so the guard never actually depended on
there being a single client. But that is worth proving against the hardware rather than assuming it in the
same change as the reads, since it drives mains relays.

#### Three states, and why the third one matters

`true` asked and answered · `false` asked on a network where it should have answered and did not — **the red
the user wanted, a tested absence** · `null` not asked, or asked from somewhere it could never work. Off
Wi-Fi the ESPs are unreachable by definition and saying so in red would blame the wrong thing.

#### Verified on the device, both directions

* **Strip genuinely down** (confirmed: no ICMP, no HTTP, though its MAC was still in ARP): middle ring red,
  label "Strip offline", laptop and room rings green.
* **Laptop stopped**: outer ring red, label "Laptop offline", **room ring still green** — the phone knew
  directly — and **2332 px changed in 2 s**, so the healthy rings kept turning instead of freezing.

#### Also, while here

`ORBIT_WLED=192.168.1.30` is now pinned in the systemd unit. `wled.local` failed to resolve outright
during this session and the strip's address had already moved four times before the user bound it; a bound
reservation is now the more reliable of the two. Remove that line to go back to mDNS.

---

## Room control without the laptop — direct writes, done 2026-08-25

Asked for four times, most recently *"you know, right, some mode of strips and full control over esp8266
should be there even if laptop is down?"*. Reads went direct first; this is the writes half.

### The safety question, settled on the hardware

Everything was funnelled through the daemon for a real reason: the ESP has **no authentication of any
kind**, and the firmware's own comment warns that *"several relays latching on the same millisecond is a
real inrush/brownout risk on a shared supply."* The daemon enforces a 1.5 s gap between relay commands and
a second client was assumed to defeat it.

**The claim to test: the firmware serialises on its own, so the guard does not depend on there being one
client.** `handleSetRelay` calls `enqueueAction`; `processActionQueue` runs one action per pass spaced by
`staggerDs` (15 deciseconds). Tested three ways against the unit at 192.168.1.20, with commands coming
from **this phone and this laptop at the same time**:

| test | what was fired | result |
|---|---|---|
| queue pacing | 6 × `/api/setRelay`, 3 per client, inside ~15 ms, each asking for the state its relay was already in (so idempotent at the Arduino — nothing moved on the mains) | `/api/status` `q` drained **6 → 0 over 7.77 s**, one action per 1.4–1.5 s |
| two relays, two clients | main light off (laptop) and night light on (phone), same instant | transitions **0.33 s and 1.82 s — 1.49 s apart** |
| alternating clients, wall-clock synced | 4 commands, clients alternating, fired on a shared `date +%s` | transitions at 0.23 / 3.57 / 4.96 / 6.56 s — **every gap ≥ 1.39 s** |

No `"Queue full, dropped"` in the log at any point. The 3.3 s gap in the third test is the queue waiting on
a busy `loop()`: `nextActionAt` is set from when an action *actually ran*, so a stalled loop spaces actions
further apart and never closer. **Claim holds.** Two clients feed one queue and the queue paces itself.

**With one exception that the tests turned up and that matters more than the claim.** `/changeSpeed` and
`/dim` are **not** queued — they write to `Serial2` immediately — and both switch mains (fan winding relays,
and `dimPower()` flipping whatever is live). Their 1.5 s spacing lives only in `esp.rs`. So `OrbitDirect`
holds the same 1.5 s floor itself, for all three endpoints, and direct writes stay a **fallback** taken only
when the link is down — which is also when the daemon is not commanding anything, leaving one paced writer.
See `GOTCHAS.md` §4.

### What works with the laptop off — verified on the device

Daemon stopped with `systemctl --user stop orbit-daemon.service`, kept down in short windows and restarted
each time (the strip goes dark without something streaming to it, and the room is not a test fixture):

* **Relays** — night light on and off. `direct /api/setRelay?relay=2&on=0 → 200 at 192.168.1.20`,
  `/api/state` following it: `relays [1,1,1] → [1,0,1]`.
* **Fan** — `direct /changeSpeed?speed=2 → 200`, `/api/state` `fan 3 → 2`.
* **Dimmer** — same path (`/dim?mode=N`), unqueued on the device and paced here.
* **Strip colour** — blue swatch tapped, `/json/state` `col [255,96,0] → [0,96,255]`.
* **Strip effect** — Solid tapped, `fx 70 → 0`. Colour, brightness, palette, speed and intensity all ride
  the same single merged POST.
* **State reads, which the writes need.** Every switch sends `!current`, so a screen with no reads is a
  screen where the first tap on every control is a coin flip. `OrbitDirect.readRoom` synthesises the exact
  packet `plugin/lights.rs` sends and hands it to `OrbitRoom.onPacket` — same parser, same retention, same
  agreement-only reconcile — so nothing downstream can tell how the numbers arrived.
* **The effect and palette lists**, read from `/json/eff` and `/json/pal` with the daemon's own `named_slots`
  rule (drop `RSVD`, keep the original index as the id). Without this the Strip panel is blank for the whole
  of an outage — the one screen whose entire contents are local to the strip.

### What was refused, and how the UI says so

`off` and `static` are a single `/json/state` POST and work. The **two music modes and screen-following
cannot ever work without the laptop**: it is not a controller for them, it is the *pixel source* — it
captures the audio or the framebuffer and streams DRGB to port 21324 twenty times a second. So they render
greyed with the reason attached, using the existing `available`/`reason` convention on `StripSource`:
*"The laptop is the pixel source for this — it captures and streams the colours. It needs the laptop awake
and linked."*

The list is **replaced, not merged**. `OrbitRoom` deliberately retains the daemon's last source list so the
selector never empties — which means with the laptop gone the retained list still advertises music and
screen-following as available. `stripSourcesShown()` swaps in the local list: same five ids, same order (the
ids are a wire contract and the order is part of it), honest availability.

Also refused: the **notification flash**, which is the laptop reacting to a notification rather than a
strip setting, so the row says it needs the laptop; and the **AC**, which is skipped entirely because the
IR LED is physically broken and every AC path is already a no-op at the hardware.

### Which path a tap took

One dim line under the controls. A tap that reached the ESP directly and one that went via the laptop are
different facts, and *"it worked from the phone but not from the laptop"* is half a diagnosis already.
Deliberately asymmetric: **direct** is stated for as long as it is true (unusual state, real consequences —
LAN only, no auth boundary but the Wi-Fi, laptop-driven strip modes gone), while **via the laptop** is named
for ten seconds after a tap and then goes quiet, because a permanent line announcing that everything is
normal is noise. A refusal says *"did not go through"* rather than claiming it went somewhere.

### Unverified

* **The half-down case: the phone's link down while the laptop is up and still streaming.** Reachable in
  principle — a crashed daemon, a dropped TLS session, a blocked port — and then direct strip writes contend
  with ~35 DRGB frames a second at a single-threaded web server. `OrbitDirect` retries a strip write three
  times ~400 ms apart for exactly this, and `LiveNotice` is driven from the strip's own `live` flag read
  directly so it still explains an overwritten effect. Not reproduced: creating it needs the daemon's port
  blocked while ambient keeps running, which wants root on the laptop.
* **Direct writes from off the home network.** They cannot work by construction (the devices are LAN-only)
  and the UI reports the room as not answering, which is the existing away-from-home path — but that was not
  re-tested here.

## Screen-mode smoothing: HyperHDR's spring-damper, ported rather than approximated

*"sudden changes needs to be smoothen out, like a video playing, where someone is walking and backgorund
has multiple color, the strip reacts way too much. can you not see how hypedhdr works ? isnt that open
scource?"*

The last question was the instruction. Two previous passes on this feature inferred HyperHDR's behaviour
from parameter names and were wrong twice. This pass read the source.

### What was read, and where

HyperHDR's default smoothing is **`HybridRgbInterpolator`**, and in v22 the class lives in the
`infinite-color-engine` tree — `LinearColorSmoothing` no longer exists under any name, so anyone looking
for it is reading a version older than what is installed here.

Read at tag **`v22.0.0.0beta2`**, which is the exact build installed on this machine
(`hyperhdr-22.0.0~44~beta2`) — so the code read is the code that produced the behaviour being asked for,
not whatever master happens to say. Checked against master too: the interpolator's only change since is
the timestamp fields moving `float` → `long long`, a precision fix. **The algorithm is byte-identical**,
and `InfiniteSmoothing.cpp` is identical outright.

| Claim | File, function |
|---|---|
| Spring-damper, semi-implicit Euler | `sources/infinite-color-engine/InfiniteHybridRgbInterpolator.cpp`, `updateCurrentColors` |
| `dt` clamped to `[0.001, 100]` ms | same, first line of `updateCurrentColors` |
| Rail clamp zeroes that channel's velocity | same, the `for (int i = 0; i < 3; i++)` inside `computeChannelVec` |
| Finish test, per LED over the whole `float3` | same, `FINISH_COMPONENT_THRESHOLD` / `VELOCITY_THRESHOLD` |
| State is per LED, per channel | `include/.../InfiniteHybridRgbInterpolator.h`, `_currentColorsRGB` / `_velocitiesRGB` |
| Smoothing runs **after** gamma | `sources/.../CoreInfiniteEngine.cpp:70`, `incomingColors` |
| …and what "after gamma" contains | `sources/.../InfiniteProcessing.cpp:181`, `applyyAllProcessingSteps` |
| 50 Hz is a real timer | `sources/led-drivers/LedDevice.cpp:394`, `startRefreshTimer` |
| Config → parameters | `sources/.../InfiniteSmoothing.cpp`, `handleSignalInstanceSettingsChanged` |
| Shipped defaults | `sources/base/schema/schema-smoothing.json` |

The user's own row in `~/.config/HyperHDR/db/hyperhdr.db` — every value HyperHDR's shipped default:

```
type = HybridRgbInterpolator, time_ms = 150, updateFrequency = 50,
stiffness = 150, damping = 26, smoothingFactor = 0, y_limit = 0.03
```

### The four things that changed the port

**`time_ms = 150` is inert for this interpolator.** The most surprising finding, and the one the old code
got wrong in the most consequential way. `setTransitionDuration` stores `_initialDuration`, which is used
only to compute `_targetTime` — and **`_targetTime` is never read anywhere**, nor is `_startAnimationTimeMs`
(verified by grep over the file). It neither derives the coefficients nor gates the animation. The motion is
governed *entirely* by `stiffness` and `damping`.

Orbit's old `SCREEN_SMOOTH = 0.63` was derived from `time_ms` — from the one parameter that does nothing.
That is the whole reason the approximation could not be tuned into the right answer.

**Smoothing runs after gamma, on non-linear values.** `CoreInfiniteEngine::incomingColors` calls
`_processing->applyyAllProcessingSteps(_ledBuffer)` and *then* `_smoothing->incomingColors(...)`, whose
parameter is literally named `nonlinearRgbColors`. Inside `applyyAllProcessingSteps` the order is
`srgbLinearToNonlinear` → `applyUserGamma` → `applyMinimalBacklight`. Orbit's pipeline already ends in
exactly those, so the spring goes where the old exponential filter was, and no colour maths moved. Gamma 1.5
is non-linear, so springing on the other side of it would approach dark and bright colours at different
rates and the tuning would stop being the tuning.

**`smoothingFactor` is an EMA on the *target*, not the output** (`setTargetColors`:
`old_target * f + new_target * (1 - f)`) — a pre-filter before the spring sees anything. The user's stored
value is `0`, so it is off. Worth knowing that the C++ fallback when the key is *absent* is `0.1` while the
JSON schema default is `0.0`; the stored config has the key, so `0` it is. Not ported, since porting it
would mean inventing a value the user does not have.

**`y_limit` does not apply.** `HybridRgbInterpolator` never overrides `setMaxLuminanceChangePerFrame`, so
the base-class no-op runs and the stored `0.03` is discarded. The schema agrees — it lists `y_limit` as
depending on `YuvInterpolator`/`HybridInterpolator` only. **So the algorithm the user liked has no
per-frame slew limit of any kind**, which is the first piece of evidence against the one Orbit had.

**50 Hz is both a timer and the tuned step size.** `updateFrequency` becomes
`updateInterval = round(max(1000/max(freq, 20), 5))` = 20 ms, which drives a `QTimer` (`Qt::PreciseTimer`)
whose timeout reaches `InfiniteSmoothing::updateLeds` → `updateCurrentColors(now)`. The integration then
uses *measured* elapsed time, not the nominal interval, so timer jitter is absorbed. Frame arrival is fully
decoupled: `incomingColors` only sets the target, at whatever irregular rate frames turn up. That is
already Orbit's shape (`target` vs the smoothed state), so the port mapped without restructuring.

### What Orbit does now

`ScreenSpring` in `ambient.rs`: position and velocity per LED per channel, `0..=1` as in the source so its
literals need no rescaling. Each 20 fps tick integrates the **real** elapsed `dt` (clamped `[0.001, 100]`
ms), split into `ceil(dt / 20 ms)` equal sub-steps so each step is at or under the rate the coefficients
were tuned at. `advance` is a pure function of (state, target, dt) — no clock, no I/O — so it is tested
without a strip.

`zeta = 26 / (2 * sqrt(150)) = 1.06`, marginally overdamped: no overshoot, which matters because a colour
that visibly sails past its target and comes back reads as a fault rather than as smoothing. Natural
frequency 1.95 Hz — ten times slower than the frame rate, which is why single-frame noise moves it so
little. Dominant pole −8.64, so a 116 ms time constant.

`ORBIT_SCREEN_STIFFNESS` and `ORBIT_SCREEN_DAMPING` override both, in the spirit of `ORBIT_SCREEN_GAMMA`:
the *shape* is settled by the port, but where on the calm/prompt curve the user wants to sit is taste.

### Numbers

`tools/screen-smoothing-probe.py` replays **one identical target stream** through both filters, so the
filter is the only difference — comparing two live runs cannot do that, because the content differs too.
Content is a synthesised walk: a dark subject crossing eight panning colour bands with exposure breathing
and capture noise, raw target jitter **17.1 counts/tick**, then a hard cut to bright.

| | jitter (counts) | sd | dev. from target | rise to 90% |
|---|---|---|---|---|
| raw target | 17.06 | 22.08 | 0 | 50 ms |
| old: exp 0.63 + slew 45 | 13.55 | 13.82 | 9.89 | 250 ms |
| **new: spring 150/26** | **9.20** | **7.88** | 27.37 | 350 ms |

Frame-to-frame jitter **32% lower**, and its standard deviation **43% lower** — the bigger of the two, and
the better match to the complaint: the old filter's reaction was not merely larger but far more erratic.

Read the third column honestly: it is **not** purely lag. Against a target that is itself jittering 17
counts a tick, any filter that smooths must deviate from it, and that deviation is the point. Phase delay
is the honest responsiveness number and the rise column is the one that bounds it — a genuine cut still
lands 90% in **350 ms** against the old 250 ms. That is the real cost, it is the behaviour the user's own
HyperHDR had, and the two env knobs move it.

### The slew cap did not survive

Removed. Three measurements, not a judgement:

1. Stacked on top of the spring it changed **nothing** — jitter, sd, deviation and rise all identical to
   three significant figures.
2. It binds on **51 of 59,103 channel-ticks (0.09%)**, and where it binds it shaves a 49-count step to 45
   — four counts, on one frame, invisible.
3. The algorithm being ported has no slew limit at all: `y_limit` is a no-op for this interpolator, and the
   look the user liked was produced without one.

A clamp that never engages is not a safety net, it is a second mechanism every future reader has to reason
about before concluding it does nothing. The spring already bounds its own rate — that is what `damping`
is — so the cap was solving a problem the exponential filter had and the spring does not.

### One inferred thing, marked as such

**Orbit passes `minBrightness = 0` to the spring where HyperHDR passes its backlight floor.** Orbit applies
`BACKLIGHT_FLOOR` upstream during the reduction (`wled.rs`), so the target already carries it and the
spring only needs `[0, 1]`. HyperHDR applies it both in processing *and* as the interpolator's clamp floor.
The difference is at most one count on a colour on its way to black, and it is a deliberate simplification
rather than something found in the source.

## The screen-following drag freeze: measured, and it is not a freeze (2026-08-25, parked)

Parked by the user mid-investigation ("pause this drag thing for now, investigate later on"). No code
changed — the only addition is a probe under `tools/`. Everything below is measured or read, and the one
thing that is neither is labelled as such.

### The tool, which is the part worth keeping

`tools/capture-diff.py` opens **one** long-lived Mutter ScreenCast session by either method, consumes it
through `appsink`, and per frame reports a `blake2b` hash of the **whole buffer** plus the four LED bands
(15% of height top/bottom, 5% of width left/right — the geometry `screen-color-probe.py` and `ambient.rs`
already use). Its headline number is the **longest run of byte-identical consecutive frames**, because that
is the only number that answers "did the strip have anything to follow?".

```
tools/capture-diff.py --method area    --rect 0,0,1920,1080 --cursor-mode 0 --seconds 10
tools/capture-diff.py --method monitor --connector HDMI-1 --seconds 10 --drag 780,213 --travel -650
```

`--drag` injects the drag through **`org.gnome.Mutter.RemoteDesktop`**, and that choice is the point. An
earlier pass drove a drag with `xdotool`, which on Wayland cannot reach a native client at all — so that
drag was never a window drag, and its "no fault reproduced" meant nothing. RemoteDesktop enters at the
compositor's own virtual input device, and the drag was confirmed to be real by grabbing the screen either
side of it: the target window's solid colour block moved from columns 360-1559 to 180-1379.

Two small traps it now carries in comments: `NotifyPointerMotionAbsolute` takes the stream path as `(sdd)`
and refuses `(odd)`; and `appsink` needs `gi.require_version("GstApp", ...)` or `try_pull_sample` simply
does not exist on the element.

### What it measured

GNOME 50.4, Wayland, HDMI-1 1920x1080 at scale 1.0, with the daemon's own screen mode running throughout.

| | during a genuine window drag | longest identical run |
|---|---|---|
| `RecordArea`, cursor-mode 1 | 129 frames / 3.94 s, **115 of 128 transitions changed** | 5 frames / 0.12 s |
| `RecordMonitor` HDMI-1, cursor-mode 1 | 148 frames / 4.40 s, **108 of 147 transitions changed** | 5 frames / 0.11 s |
| `RecordArea`, cursor-mode 0, ~250 Hz motion | 49 frames / 1.47 s, **34 of 48 transitions changed** | 7 frames / 0.17 s |

**`RecordMonitor`'s frame content during a drag was the whole hypothesis, and it is now measured: it
changes, and it changes no more than `RecordArea`'s.** The "opposite blind spots" idea is true for
fullscreen and dead for drags.

The control that the tool can see a freeze is in the same runs: the *idle* stretches after each release gave
longest identical runs of **71 frames over 3.14 s** and **61 frames over 2.85 s**.

The control the coordinator asked for — **is a fresh session's first buffer stale?** — was run, and the
answer is no. A window changed its background colour every 1.5 s and logged each change with a timestamp;
eight fresh `RecordArea` sessions each read only their *first* buffer, got it 0.11-0.17 s after opening, and
every one showed the colour that was current at that instant. So `grab-region.py`'s new-session-per-call
does not on its own explain five identical grabs, and the original evidence has to be explained some other
way. It is: see `docs/GOTCHAS.md` — it compared four band averages, not frames.

### What the Mutter source says about the two paths

Read from `~/orbit-references/mutter` at `main` (**51.beta**). Caveat that matters for anyone citing line
numbers: the installed compositor is **50.4**, where these files are still `meta-screen-cast-*-stream-src.c`
— the rename to `meta-stream-source-*.c` landed after 50. The structure below matched the observed behaviour
in every case, but it was read from 51 and not from what is running.

**Both streams learn that something changed in exactly the same way, so the damage-attribution theory is
not in the code.** `meta_stream_source_area_enable()` (`meta-stream-source-area.c:377`) attaches, per stage
view overlapping the area, `META_STAGE_WATCH_BEFORE_PAINT` → `before_stage_painted()` (:249); the monitor's
`maybe_reattach_watches()` (`meta-stream-source-monitor.c:407`) attaches the same phase → its own
`before_stage_painted()` (:191). Both callbacks do the same first thing:
`meta_stream_source_accumulate_damage(source, flags, redraw_clip)`
(`meta-stream-source.c:1404`), with the *same* `redraw_clip` from the *same* `ClutterStageView`. That clip is
the stage's redraw region, not a per-window damage list, so a window move reaches both identically. There is
no "the area stream misses window damage" mechanism to find.

Buffer reuse is guarded too, which kills the other plausible staleness story: `do_record_frame()`
(`meta-stream-source.c:1049`) reads each PipeWire buffer's age, and repairs a recycled buffer with the union
of the damage it missed out of a `ClutterDamageHistory`, falling back to a full-frame repaint when the age
is out of history.

**Where they really differ is *when* the copy happens, and it explains fullscreen and nothing else.** The
monitor source records at `META_STREAM_PAINT_PHASE_PRE_PAINT` from `before_stage_painted` when the view has
a scanout, and at `PRE_SWAP_BUFFER` from `stage_painted` (:148) — both of which read the view's own
framebuffer, and fall back to a `DETACHED` idle only when that recorded nothing. The area source has no such
path: both its watches only ever schedule `mtk_idle_add_once(maybe_record_frame_on_idle)` (:233), which
records `DETACHED` — a fresh offscreen composite of the actor tree clipped to the area
(`meta_stream_source_area_record_to_framebuffer`, :489). **A detached composite does not need the view's
framebuffer to contain anything**, which is exactly why `RecordArea` survives unredirected fullscreen and
`RecordMonitor` returns nothing. That is the mechanism behind the existing fullscreen finding, now read
rather than inferred.

**Why the fullscreen hole exists at all:** nothing inhibits unredirection. See the new bullet in
`docs/GOTCHAS.md` — `meta_compositor_disable_unredirect()` is public API whose own doc comment offers it for
recording, and its only callers in Mutter are the drag-and-drop feedback actor and two tests; GNOME Shell's
JS never mentions it. So the fix for the fullscreen case, if it is ever wanted, is *making the compositor
composite*, and there is no stream option that does it.

### Where to pick this up

1. **Get a hand drag measured.** It is the only gap. Run
   `tools/capture-diff.py --method area --rect 0,0,1920,1080 --cursor-mode 0 --seconds 20` and drag a
   strongly-coloured window across a screen edge by hand for the middle ten seconds, then the same with
   `--method monitor --connector HDMI-1`. If the longest identical run stays around 5 frames, there is no
   drag freeze and the user's symptom is somewhere else entirely — most likely the smoothing, or simply that
   a uniformly-coloured window *sliding along* an edge band does not change that band's average until it
   snaps on release.
2. **Then read HyperHDR's grabber, not more Mutter** — the user's own suggestion, and the right one given
   the above. `~/orbit-references/hyperhdr/sources/grabber/linux/pipewire/PipewireHandler.cpp`. If HyperHDR
   really did feel better during a drag while capturing the same pixels through the same portal-to-
   `RecordMonitor` route, the difference is in what it does with them, not in how it gets them.
