# Orbit — everything outstanding

One list, ordered by **how long each item takes**, shortest first. Written 2026-08-24, replacing the
"Left to do" section of `TASKS.md` and the forward-looking half of `analysis.md`.

**How to read it.** `Done` is how much real code exists, not how well it is designed — several 0% items are
fully specified and several high-percentage ones still need a decision. Estimates are bands, not promises.
An item that says *blocked* is waiting on a person or a piece of hardware, not on time.

**Sources folded into this file**, so nothing has to be re-derived:

* `docs/archive/currentAnalysis.md` — the user's screen-by-screen review of 2026-08-24. Every item in it
  appears below. It was the first document written from the position of *using* the app rather than
  building it, and it reads differently as a result: most of its entries are things that are present and
  wrong rather than absent.
* `analysis.md` — the gap analysis of 2026-08-23.
* `WORK_IN_PROGRESS.md` — long-form detail for anything parked. Where an item here has a spec, it is there.
* `PROJECT_PLAN.md` §6 — the original feature register, for the Tier-A names that never got a design.

---

## 0. Decisions this backlog *revises*

Two earlier specifications were overturned by the 2026-08-24 review. Both are recorded here rather than
silently replaced, because the old versions are written down elsewhere and someone will find them.

**The joystick's tap ladder is now the conventional way round.** Previously specified as double-tap =
Shift+Enter, triple-tap = Enter. Now: **double-tap = Enter, triple-tap = Shift+Enter.** This resolves a
caveat that was flagged when the original was written and never answered — that the old mapping put the
*frequent* action (Enter: send, confirm) behind the *longer* gesture. It is now the right way round, and
the note in `WORK_IN_PROGRESS.md` describing the old order is superseded.

**The power tile's ladder loses shutdown.** Previously: tile offers Hibernate, then Shutdown below it. Now:
**Sleep and Hibernate**, with **Shutdown moving to the quick-action grid** instead. That is a better split
than it first looks — the tile's escalation is now "sleep, or sleep harder", two things of the same kind,
while the genuinely different action sits somewhere it can be found deliberately rather than discovered by
long-pressing.

## 0b. Two questions from §0b, now answered

Both were open on 2026-08-24 and both were answered the same day. Kept because the answers changed what
the items *are*, not just their size.

**The joystick is for the mirroring view, and it absorbs another item.** The Trackpad's joystick was built
around **arrow keys**; this is a different job — *"for the mirroring, its for the pointer to move around.
it can be trackpad as well, but that would take a lot of space."* So a joystick rather than a pad, because
the mirror view has no room to give away. And it is **mode-switched**: *"the same joystick will be used for
panning as well, like it will have mode of panning or pointer or aanythign else that if we find anything
suitable."*

That merges the previously separate "pannable trackpad while mirroring" item into this one — panning is a
*mode of the joystick*, not a second control. See #24 below, which is now the same feature.

**Audio routing means Bluetooth, not the control that was removed.** Three things were tangled under one
name, and only one of them failed:

* **Route-switching from a remote button** (speaker / earpiece / laptop) — built, tried, and removed by the
  user on 2026-08-21: *"doesn't work well... the native phone control are fine."* The recorded reasoning is
  sound — a remote route-switch has to guess the current route, round-trip, and race the phone's own
  in-call UI. **The specific failure mode was never written down**, which is a gap in these documents
  rather than a fact about the feature.
* **Call audio captured by an app and forwarded** — ⛔ impossible, Android blocks third-party call-audio
  capture. Cut as Tier D in `PROJECT_PLAN.md`; never attempted.
* **Call audio over Bluetooth hands-free** — **works, and is already configured.**
  `~/.config/wireplumber/wireplumber.conf.d/51-orbit-bluetooth-headset.conf` adds the `hfp_hf`/`hsp_hs`
  roles and mSBC that were missing, so the phone presents as `audio-gateway` with the laptop as receiver.
  It needed configuration, not code, and it sidesteps the Android restriction because the routing is the
  *phone's own*, not an app's.

**So the button should drive the third one** — connect or disconnect the laptop as the hands-free unit —
and must not re-attempt the first. Different mechanism, and the one that works. Sized as #46a below.

**Added 2026-09-07: the *control* half no longer needs the cable, and that was a mistaken belief rather
than a limit.** `TelecomManager.acceptRingingCall()`/`endCall()` need only the runtime permission
`ANSWER_PHONE_CALLS`, so answering, rejecting and hanging up now go over the ordinary link, with the ADB key
events kept as the fallback. Silencing the ringer was added alongside — GSConnect's most-praised telephony
button, and the phone un-mutes itself so a sleeping laptop cannot leave a phone silent. #58.


## 0c. Schedules live on the ESP, not on the laptop — reversed 2026-08-26

The user overturned this one, and their reasoning is better than the reasoning it replaces:

> *"i think we have schedules defined within esp8266. we write and enable them on esp level. not
> computer level. so well surely we can write them computer level too, but again that makes it two
> types of schedules them. esp one is simpler, adn on computer it can go xomplex"*

**They are right that it already exists.** `NODEMCU_v1.6.ino` has a complete scheduler, not a stub:
ten EEPROM slots behind a signature guard so stale bytes never load as live alarms; NTP with a
`MIN_VALID_EPOCH` of 2026-01-01 that rejects the 1970 fallback clock; a day-of-week bitmask; a one-time
flag; **chains of up to four actions**; 27 action ids covering relays on *and* off, all three dim modes,
all five fan speeds and the 12 AC buttons; and per-slot fire bookkeeping (`alarmFiredDay` /
`alarmFiredMin`) so a schedule survives a skipped minute without ever firing twice for one instant.
Four HTTP endpoints are already exposed: `/api/getAlarms`, `/api/saveAlarm`, `/api/clearAlarms`,
`/api/clearAlarm`. The daemon already **reads** them — `Esp::alarms()`, D-Bus `EspAlarms`,
`orbitctl esp alarms`.

**What was written down before, and why it does not hold.** `integration/esp.rs` cites RECON §6.2:
alarms are read-only because "the daemon has a real clock and no EEPROM to wear out".

* *EEPROM wear* — `saveAlarms()` writes 100 bytes per edit. Reaching a flash endurance limit would take
  hundreds of edits a day for years. Not a real constraint.
* *The daemon has a real clock* — true, and beside the point, because **the ESP fires with the laptop
  off.** That is the three-device independence the user has now asked for five times. Device-level
  scheduling is the stronger option here, not the fallback.

**The "two types" worry, resolved.** They are not two kinds of the same thing if the line is drawn at
*clock versus condition*:

* **Time-of-day schedules for relays, fan and AC live only on the ESP.** One screen, one store, one
  truth, and it survives the laptop being off or away.
* **The laptop's profiles engine keeps conditional rules** — presence, sunset, "when I start work" — and
  anything the ESP cannot physically reach, such as the strip. It never gets a clock field, so there is
  nowhere for the two to disagree.

**One requirement this creates that would otherwise have been missed.** Alarms are frozen until NTP
locks (`timeSynced`), so after a boot with the router down a schedule silently does not fire.
`/api/status` already returns `sync`, `t`, `min` and `dow`, so the screen must show *"device clock not
set"* rather than a list of schedules that look armed and are not. And the 12 AC actions should be
hidden or marked dead while the IR LED is broken, or the screen offers twelve buttons that cannot work.

**Revised sizing:** daemon write-ops through the existing funnel plus D-Bus and `orbitctl`, ~1–1.5 h;
the phone screen, ~3–4 h, of which the action-chain builder is nearly all of it. About half a day, where
this file previously implied several days of engine work.

---

## 1. Minutes each — batch them in one pass

| # | Task | Done | Notes |
|---|---|---|---|
| 1 | ~~Wire `notify_flash` into the notification path~~ | **DONE 2026-08-26** | It was not one line. Wiring it needed a *policy* — which classes flash, and what counts as a new event — and both first answers were wrong. See `CHANGELOG.md`. |
| 2 | ~~Drop the useless laptop commands~~ | **DONE 2026-08-26** | `ping-laptop` and `what-is-playing` removed from `~/.config/orbit/commands.json` (backed up alongside it). `lock` is the only command left, which is worth noticing: the run-commands list is now thin enough that #18's quick-action grid is the better home for this kind of thing. |
| 3 | ~~Multi-line note previews show `…`~~ | **DONE 2026-08-26** | `collapsedPreview()` in `OrbitNotes.kt`. Fixed a second bug found while writing it: a note starting with a blank line showed an **empty** notification. |
| 4 | ~~Dead code in `ui/Lights.kt`~~ | **DONE 2026-08-26**, partly by refusing | `Brightness()` and `Toggle()` deleted (120 lines) and **five** unused imports removed, not two. `AcGrid`/`AC_BUTTONS` **kept** and annotated `@Suppress("unused")`: that button table is a hardware fact verified three ways against the real handset, the AC screen is parked rather than cancelled, and deleting verified data to silence a lint would mean re-deriving it from the remote when the IR LED is replaced. `getValue`/`setValue` also looked unused to a grep and are not — 16 `by` delegations need them. |
| 5 | `docs/password.txt` | — | A 52-byte credential file in `docs/`. **Left untouched deliberately** — something may read it and it is not mine to read or move. Take it out of the repo yourself. |
| 6 | Sparkle duration | 90% | Live at 900 ms. If it is wrong it is one constant plus an OTA. Needs eyes, not time. |

## 2. One sitting each

| # | Task | Done | Notes |
|---|---|---|---|
| 7 | ~~**Keyboard covers the screen instead of moving it**~~ | **DONE 2026-08-26** | Reported in **two** places (Media search, Trackpad) and it was one cause, as predicted — but the sizing was half wrong. `TrackpadActivity` *already* had `adjustResize`, with a comment explaining why, and there were **zero** `imePadding()` calls in the whole Android source, so the declared resize had nothing consuming it. Fixed at the window root in `MainActivity` (one place, and it survives `OrbitApp`'s early return for the full-screen trackpad) plus `adjustResize` on `MainActivity` itself. |
| 8 | ~~**Traffic-light status ring**~~ | **DONE** — built 2026-08-25, installed and in use | The oldest outstanding promise in the project — item 4 of the 2026-08-22 list, deferred four times. Spec complete. Also the answer to *"no indicator ring"* on the home page. |
| 9 | ~~**Media source list keeps reordering**~~ | **DONE 2026-08-26** | *"the list of source playing kind of shuffles themselves based on teh playing media. but i want to keep their position fixed once they are in the list."* Fixed in `SourcePicker` itself rather than at its one call site, so it cannot be bypassed: `rememberFirstSeenOrder` assigns each id a slot on first sight and never reassigns it. An id that leaves keeps its slot, so a player that restarts returns to where it was instead of to the end. Deliberately **not** fixed in the daemon — the daemon's playback-derived order is correct for what it is for (`DeskPlayers.pick` needs it); this is a presentation concern and only this list has it. |
| 10 | ~~**Album art missing on the small media card**~~ | **DONE 2026-08-26** | Root cause was a **duplicated claim, not a wiring gap**. Both cards carried their own comment saying `deskmedia` sends no art field — true once, and made false by the browser extension publishing per-tab artwork. Only the large card's copy was ever corrected. `ArtTile` is now `internal` and shared at 44dp, so the two cannot drift again. |
| 11 | ~~**Notifications dismiss when tapped** (laptop)~~ | **DONE 2026-08-27** | The premise is stale: a `default` action **does** exist and is wired to `UserAction::Activate`. Tapping the bubble sends the phone notification's `contentIntent` — so it *opens the app on the phone* — and clears it there if the app set `FLAG_AUTO_CANCEL`, which is exactly what tapping it on the phone would do. So it is coherent, not broken; the objection is that you tapped something on the *laptop* and the result appeared on a device in your pocket. Making the click open Orbit's own popup instead is **not** the one-liner this entry implied: the daemon interface exposes **no signals at all**, so there is no daemon→Shell channel to raise the menu with, and adding one is real work on both sides. **Closed by the user, and it was never about phone notifications at all:** *"i meant that the photo from phone notification - tapping on it does nothign but dismiss, and now that is fixed, and now it does open the image in question."* The fix was a `default` action on Orbit's own photo-saved notification — `default` is a name the freedesktop spec reserves for the body click and only works under that exact name, so it could not carry the `local:` prefix every other local action gets. The phone-notification behaviour stays as it is: tapping opens the app on the phone, which is what tapping it on the phone does. No daemon→Shell channel needed. |
| 12 | ~~**Capsule shows the playing media name**~~ | **DONE 2026-08-26**, needs a logout | The data was on the feed but **not being fetched** — `_mediaSection.refresh()` only ran while the popup was open, so a capsule-only reader would have seen nothing. Now polled always, with `_apply()` gated on the menu being open so the closed case is one D-Bus call and no drawing or art decode. Playing-only (a paused title must not sit in the panel for an hour), capped at 24 characters because the capsule label never ellipsizes and would shove the clock along on every track change, and prefixed `♪` so a track title does not read as the name of a paired device. |
| 13 | ~~AC screen~~ **PARKED** | 15% | IR button table verified three ways; the grid exists as dead code; `acButton()` is wired. Remaining question is presentational: a remote that cannot read state back. |
| 14 | ~~**Volume bar restyle** (both pages)~~ | **DONE 2026-08-27** | `ui/Track.kt` — 14 dp bar, fill clipped by the pill so a low level reads as a rounded sliver rather than a square stub, **no thumb**. Losing the thumb is functional, not cosmetic: a thumb is a handle, so the only place a drag could start was a 14 dp circle and the rest of the control was dead. The whole width is live now, and tap-to-set works — which needs `detectTapGestures` and `detectHorizontalDragGestures` in **two** `pointerInput` blocks, because one block lets the first detector swallow the down event. **Four** call sites converted, not three (Home's laptop volume, the strip's three bars, and the per-source volume on Media, which was the one that sat two rows from Home's and made the pages disagree). The playhead deliberately keeps its thumb: a seek bar's thumb is a position readout, not a grab handle. |
| 15 | ~~**Volume speaker icon reflects level, taps to mute**~~ | **DONE 2026-08-27** | Tap silences and restores, with a new `SpeakerMuted` glyph that shares its cone with `Speaker` so the two swap in place rather than reading as different controls. **Level-based rather than a real mute, and that is a protocol limit worth naming:** the phone reaches the laptop's volume through a remote-playback `VolumeProvider`, which carries a level and no mute bit. So it drops to zero and *remembers where it was* — a mute you have to guess your way back from is just "set to zero". A real mute now exists on the laptop's own D-Bus surface (`SetMasterMute`) and the desktop popup uses it; giving the phone one means a new session-protocol op, which is #62's territory. **Superseded 2026-08-31 by #62**: the op exists (`protocol/mute.rs`), the row's glyph is a real mute, and the level is left where it is — so there is nothing to remember and nothing to guess your way back from. The level-based path survives as a fallback for a daemon that does not report `master_muted`, and only for that. |
| 16 | ~~**Continuous colour picker for the strip**~~ | **DONE 2026-08-27** (laptop) | Barycentre's Lights section now carries a native `<input type=color>` — continuous, keyboard reachable, remembers recent choices, one element. A hand-drawn canvas wheel would have been more code and worse at all three. Fires on `input` so the strip follows the picker while it is open, throttled to 120 ms because a drag would otherwise queue dozens of POSTs behind a single-core web server. **The hard part was not the picker:** a colour written underneath screen-following survives about 50 ms, so it reported success and the wall stayed dark. An untimed colour now takes the strip and says so (`switched_from`); a timed one does not, because that is a flash and it restores itself. The phone's own picker is still twelve swatches — same route, so it inherits the fix but not the UI. |
| 17b | ~~LUT-based strip calibration~~ | **NOT APPLICABLE — closed 2026-08-29 without building** | — | Filed on my own mistaken description and closed an hour later after actually reading `sources/lut-calibrator/`. **HyperHDR's LUT calibrator does not calibrate the strip.** It calibrates the *capture path's colour-space interpretation*: you play a specially authored MP4 (the `ffmpeg` command lines that produce the SDR/HDR, yuv444/yuv420 variants are in `BoardUtils.cpp:37-41`) through a media player into an HDMI grabber, and it solves for YUV range, BT.709 vs BT.2020 primaries, and the transfer curve — 117 references to YUV/BT.709/BT.2020/HDR in `LutCalibrator.cpp`. It never measures an LED. None of that exists here: Orbit captures through PipeWire screencast from the compositor, which hands over known-format full-range RGB with no YUV and no capture card, so there is no colour space to solve for. Genuinely calibrating the *strip* would need a colorimeter or a camera pointed at it — different project, needs hardware. The by-eye knobs in `integration/calibration.rs` are the practical answer and cover the common faults. **The one item that survives from this family is #17c.** |
| 17c | HDR tone mapping for screen following | 0% | Unknown until an HDR display is in play | HyperHDR's `automaticToneMapping`, which is **disabled** in the user's own database and only matters for HDR sources. Would become real if this laptop drives an HDR monitor and the compositor hands PipeWire HDR buffers — at which point screen-following colours would read as washed out and this is the reason. Not worth building speculatively; recorded so the symptom has a name if it ever appears. |
| 17 | ~~**Named strip presets**~~ | **DONE 2026-08-27** (laptop) | `automation/presets.rs` — name + colour + brightness, 24 max, case-insensitive names, temp-then-rename writes. Effect/palette/speed/intensity deliberately **not** stored yet: they are a separate WLED call with its own failure mode, and a preset that half-applies is worse than one that does less. Brightness is written before colour — the other order shows the old brightness at the new colour for one frame, which on a 99-LED strip is a visible flash. In Barycentre the swatch *is* the button, so a saved look is recognisable without reading its name. |
| 18 | ~~Quick-action grid: six more buttons~~ | **DONE 2026-08-27**, needs a logout | Five tiles, not six: **Lock**, **Do not disturb**, **Sleep**, **Hibernate**, **Shut down**. Light and fan were already in the popup's room row and Orbit Node on/off is the strip source selector, so adding tiles for them would have been a second control for the same thing. All five go through GNOME and logind rather than orbitd — a deliberate exception to "every tile is a daemon call", because these are the desktop's own business and the daemon has no such methods. Shut down goes via `org.gnome.SessionManager.Shutdown()` **specifically so GNOME's own confirmation dialog appears**; logind's `PowerOff` goes straight down, and a mis-tap two tiles from Refresh must not be able to switch the machine off. Lock uses `org.gnome.ScreenSaver`, the same interface the proximity lock already uses, so the two cannot diverge. DND is GNOME's real switch (`org.gnome.desktop.notifications show-banners`, inverted) rather than an Orbit setting, so it shows in the calendar popover too. |
| 19 | ~~Search needs a "searching" indication~~ | **DONE 2026-08-27** | The entry was **stale**: a `Search.Running` state and a sentence naming the query were already there. What was missing was *motion* — a line of static text among other static text is not read as *happening*. Added a sweeping 2 dp bar, per-frame accumulated rather than an infinite tween (a tween snaps when it wraps, and a sweep that jumps backwards reads as the stall it exists to deny), at a fixed height so it cannot start the flicker loop. |
| 20 | ~~Trackpad triple-touch (middle click)~~ | **DONE 2026-08-27**, fixed again the same day | Mirrors the two-finger right click, keyed on `maxPointers` rather than the live count because by the time a finger lifts the count has already fallen. Needed a once-per-gesture guard: three fingers report `ACTION_POINTER_UP` twice on the way down to one, and a doubled middle click opens and instantly closes a browser tab — which looks exactly like nothing happening. **It still did not fire**: the scroll reference is a *two*-finger centroid, and a third finger moves it, so the stillness test compared two different quantities and always failed. Reference re-seated on the third finger (which also stops a page jerking when a finger is added mid-scroll), and the tap window now runs from the last finger to land rather than the first. |
| 21 | ~~Joystick tap ladder~~ | **DONE 2026-08-27** | Double = Enter, triple = Shift+Enter, per §0. **Enter now costs one 300 ms tap window**, and that is unavoidable rather than sloppy: a second tap is only known to be *final* once the window passes with no third. Firing Enter immediately and Shift+Enter on the third would deliver both — in a chat box, the message sent and then a newline typed into the empty box. Haptic and an "Enter…" label fire on recognition so the wait is not silence. Reuses the latch-aware bracketing: a Shift already held from the extra-keys row is neither pressed twice nor released underneath the user. |
| 22 | ~~Strip off on suspend, restored on resume~~ | **DONE 2026-08-26**, revised the same day after a real suspend | `daemon/src/suspend.rs`. Built against HyperHDR's `SuspendHandlerLinux.cpp`, which supplied the resume delay I would not have thought of and *lacks* the inhibitor that makes the off reliable. Inhibitor confirmed held by `systemd-inhibit --list`. Restores the **source**, not the power bit. **First real suspend exposed two bugs:** the lock screen refuses `CreateSession` on resume (`Session creation inhibited`), and the sleep-off was persisting `enabled: false`, which disabled the 20-second supervisor that would have recovered on its own. Now: a non-persisting `sleep_off`, plus an unlock watcher on `org.gnome.ScreenSaver` — which also fixes screen-following dying on every plain screen lock. Supervisor recovery measured at 11.4 s by killing the grabber. Sleep and unlock edges still need a person. |
| 23 | ~~Screen-bias colour richness~~ | **DONE 2026-08-25** | *"not as rich in picking colors as hyperhdr was."* The "dominant colour" theory was **wrong** — HyperHDR has no histogram; `mappingTypeToInt` returns the same function for every mapping name. The real causes, read from its source: averaging in **linear light**, and gamma 1.5 applied *after* re-encoding, plus separate depths per axis (15% top/bottom, 5% sides) rather than one. Measured +11–33% saturation after; a reference implementation predicted `(10,11,14)` and the daemon reported `[10,11,14]`. |
| 24 | ~~Pannable trackpad while mirroring~~ | — | **Merged into #58** — panning is a mode of the mirroring joystick, not a separate control. See §0b. |
| 25 | ~~Mirror window title~~ | **ALREADY FIXED** | Stale. The wrapper exists — `tools/orbit-mirror-view.py` is a real `Gtk.ApplicationWindow` with `title="Orbit — phone"`, written to replace `gtkwaylandsink` because the sink accepts no input. **One caveat kept:** `pipeline.rs` still falls back to `gtkwaylandsink` when the viewer script is missing, and that path does show the sink's own title. That is a degraded mode reached only by a broken install, and a window with a wrong name beats no window. |
| 26 | ~~Same-tab search-and-play~~ | **DONE 2026-08-27** (daemon + extension verified; one key step needs a person) | The mechanism already existed and was in the wrong file: the browser extension holds a long poll for per-tab media commands, and a `navigate` command down that channel is the missing piece. **The daemon does not track the tab** — it queues an intent with `tab_id: 0`, and the extension, the only side that can see a tab close (`tabs.onRemoved`), decides whether to reuse the tab it remembers or open one. When the extension is not reporting there is nothing to queue to, so `xdg-open` runs and the reply says a *new* tab was opened; a queued `navigate` that nothing polls for is silence, not a reused tab. `same_tab` in the reply is now what happened rather than what was asked for, on D-Bus, on the phone protocol (`sameTabHonoured`) and in `orbitctl watch play --same-tab`. Verified by standing in for the extension: with a browser reporting, `{"ok":true,"same_tab":true}` and the `navigate` command arrived on the long poll carrying the URL; with none, the status line says a new tab will be opened and why. **Not verified:** the extension actually navigating, because Firefox loads it as a temporary add-on that has to be re-loaded by hand each run. The extension re-validates the URL itself (https, YouTube only) so its authority grows by exactly "navigate my own tab to a watch page" rather than "navigate anywhere loopback says". |
| 27 | Mute + DND, each device from the other | 0% | Phone DND needs `ACCESS_NOTIFICATION_POLICY` declared — a special access, not a runtime prompt, so it needs its own row in the permissions list. |
| 28 | ~~Trigger phone mirroring *from* the laptop~~ | **DONE 2026-08-27** | The popup's **Screen** button, plus `orbitctl mirror phone`. Verified end to end that day: a live session at 720×1600@30 with frames flowing. It is gated on the phone's screen passphrase being remembered and on the phone holding Android's screen-capture consent, and the button greys itself with the actionable reason when either is missing. |

## 3. A few sittings each

| # | Task | Done | Notes |
|---|---|---|---|
| 29 | ~~**Collapse the phone's notifications into one**~~ | **DONE 2026-08-27** | *"there are too many elements right now."* One persistent notification carrying **add note / lock laptop / send clipboard**, plus one per individual note. Android caps a notification at three actions, which is exactly the three asked for — that is luck, and it means a fourth button later forces a rethink. Connection status shown as a traffic-light colour so the one notification still reads richly. |
| 30 | ~~**Notes do not reach the laptop**~~ | **DONE 2026-08-26** | Traced, and the reality was worse than the report: the phone's `"sync"` handler **replaced** its note map with the laptop's set instead of merging, so a note written with the laptop away was saved locally, promised a sync by a toast, and then **deleted by the next reconnect**. The daemon was merging correctly all along — the suspicion that the engine was innocent was right, and the leader it was designed not to have turned out to be the side without the new note. Now merges by the daemon's own rule (tombstone wins, else later `updatedAt`) and pushes what the laptop lacks as individual `put`s. Verified both ways against the real phone. |
| 31 | ~~**Sticky notes on the laptop**~~ | **DONE 2026-08-27** | A note added on the phone should appear as something sticky on the desktop, and the laptop needs its own add-note that syncs back. Pairs with #30; do them together or the second cannot be tested. |
| 32 | **Multiple swipeable media cards** | 50% | **Desktop half done 2026-08-26**: the popup's card is now a stack over *both* devices — phone sessions and every laptop player, one per browser tab — with `‹ 2/4 ›` traversal, per-card transport and per-card volume. The phone app's Home tab is the remaining half. Fixing it exposed a live bug: `MediaSessions` returns `{active_key, sessions}` and the popup read `Array.isArray(list) ? list : []`, so **the desktop media card had been invisible entirely**, and the panel capsule's now-playing line was reading the same empty list. |
| 33 | **Media control card** | 40% | **Per-source volume landed on the desktop 2026-08-26** — each browser tab is its own player with its own id and volume, which is what made per-tab control possible, and it answers *"the per tab volume currently lives in mobiel app only, but i want the control somewhere in teh laptop as well"*. Still to do: the global row (play all / pause all), close, and mute ±step. *Closing* a source is the interesting one: for a browser tab it means asking the extension to close the tab, which is the first destructive thing the extension would do — worth a confirm. |
| 34 | ~~**Schedules screen**~~ | **DONE 2026-08-27** (laptop) | Barycentre's Schedules section, over the four endpoints that already existed — `/esp/alarms`, `/esp/alarms/set`, `/esp/alarms/clear`, `/esp/clock`. Ten EEPROM slots, weekday chips, an action list, a one-shot flag; reads back what the device stored rather than what was sent. `/esp/clock` is on the page because a schedule is meaningless if the device's clock never synced and nothing else would say so. Guards verified live: `d=0`, an empty action list, a bad slot and a missing token are all refused. Still a UI over the ESP's own scheduler, never a second scheduling engine — *"esp one is simpler, adn on computer it can go xomplex"*. The phone's screen is the outstanding half. |
| 35 | **Barycentre** — the laptop-hosted control page | 85% (2026-09-10: **This phone** section landed — device + grants, read from the manifest the phone was already sending) | A keystone, not a leaf. It retires the phone's Settings screen and hosts the scanned-document editor, so building either of those first means building them twice. Another route on the existing loopback server; loopback-only and token-gated, per the established security position. The security argument is settled and written into the module note — `serve` refuses a non-loopback bind, no CORS headers exist, so a foreign origin can neither read the page nor send the token header. **Live at `/ui`**: status with the three device lights; the room (relays, fan, scenes, profiles); the strip (sources, brightness, a continuous colour picker, saved looks); Schedules over the ESP's own ten EEPROM slots; *Which apps reach this desktop*, which is the notification exclude-list editor; and *This desktop*, which is the extension's own GSettings keys plus Known limitations — the popup's collapsed Settings row, moved. Building the settings section is what found the auth gate hole (see GOTCHAS). **Still to move in:** the phone's Settings screen and the scanned-document editor (#48). |
| 36 | **The Deck** — GNOME popup redesign | 85% | Use the old `roomcontrol@rohit.local` popup as the visual reference, per the user's judgement that its design is better than the current one. Its teardown discipline was mined long ago; its *looks* never were. **2026-08-26, both halves done.** Function first (a room section and live tiles), then the layout, after the user compared the two popups side by side: *"i dont want to omuch text and a list, i want grid with proper alignment."* Rebuilt as `lib/deck.js` in the reference's own idiom — geometry and a hairline border only, fill and hover from `popup-menu-item`, `:checked` from `-st-accent-color` so the accent is the user's. Three status rows to one line; six switch rows to three button rows; twelve tiles to one Phone row plus a collapsed **Settings** row holding everything that is configuration. Order is media → volume → lights → rest. **Remaining 15%:** eyes on it, and the per-source volume row (#33's territory) rather than only master. |
| 37 | ~~Lights controls must work with the laptop off~~ | **DONE 2026-08-25** | *"they were not avaiable even if when my laptop was off. it shouldnt happen."* The honest tension is recorded in `WORK_IN_PROGRESS.md`: a direct phone→ESP path is the "second client" the relay stagger's brownout guard warns about, **and** puts an unauthenticated device back on the network as the only gate. Answered by `OrbitDirect.kt`: the phone probes and drives both ESPs itself over Wi-Fi, with its own 1.5 s stagger floor and raw-socket HTTP/1.0 to sidestep `network_security_config.xml`. Verified with the laptop off. The screens also stay interactive when a device is unreachable, which was the other half of the complaint. |
| 38 | Merge `roomcontrol` into the phone app | 0% | Decided ("a definite yes"), never started. Kotlin + Compose already, so a merge rather than a rewrite. |
| 39 | Webcam's five defects | 0% | Needs a root modprobe change (two loopback nodes, so Orbit stops appearing under OBS's name) plus a probe-order fix. Parked by the user, not blocked. |
| 40 | ~~Stream health counts the wrong thing~~ | **80% — the lie is gone, the missing measurement is not** | The counter is incremented by whichever pump moves the bytes, and that turns out to differ by kind: for `mirror-out` and `audio-out` the pump reads the child's **stdout** and writes the socket, so the count really is past every element; for `webcam`, `mirror-in` and `audio-in` it writes the child's **stdin**, so it means only "the pipeline is accepting input". `StreamKind::counts_output()` now says which, `Status` carries `bytes_are_output` and a `health` sentence, and `orbitctl streams` prints `45 MiB in` rather than `45 MiB` — with the caveat in words, plus the two-frame `ffmpeg` check that would actually settle it. Seven tests, including that a webcam stream can never render without the caveat. **What is still missing is a real output-side counter**, and the cheap routes are not available: `identity silent=false` prints nothing on this GStreamer build and neither does `GST_DEBUG=identity:5`. The remaining honest options are a v4l2 frame grab from the daemon (ioctls) or a tracer. Until one exists, the status says the output is unmeasured — which is the property that stops it hiding the next bug, even though it does not catch it. |
| 41 | Screen mirroring refinement | — | *"needs refinement"* — deliberately unsized. Needs specifics before it can be estimated; today's `Unknown monitor` fix removed one class of failure but the request predates it. |
| 42 | ~~Notification ripple on the LED top edge~~ | **DONE 2026-08-29**, needs eyes | Composited into the ambient frame, never issued as its own command — a flash sent on its own is overwritten within 50 ms, which is why this had to live in the streaming loops. Replaces the whole-strip wash **while something is streaming**: blanking all 99 LEDs to announce a notification destroys the picture you were watching, which is the whole objection. `Light::flash` still washes the strip when nothing else is using it, and that is right. Two fronts leave centre 45 and travel to 30 and 60, distance measured as `|i - centre|` so they cannot drift out of symmetry, with an envelope that fades to nothing so the ripple *ends* rather than being cut off. Applies in screen mode **and** both music modes. Needed a flash *phase*, so `Light` now stores the start as well as the end — derived from time, not frames, because the frame rate swings 4.6→30 fps and a per-frame counter would make the ripple travel at a speed set by what was on screen. 7 tests. |
| 43 | ~~Frequency-positioned brightness~~ | **DONE 2026-08-29**, needs audio + eyes | A fourth ambient mode, `music-spectrum` / *"Music — by frequency"*. *"we will lit entire strip but not with high brightness, the brightness will be on focused area based on the hertz, that determines the position."* The whole strip sits at an 18% floor in its channel's band colour and a gaussian bright region rides the spectral centroid: bass lights the 32 bottom pixels, mids the two side edges, treble the 31 along the top. **The stereo split is kept** — reusing `Layout::left_side` rather than re-deriving it, because that split was wrong by 8 pixels once and was visible the moment anything was panned. Silence returns *no* centroid rather than 0.5, so a quiet passage does not park a bright spot at mid-height. Heights come from the layout's own edge iterators, since the two vertical edges run in opposite index directions and a range would invert one silently. 8 tests. Selectable everywhere the other sources are; the phone renders the label from the daemon. |
| 44 | ~~Browser tab share (send-tab)~~ | **DONE 2026-08-30** | Last item from the extension's original scope. `orbitctl send-tab` sends whatever page you are looking at to the phone, reusing the link plugin rather than inventing a second path — a tab *is* a URL and the phone already knows what to do with one. **Built without widening the extension's permissions**, which is the interesting part: the obvious route is `tabs.query`, and that needs the `tabs` permission, which would take the extension from "report media, collect media commands" to "read the address of every tab you have open". Instead the *content script* reports its own `location.href` when its page has focus — a script already running on a page needs no permission to read that page. The focused tab rides along on the existing media report, is allowlisted field-by-field in the native host like everything else, and is re-checked for `http(s)` in the daemon at the last point before it becomes a link on somebody's phone. Verified: a `file://` URL is refused, and the report expires on `BROWSER_TTL` so a browser that stopped reporting cannot have its "current tab" guessed at. |
| 45 | ~~Power tile: sleep / hibernate ladder~~ | **DONE 2026-08-27**, needs a logout | Three tiles rather than one cycling tile: a tile that cycles is a tile you can shut the machine down with by tapping twice. Availability is read from logind's `CanSuspend`/`CanHibernate`, and **all four answers are handled** — `yes`, `challenge` (allowed, polkit will ask), `no` (policy), `na` (the machine cannot). `na` is the live case here: swap on this laptop is zram only, and zram lives in the memory hibernation would have to write out, so there is nowhere to put it. The tile is greyed and says exactly that on tap, per §3.2 — never hidden, because an absent button teaches nothing. `Suspend`/`Hibernate` are called with logind's interactive flag so polkit can prompt instead of failing outright. |
| 46 | ~~Laptop as the phone's audio device — **surface it**~~ | **DONE 2026-08-29** | The audio path was already done and verified — it needed configuration, not code: `~/.config/wireplumber/wireplumber.conf.d/51-orbit-bluetooth-headset.conf` adds the `hfp_hf`/`hsp_hs` roles and mSBC WirePlumber does not enable by default. All that was missing was Orbit *knowing about it*, and now it does: `integration/btaudio.rs`, `GET /btaudio`, `orbitctl btaudio`, a Barycentre section and a popup tile. Reports its own reason for every false, because each needs a different action — Bluetooth off here, nothing paired, phone out of range, or an audio card in its `off` profile, which reads as connected over BlueZ and carries no sound. Verified against the real phone: connect 9.4 s, `profile=audio-gateway`, `bluez_card.F0_65_AE_BA_C7_AF` appeared, disconnect and a second idempotent disconnect both clean. |
| 47 | Focus-mode sync (vibrate) | 0% | Tier A, never started. Sets `RINGER_MODE_VIBRATE`, never silent. |
| 48 | Scanned-document editor UI | 0% | Every operation it needs already exists and is tested as CLI verbs — deliberately built first. Folds into Barycentre (#35). |
| 49 | Multi-segment strip support | 0% | The model is flat scalars, so it would only ever address segment 0. |
| 50 | Phone-side notification list screen | 0% | Never actually decided either way — it simply never came up. Worth an explicit yes or no rather than drifting. |
| 58 | **Call management from the laptop — the live-call half** | **80% — built 2026-09-07, needs one incoming call** | Answer, reject, hang up and **silence the ringer** all go through the companion app's own `TelecomManager`/`AudioManager` now, so **none of it needs the cable**; the ADB key events are the fallback. The round trips are verified against the real phone (each refused correctly with the phone's own reason and sent no key event) and `call status` names the missing grant plus the command for it. **What no amount of laptop-side work can verify is the call itself**: the ringer actually going quiet, the restore when the call ends, the Silence button's click reaching the plugin's own `ActionInvoked` watcher, and `endCall()` on a connected call. One incoming call settles all four. Blocking on nothing but that, plus `adb shell pm grant dev.orbit.companion android.permission.ANSWER_PHONE_CALLS` — until it is granted every action silently uses the cable, which is exactly what `route:` in `call status` is there to show. |
| 58a | Call row in the GNOME popup | 0% | Not built, deliberately. The desktop *notification* already carries Answer/Reject/Silence and appears without anyone opening a popup, and the island already rings. A popup row would be a second place to press the same three buttons, and it would cost a logout — four extension builds are already stacked behind one. `CallAnswer`/`CallReject`/`CallHangup` already exist on D-Bus, so it is cheap whenever it is wanted; Silence would need a `CallSilence` method adding to `main.rs`. |

## 4. A week or more, or open-ended

| # | Task | Notes |
|---|---|---|
| 51 | Tailscale / cross-network access — **unparked 2026-09-12, phase 1 code done, see §10** | **The office-WiFi case.** Mirroring worked there today, but discovery across mutually-unroutable subnets is the documented 100%-packet-loss scenario, and no amount of local fixing helps. |
| 52 | Universal search from the laptop | Tier A, no design. |
| 53 | ~~Local LLM automation composer~~ | **PARTLY DONE 2026-08-30 — the voice half shipped** | Tier B | The *"weakest feature even there"* judgement was about an LLM in the **voice** path, on a latency measurement of 15-25 s. That measurement no longer holds: a 3B Q4 with GBNF-constrained output answers in ~2 s, and it is reached only when the anchor matcher has already refused, so the common case never pays for it. Shipped as `voice/understand.rs` + `tools/orbit-understand.py`, and it does what was asked — *"if i say its too dark here, can you turn on the lights? it should listen and turn on the main light."* **Still outstanding is the original item**: the propose-then-approve *automation composer*, which needs a target to compose into. There is no rule engine, and the ESP alarm **write** path exists on the device but is not driven from the daemon — build that first. |
| 54 | Wi-Fi credential sharing | Tier A, no design. |
| 55 | Ephemeral browser fallback share | Tier A, no design. |
| 56 | Screenshot sync + annotation handoff | Tier A, no design. |
| 57 | Todo board alongside sticky notes | Tier A, no design. |

## 5. Blocked on a person or a part, not on time

| Item | What unblocks it |
|---|---|
| **Flash `ARDUINO_v1.6` over USB** | One cable trip. It carries the optocoupler fix *and* the bootloader-entry command, and installing the second makes it **the last USB flash** — everything after is OTA. Note the upload baud while you do it: 57600 confirms the boot address is right, 115200 means one constant changes. |
| Arduino OTA end-to-end | The above. The bridge is built and byte-flow is proven in both directions. |
| Browser extension permanent install | An addons.mozilla.org account. Until then it is a temporary load lost on restart. |
| Sparkle and screen-following appearance | Eyes on the strip. Neither has been seen by a human — every claim about them is from logs and frame counters. |
| ~~Reset-line OTA as a second path~~ | **DECLINED by the user 2026-08-27** — no hardware changes. It stopped being optional the day it was needed: arming the bridge put the Arduino into its bootloader and, with the DTR-capacitor reset measured as ineffective on a 5 V board, only a USB cable brought it back. The consequence is now a standing rule rather than a task: **the AVR bridge may only be armed with a cable within reach.** See `GOTCHAS.md`. |

---

## Suggested order

Not the same as the list order, because some cheap things unlock others:

1. ~~**The minute-tasks in §1**, in one pass.~~ — done 2026-08-26.
2. ~~**Keyboard/IME fix (#7)**~~ — done 2026-08-26.
3. ~~**Traffic-light ring (#8)**~~ — built 2026-08-25.
4. ~~**The three small media bugs (#9, #10, #12)**~~ — done 2026-08-26.
5. **AC screen (#13)** — mostly wiring, and it removes a "not built yet" placeholder sitting one swipe from working screens.
6. ~~**`OrbitTrack` (#14, #15)**~~ — done 2026-08-27, and it was four call sites.
7. **Colour picker and presets (#16, #17)** — closes out the original strip complaint.
8. **Notes round trip (~~#30~~, #31)** — #30 fixed 2026-08-26. #31 (sticky notes *on the laptop*, and a laptop-side add that syncs back) is the remaining half; `orbitctl notes add` already works and syncs, so what is missing is the desktop surface, not the sync.
9. **Barycentre (#35)** before the phone's Settings screen or the scan editor, or both get built twice.

**Then stop and re-read this file**, because by that point roughly half of §2 will be done and the ordering of §3 will have changed.

---

## 6. Added 2026-08-24, after the §0b answers

| # | Task | Done | Band | Notes |
|---|---|---|---|---|
| 58 | ~~**Mirroring joystick, mode-switched**~~ | **DONE 2026-08-27**, minus pan | One–few sittings | Built as `MirrorStick.kt`, bottom-right of the mirror view, reusing the two paths a physical mouse already used — `queueMouseMotion` (coalesced to one packet per frame) and `sendScroll` — so **nothing new goes on the wire** and no laptop-side change was needed. It exists because POINTER mode *warps*: it puts the pointer where you tapped, which is fine for a button and useless for nudging a slider once a 1920-wide screen is scaled into a phone. Modes are **pointer** and **scroll**, cycled by tapping the knob's centre rather than a separate button that would be another thing to hit while reaching for the stick. Response is squared with a 14% dead zone, because one stick must both place a pointer within a few pixels and cross 1920 of them, and a linear curve cannot do both; the dead zone stops a resting thumb making the pointer creep. **Pan landed later the same day, with zoom.** Zoom is a *view transform* (`scaleX`/`scaleY` plus a translation), not a relayout — which is the decision that carried the feature: Android inverts a view's transform when dispatching touches, so `sx()`/`sy()`, the view-pixels-to-stream-pixels mapping the whole input path rests on, needed no change. A relayout would have made every one of those mappings wrong in a way that only shows as clicks landing elsewhere. Zoom is two buttons rather than a pinch, because pinch is already taken twice over — two fingers are a scroll wheel in POINTER mode and real pass-through multi-touch in TOUCH mode. Pan is offered as a joystick mode **only while zoomed**, since at 1× there is nothing to pan, and the stick drops back out of it by itself when zoom returns to 1×. **Absorbs #24.** |
| 59 | ~~**Full-screen keyboard**~~ | **DONE 2026-08-27** | A few sittings | `ui/Typewriter.kt`, opened from a fourth trigger on the Trackpad screen. Five rows drawn as keys, with the typewriter feel coming from a **shoulder** — a darker slab offset 3 dp below each cap, so a key stands above the deck rather than being a rectangle painted on it. Cheaper than a shadow and it survives both palettes, which a soft shadow on a dark surface does not. Monospace labels, because a row of single letters in a proportional font looks unevenly spaced even when the caps are not. **It shares the pad's latches**, exactly as this entry's note demanded: every keystroke goes through the one `TrackpadPad` the screen already owns, so a Shift latched from the extra-keys row is the same Shift here. A keyboard with its own modifier state would have fought that, and the symptom is a Shift stuck down on the laptop with nothing on the phone able to lift it. Modifiers **latch** rather than hold, because a finger on Ctrl cannot also press S. **Letter keys send unshifted keysyms** even with Shift latched: the modifier is genuinely down and bracketed around the tap, so the laptop's own layout decides what Shift+2 is — sending a shifted keysym as well would get one character right and every punctuation key wrong. The held set is also named in words at the top, because a stuck Ctrl is the worst thing this screen can cause and a lit key is easy to miss on a screen full of keys. |
| 46a | ~~**Bluetooth hands-free action button**~~ | **DONE 2026-08-29**, needs a logout for the tile | One sitting, as sized. `Device1.Connect`/`Disconnect` over BlueZ, and **not** the route-switching control that was removed — different mechanism, and the one that works. **The interesting decision was identifying the phone**: by the profile it advertises, not by name or a stored address. The paired device offering `Handsfree Audio Gateway` (`0000111f`) is a phone; a headset offers the *unit* UUID (`0000111e`) instead. Measured on this laptop's four paired devices — the phone reports the AG UUID, both Bluetooth headsets report nothing — so it is exact rather than heuristic and survives a rename. `ORBIT_PHONE_BT` pins an address for two-phones-paired. 8 tests. |

| 61 | ~~**Desktop surface for CLI-only features**~~ | **MOSTLY DONE 2026-08-26** | One sitting | *"there are a lot of things i cannot use right now as they are still cli."* An audit of `orbitctl`'s verbs against the popup found the whole D-Bus surface already exported and the popup exposing almost none of it: six tiles, four of which only toggled the extension's own display. **Landed:** a room section (three relays as absolute switches, fan speed 0–4, strip source with per-source reasons, room profiles by name) and six live tiles — find phone, copy OTP, sound to phone, phone screen, GNOME tray, lock-on-leave, remote control. **Still CLI-only and deliberately so:** SMS, photos, the scanned-document verbs, `hunt` (a live readout with no sensible tile), and `voice` — each wants a real surface rather than a tile, and three of them belong to Barycentre (#35). |
| 63 | **A way to reset the phone's screen passphrase** | 0% | Minutes | Falls out of the 2026-08-26 fix. The guard deliberately requires the current passphrase to change it — right, given someone may pick the phone up — but there is now no path at all for a forgotten one except clearing the app's storage, which takes every other preference with it. Options: a reset gated on the device credential (`BiometricPrompt` / `createConfirmDeviceCredentialIntent`), which is the same bar as unlocking the phone and so adds no new hole; or a reset that clears only `orbit-screenguard`. The first is better and is barely more work. |
| 62 | ~~**Mute the source end, both directions**~~ | **DONE 2026-08-31** | One sitting | Requested 2026-08-26: *"if we are playing audio on pahone form teh laptop, like its laptops audio, so mute speakers of laptop"* and then, importantly, *"it shoul dbe for the phone to laptop routing as well."* The point generalises: whichever machine is the *source* of a forwarded stream should be mutable from the surface that started the forwarding, because both ends playing at once is an echo in a room rather than a feature. **The op is one op, sent both ways** — `daemon/src/protocol/mute.rs`, `{op:"mute", scope:"master", muted:bool}` — because "mute the laptop" and "mute the phone" are the same request pointed the other way, and one parser serves both. **Not `volume: 0`, and that is the whole item:** the phone's old speaker glyph dropped the level to zero and *remembered where it had been*, because the laptop's level reaches the phone as a remote-playback `VolumeProvider` which carries a level and **no mute bit** — and the remembered number was wrong the moment anything else moved the level. Both ends already had a real mute underneath (PipeWire's sink mute, Android's `AudioManager` stream mute); the protocol was the only part that could not say it. **Absolute, never a toggle**, and a missing `muted` is refused rather than defaulted — four surfaces can be looking at this at once. **`scope` is `master` and only `master`:** a player's mute would have to be faked from its level (MPRIS has a `Volume` and no mute; an Android `PlaybackInfo` is the same), so a per-player scope is refused *with the reason* instead of quietly given the fake version. Built: `SetPhoneMute` on D-Bus answering `{ok, device, muted}` where `ok` means *reached a phone* and not *Android agreed* (a refusal arrives later as `phone_audio[device].error`); `orbitctl media mute on|off`; the phone reporting its own `music_muted`/`music_volume`/`music_volume_max` on its state packet; `OrbitMedia` honouring the op, reading the stream state **before** writing because `adjustStreamVolume(ADJUST_MUTE)` is refcounted per client (GOTCHAS); a real mute on the phone app's own volume row with a 1300 ms optimistic hold; and the speaker glyph on the popup's media card, which mutes the *phone* and stays inert on a laptop card because this laptop's real mute is one section away on the Deck. 7 Rust tests + 14 Android JVM tests; 570 daemon tests pass. **Muting stayed out of routing on purpose**: the capture taps the sink's monitor, so muting one end leaves the other playing — two switches, never one, and nothing automatic, because both ends audible is a legitimate thing to want. **Not verified on the phone:** `adb` had no device and the cable was not attached, so the APK was built but not installed. The laptop→phone *send* is verified against the real connected phone; whether Android honours the stream mute (and whether this build refuses it with a `SecurityException`, which is what `music_mute_error` exists for) is untested. |
| 64 | ~~**Mirror view chrome rebuild**~~ | **DONE 2026-08-27** | One sitting | The joystick, zoom and pan all work — *"teh joysticka nd the zoom in an dout is good, btu the ui still needs rebuulding"* — but the mirror view's controls grew one at a time and look it: an "End" button bottom-left, two zoom buttons bottom-centre, a joystick bottom-right, and the mode-switch rows above, each placed where there happened to be room. They need laying out as one set of controls rather than four accretions, in the same idiom the popup's Deck now uses: geometry and a hairline edge, state carried by the accent, nothing labelled that a glyph can say. Deferred by the user until the function was proven, which it now is. |
| 65 | ~~**Keypress animation on the full keyboard**~~ | **DONE 2026-08-27** | Minutes | *"laterplease improvise the keypress anmation."* The caps currently rely on `clickable`'s ripple, which is the app's standard feedback and reads as flat on a key that is meant to look like it travels. What a key should do is *depress*: the cap drops onto its shoulder for the length of the press — a couple of dp of downward offset with the shoulder shrinking to match — which is the same trick the shoulder itself uses and costs no new drawing. Done that way. The cap drops the full height of its own shoulder while held (70 ms down, 120 ms back — a key is driven down and springs up, and equal timings read as sluggish), moved by padding rather than an offset so it keeps its size instead of showing a sliver of background beneath it. `awaitEachGesture` replaced `clickable`, which brought two things a ripple could not: the key **fires on press rather than release** — release is what a button does — and it **repeats while held**, at 380 ms then every 45 ms, near a Linux console's own defaults because this is driving a Linux machine. `KEYBOARD_TAP` haptics, which honour the user's keyboard-haptics setting rather than buzzing regardless. **Modifiers and Done deliberately do not repeat**: these latch, so a repeat would toggle one many times a second and leave its state a coin flip. Measured: one tap = 1 keystroke, a 1.2 s hold = 19 (matching 1 + (1200−380)/45), a 1 s hold on shift = exactly one toggle. |
| 66 | ~~**Wake word and natural-language voice**~~ | **DONE 2026-08-30** | Several sittings | Not on the original list; grew out of the ESP-mic work. Wake word (openWakeWord) on the laptop because the C3 cannot carry a model — PROJECT_PLAN §9a.1 pre-authorised exactly that retreat. Audio streams from the node's INMP441 over UDP with a sequence number. Recognition is three tiers: Vosk phrase grammar, anchor matcher, local 3B model, in ascending cost. `orbitctl trace` shows it live; `orbitctl match` is a dry run. See CHANGELOG 2026-08-30 for the three matcher bugs and the capture bug that were causing the unreliability — all four were invisible until natural sentences were tested and a live trace existed to read. |
| 60 | ~~**Keyboard shortcut remapper**~~ | **DONE 2026-08-27** | A few sittings | The GSettings route, as planned — Orbit *populates* `org.gnome.settings-daemon.plugins.media-keys custom-keybindings` rather than grabbing keys in the Shell. So the shortcuts appear in GNOME's own Settings → Keyboard, work whether or not Orbit is running, and can be removed there too. 21 actions, all **absolute** (`relay 1 on`, never `flip`): a key is pressed blind, and `flip` on a key is a light whose state depends on how many times somebody leant on it. Nothing destructive is offered. Editable in Barycentre. **The module is mostly about not destroying the three shortcuts this laptop already had** — ulauncher, a file-manager key, a Gmail key — since `custom-keybindings` is a shared list: an entry is Orbit's only if its `name` carries the `Orbit: ` prefix, a new path takes the lowest *absent* `customN` (counting would have overwritten a live `custom2`), and the list is only ever rewritten from the list just read ± one path. Verified end to end: the three survived, a conflict with `<Alt>space` was refused by naming ulauncher, deleting `custom0` was refused 403, a remap moved the binding instead of duplicating it, and the final state was byte-identical to the original. 12 tests. **Still open:** the richer Shell-grab route for chords GNOME's UI will not accept. |

### Notes for whoever builds #59

The protocol needs nothing new, and that is worth knowing before designing it. `TrackpadPad` already
sends any keysym (`tapKeySym`) and already brackets a modifier as two `key` ops with `pressed` true/false
around the keystroke — the same critical path the extra-keys row uses, so ordering is guaranteed and a
release can never be dropped. `KS_SHIFT_L` (0xFFE1) and friends already exist there.

**Reuse the latch-aware path rather than inventing a second one.** The joystick's Ctrl+ ring already does
`val bracket = !isLatched(KS_SHIFT_L)` precisely so that a modifier the user has *already* latched from the
extra-keys row is neither pressed twice nor released underneath them. A new keyboard with its own modifier
state would fight that, and the symptom would be a Shift that sticks down — the worst kind of input bug,
because everything typed afterwards is wrong and the cause is invisible.

Two design points from the existing surfaces that apply here:

* **Held modifiers need to look held.** The joystick's ring indication exists because rings 2 and 3 fire on
  *release* and the user cannot otherwise know what they are about to send. A modifier key that is latched
  must be visibly, unmistakably down — the reduced-motion rule applies with force, since the indication is
  load-bearing rather than decorative.
* **No cost to input latency.** The trackpad's whole value is ~5 ms end to end. Draw from the touch events
  already arriving plus one invalidate when something changed; never a separate animator ticking against
  the touch handler, and cache any gradient shader rather than allocating one per frame.

And the obvious trap, since this is a full screen of keys on a 720×1600 panel at 1.75 px/dp: a typewriter
layout with realistic key sizes does not fit a phone in portrait without either shrinking keys below a
thumb's accuracy or dropping rows. Decide which before drawing anything — that decision is the feature.

## 7. Parked 2026-08-25 — the drag freeze

**Status: parked by the user** — *"pause this drag thing for now. investigate later on."* Not abandoned, and
not for lack of a lead: there are three, and they are specific enough that resuming should be cheap.

**The symptom.** A window dragged along a screen edge does not change the bias light at all; the colour
appears the instant the mouse is released.

**What is established, with numbers.** Five frames captured through the daemon's own `RecordArea` path
during a continuous drag were **byte-for-byte identical in every sampled band**; the frame after release
showed the window (right band `(26,27,29)` → `(15,16,129)`). The daemon corroborated independently, sending
`[10,11,13]` throughout and `[10,11,33]` after. Frames arrive on time (23–40 fps, `last px` never older than
57 ms) and contain **stale pixels**.

**The user has seen HyperHDR do this correctly**, so it is achievable — this is not a platform limit.

### Where to start when this resumes

1. **Read HyperHDR's grabber first** — the user's own suggestion, and the right instinct. Already cloned:
   `~/orbit-references/hyperhdr/sources/grabber/linux/pipewire/PipewireHandler.cpp`. It opens a **portal**
   session with `{multiple: false, types: 1 (monitor), cursor_mode: 1, persist_mode: 2}` (~lines 445–470), so
   it is a *monitor* stream where Orbit now uses an *area* stream. **Do not consume or invalidate its stored
   restore token.**
2. **The one measurement nobody has taken:** does `RecordMonitor`'s frame *content* change during a drag?
   The two paths appear to have **opposite blind spots** — monitor dies under unredirected fullscreen (0 fps,
   measured) while area survives it (39 fps) but freezes on drags. That single test confirms or kills the
   whole hypothesis.
3. **The likely mechanism is damage tracking, not plane promotion.** A moving window is a poor candidate for
   an overlay plane, and the frozen frames were stale in *every* band rather than only where the window was
   — so the desktop stopped updating too. Follow `handle_record_area`
   (`~/orbit-references/mutter/src/backends/meta-screen-cast-session.c` ~line 660) and
   `handle_record_monitor` (~line 432) to their stream sources and compare **what marks each one dirty**.
   Also: `meta_compositor_disable_unredirect()` exists in `src/compositor/compositor.c` (~1335–1382) with a
   refcount, and a grep found **no caller** — worth confirming, and checking gnome-shell's JS separately.

### One control to run before trusting any of the above

`tools/grab-region.py` opens a **new ScreenCast session per invocation**. If a fresh session's first buffer
is stale, the five-identical-frames result is an artefact of the tool rather than evidence about the
compositor. The daemon's long-lived stream agreeing argues against it, but it has not been checked and it is
cheap. **Do this first** — everything above rests on that measurement.

### Why it is a reasonable thing to park

A drag is a transient of a second or two and the strip simply holds its previous colour through it. The
same feature's *too-reactive-to-video* problem affects content people watch for hours, which is where the
effort went instead.

## 8. Added 2026-08-31

### #63 — Keyboard light — **built 2026-08-31.** See `docs/CHANGELOG.md`; what is left is below

Asked for in the user's words: *"a switch of like keyboard lightening, that does this, lights up the down
edge of the strip regardless of the mode (screen or anything) that will help me see my keyboard in
darkness, even if i land on dark page of screen"*.

So it is an **override on one region**, not a mode. Whatever the strip is doing — screen following,
music, a static colour, a saved look — the LEDs along the bottom edge keep a fixed warm light so the
keyboard is visible. The failure it fixes is specific and worth keeping in mind: screen following on a
dark page turns those LEDs off exactly when the keyboard most needs them.

Where it goes: `daemon/src/integration/wled.rs` already has the edge geometry
(`TOP_EDGE_START`/`LEN`/`CENTRE`) and applies calibration in `send_frame()` — the override belongs in the
same place, after the source has produced its frame and after calibration, so it survives every source
without each source needing to know about it. The bottom-edge indices need working out the way the top
edge's were; note the strip is mounted around the screen, so "the down edge" is the run nearest the
desk.

Wants: a toggle and a brightness/warmth control in Barycentre (Strip section), and probably a
quick-settings tile, since reaching for it in the dark is the whole point. Consider whether it should
follow the room's light level or the time of day later — but the first version is a switch.

**Built.** `integration/keylight.rs` plus `wled::bottom_edge()`/`keylight_over()`, applied in `send_frame`
after calibration; a keeper in `main.rs` for when nothing else streams; `~/.config/orbit/keylight.json`;
Barycentre switch and two sliders; `orbitctl light keylight`; two absolute GNOME shortcut actions. The
bottom edge is `79..=98` + `0..=11`, 32 LEDs, pinned in tests against `led_region` and `BOTTOM_MID_SPLIT`.

**Outstanding on it, shortest first:**

* **Confirm the physical edge.** *Effort: one glance.* The index range agrees with every other statement of
  the geometry in the codebase, and one of those is an independent *observation* rather than a re-derivation
  — the VU meters were seen filling from indices 12 and 78 at the **bottom** of the screen, and 12 is the
  bottom-right run's first neighbour. So the range is probably right. What no test can check is the bottom
  edge lit on its own. Verified on the real strip that the light
  appears, that it survives screen following, and that it switches an off strip on — **not** yet that the
  lit run is the bottom one. If it turns out to be the top, the single fix is `bottom_edge()` and
  `docs/LED_STRIP_LAYOUT.md` is wrong about the whole strip, which matters far beyond this feature.
* **A quick-settings tile.** *Effort: 30 min, blocked on the owed logout.* Deliberately not built: four
  extension builds are already stacked behind that logout and a fifth could not be verified. The
  daemon-side surface it needs already exists (`LightKeylight`, -1 for "leave alone").
* **Keep the strip's own colour underneath it when idle.** *Effort: 1 h.* The keeper sends black plus the
  bottom edge, so switching the light on while the strip is showing a static colour of its own replaces
  that colour with darkness. Reading `seg[0].col`/`fx` once per takeover and using a solid colour as the
  base would fix the common case; an animated effect cannot be preserved at all, because the node runs no
  effect while realtime holds.
* **Follow the room or the clock.** *Effort: unknown, and specified as later.* The original ask ends "the
  first version is a switch", and it is.

---

## Voice accuracy, opened 2026-08-31

* **Add gain at the INMP441, or move it closer.** *Effort: hardware, minutes to try.* Measured: the
  microphone delivers speech at 1.7% of full scale and the daemon applies 14-17x to compensate, which
  amplifies the room along with the voice. Nothing clips, so there is headroom to spare. This is now the
  clearest single lever on recognition accuracy and it is not a software change. Blocked on the user
  being at the node.
* **Measure the fast-path hit rate over a day of real use.** *Effort: none, just wait.* The
  `"asking Whisper"` decline is now logged at `info!`. `journalctl --user -u orbit-daemon | grep
  'engine="stream"'` will show how often Vosk's text is trusted versus deferred, which is the number
  `STREAM_TRUST_SCORE` should be tuned against. Until then any change to that constant is a guess.
* **A middle streaming model, if one exists under 1.0x RTF.** *Effort: 1-2 h.* lgraph (205 MB) is
  rejected at 3.03x realtime. Nothing between it and the 40 MB small model is published by Vosk, so the
  realistic alternatives are a Whisper `tiny.en` streamed over a sliding window, or accepting the small
  model and leaning on the anchor matcher — which the score fix has just made materially better.
* **Real-voice comparison of the two recognisers.** *Effort: 15 min with the user.* `orbitctl mic record
  --keep`, then `python3 tools/orbit-asr-compare.py` on the captures. Everything measured so far used
  synthesised speech plus one real "Hey Jarvis"; on that one file Whisper was right and both Vosk models
  produced garbage, which is suggestive and is a single data point.


## Hindi speech, investigated 2026-08-31

Full findings, with measured numbers and the corpus, in **`docs/HINDI.md`**. Both directions are
possible; the models needed are now on disk. Summary and effort, shortest first.

* **#64 — Hinglish spoken at the *current* pipeline fires the wrong relay. Fix this first.**
  *Effort: 1-2 h. Not a Hindi feature — a safety fix.* Measured through `orbitctl match`, so no relay was
  fired: `पंखा बंद करो` ("fan **off**") is transcribed `fan speed one` and **would run `fan.speed(100%,
  number 1)`**; `छत का बल्ब बंद कर दीजिए` ("ceiling bulb **off**") becomes `turn on the light.` and **would
  run `relay.main.on`**. The cause is `language="en"` plus `BIAS_PROMPT` mapping Hindi phonetics onto
  *exact* command phrases, so the refusal path cannot help — the transcript matches perfectly. Same
  configuration also produced a **23,224 ms** Whisper repetition loop (`light red.` ×75). Three parts:
  (a) time-cap the Whisper request and reject collapsed-repetition text; (b) `is_question` checks only the
  **first** word, and Hindi marks questions clause-finally — `orbitctl match "light on hai kya"` ("is the
  light on?") **would run `relay.main.on`**; (c) optionally refuse a transcript that is a `BIAS_PROMPT`
  phrase repeated verbatim.
* **#65 — Hindi/Hinglish input and output behind an explicit language setting.** *Effort: ~1 day.*
  `~/.config/orbit/voice.json` → `{"language":"hi"}`, default `en`. Point `ORBIT_VOSK_MODEL` at
  `vosk-model-small-hi-0.22` (downloaded): **RTF 0.218 against the current en-us model's 0.222 in the same
  harness**, so the streaming path keeps its whole reason to exist, and it got **16 of 18** Hinglish
  utterances near-exact including loanwords. Then **skip the anchor matcher** and route the Devanagari
  transcript to `orbit-understand.py` unchanged — measured **17/20 intents at ~2.2 s** end to end on
  Vosk's real output. Swap `ORBIT_PIPER_MODEL` to `hi_IN-rohan-medium` (downloaded, 7-11x realtime) and
  **translate `mod.rs`'s reply templates into Devanagari** — that is the bulk of the day, and leaving them
  in Latin script produces confident gibberish ("charging" → शादी, *wedding*). Numbers and times need no
  work: espeak-hi reads `82` → *bayaasi* and `14:32` → *chaudah battis* already. `Speaker::ack()` is a
  chime, so it needs nothing.
* **#66 — `similar()`'s edit budget is computed from bytes, not chars.** *Effort: 1 line + run the tests.*
  `target.len()` is bytes while `distance()` counts chars, so a 3-char Devanagari anchor gets budget 2
  instead of 0. Over a 48-word Hindi vocabulary that is **99 collisions**, 97 of which vanish if the
  budget counts chars — including **`similar(ऑन "on", ऑफ "off") == true`**. Harmless today because no
  anchor is non-ASCII, which is exactly why it should be fixed *before* anyone adds one. **Until then, do
  not add Devanagari anchors to `intent.rs`** — Devanagari currently refuses cleanly and falls through to
  the LLM, which is the behaviour wanted anyway.
* **Rejected, with numbers, so nobody re-tries them.** *Effort: none — already measured.* **Whisper
  auto-detection**: 14/20 language accuracy (`ja`, `ms`, `id`, `th` on Hindi audio), +0.7-2.4 s, and it
  **breaks working English** — `turn on the main light` detected as Thai and transcribed to Thai script.
  **Whisper `small` for Hindi**: 6147 ms/utterance and *worse* Devanagari than Vosk. **Whisper `base` with
  `language="hi"`**: emits Perso-Arabic (Urdu) script on a third of the corpus. **`vosk-model-small-en-in-0.4`**
  (Indian English): poor on Hinglish and worse than en-us on plain English. **SenseVoice**: does not
  support Hindi at all — documented in `~/orbit-references/wyoming-faster-whisper/tests/test_funasr.py`.
* **#67 — Qwen3-ASR as the eventual single multilingual recogniser.** *Effort: open-ended, and blocked on
  memory, not time.* `~/orbit-references/wyoming-faster-whisper/wyoming_faster_whisper/qwen3_asr_handler.py`
  is a complete reference implementation: ONNX greedy decode, a forced-language suffix that lists Hindi,
  and free-form context biasing — which is the piece missing today, a way to bias *Hindi* decoding toward
  the command vocabulary. Its own notes give the price: **1.55 GB peak RSS**. Not a casual experiment on a
  15 GB machine already several GB into zram. Revisit if #65 proves the two-model split annoying.
* **Needs the user, not time.** Every input number above is on **synthesised** speech — real Hindi and
  Hinglish via `orbitctl mic record --keep` then `tools/orbit-asr-compare.py`. Separately, a taste
  decision: replies in **pure Hindi** ("पंखा तीसरी स्पीड पर है") or **Hinglish in Devanagari** ("फैन स्पीड 3")?
  Both round-trip correctly; pure Hindi more reliably, Hinglish closer to how commands are spoken.
* **Wake word is a different problem — say so when it comes up.** openWakeWord is trained on a phrase, not
  a language, so "Hey Orbit" is English either way and Hindi support changes nothing about it. The open
  question is **accent**: positives come from `libritts_r`, 904 US English speakers with no Indian-accented
  data. Untestable as written — training had not emitted an ONNX file yet, and the real answer needs the
  user to speak. If it does miss, the `hi_IN-*` Piper voices read Latin-script text with English phonemes
  and a Hindi acoustic model (checked: "hey orbit" via `hi_IN-rohan-medium` transcribes back as "Hey
  Orbit!"), so a slice of Indian-timbre positives costs one loop in `train-wake-word.py`. Piper publishes
  no `en_IN` voice, so that is the only local source.

### #68 — ~~Several commands in one sentence~~ **DONE 2026-08-31**

Asked for 2026-08-31: *"one more thing we will be implementing is support for multiple commands
triggering."* — "turn on the main light and start the fan", "lights off aur fan band kar do".

The matcher is built to find **one** intent and score it against the whole sentence, so a two-command
sentence scores badly for both and is refused. The work is to split first and match each part, which
brings two questions worth settling before coding:

* **Where to split.** Conjunctions ("and", "then", "aur", "phir") and clause boundaries. Splitting on
  every "and" is wrong — "turn on the light and dim it" is one command with a pronoun, which
  `resolve_pronouns` already handles and would be broken by a naive split.
* **The relay stagger is not optional.** `docs/GOTCHAS.md` and the firmware both record that two ESP
  relays must never fire in the same millisecond — a real inrush and brownout risk on a shared supply.
  The daemon enforces the stagger today because commands arrive one at a time; a multi-command sentence
  is the first thing that would issue two relay changes back to back, so the stagger has to be verified
  against this path specifically rather than assumed to carry over.

Also needs a decision on partial failure: if the first command works and the second cannot reach the
ESP, the reply has to say so rather than reporting either a flat success or a flat failure.

### #69 — `Oriserve/Whisper-Hindi2Hinglish-Swift` for the Hinglish path — **evaluated 2026-08-31, recommended**

Found while surveying what else exists (2026-08-31). It is a Whisper fine-tune that **outputs romanised
Hinglish in Latin script**, and it is built on **whisper-base — 72.6M parameters, the same size as the
model already running**, so the latency should be roughly the ~1.9 s we already pay.

Why it matters more than its accuracy figures suggest: Latin-script output means the **existing English
anchor lists would match Hinglish directly**, with no Devanagari anchors and no long tail of them. The
Hindi Vosk model transcribes Hinglish near-verbatim but in Devanagari, which is why every Hinglish
command currently needs either a new anchor or a ~2.2 s trip through the model.

Reported WER is high on general corpora (Common Voice 38.65, FLEURS 35.09, Indic-Voices 65.21) — but
those measure open-domain transcription, and this pipeline needs 19 commands. The anchor matcher's score
is the real test. No CTranslate2 build is published, so it needs `ct2-transformers-converter` first.

Sibling `Whisper-Hindi2Hinglish-Prime` is larger and more accurate; worth measuring the latency before
dismissing it, since Whisper's cost here is fixed per utterance rather than per second of audio.

---

**Outcome — measured, `docs/HINDI.md` §A.** The Latin-script claim holds and the recommendation is to
**replace the Whisper fallback with it**. Converted model at `~/orbit-references/ct2-hinglish-swift-int8`
(78 MB int8), harness at `tools/eval-hinglish-asr.py`, corpus and results in
`~/orbit-references/hindi-eval/`. On 20 synthesised utterances plus 3 real ESP-mic recordings, one model
in memory at a time:

| | Vosk en+hi (now) | whisper `base` int8 (now) | Hinglish-Swift int8 |
|---|---|---|---|
| median per utterance | 57 ms to finalise, streams at 0.47x | 1999 ms | 2068 ms |
| peak process RSS | ~300 MB | 1048 MB | 903 MB |
| correct intent (of 20) | 8 | 9 | 11 raw, **17** with romanised anchors |
| **wrong intent at ≥60%** | 3 | **7** | **1** |
| English controls | 4/4 | 4/4 | 4/4 |

The decisive number is the wrong-intent row, not the accuracy row. Whisper `base` does not transcribe
Hinglish, it translates it: `मेन लाइट बंद कर दो` came back as *"Turn on the main light."* and matched
`relay.main.on` at **100%** — a mains relay firing opposite to the instruction at the matcher's top
score. Swift writes `Main light band kar do.`, which the matcher refuses as ambiguous. Latency is a wash
(same architecture), memory and disk are lower, English does not regress.

**But it does not move Hinglish onto the ~0.4 s fast path**, and should not be described as if it did.
Whisper cannot stream — no partials, always a 30 s window — so a Hinglish command goes from ~2.2 s
through Qwen to ~2.1 s through Swift plus a free anchor hit. What improves is reliability and the audit
trail, not speed.

Follow-on work this measurement produced, in value order:

* **#69a — bar `step` from reaching `stop` in `similar()`.** All three recognisers heard `strip` as
  `step`, and `step` reaches `stop` by edit distance, so `strip ko neela kar do` matched `media.pause`
  at 100% in every column. This misfires in English too. Minutes of work; found by accident.
* **#69b — point `ORBIT_WHISPER_MODEL` at the converted model.** One config change; replaces the worst
  failure mode measured.
* **#69c — romanised ASCII anchors**: `band`/`bandh`/`bujha` (off), `chalu`/`jala` (on), `pankha`
  alongside `पंखा`, `tez`/`dheema`, `kya`/`hai`/`hain`/`kitne` (queries), `agla`/`gaana`,
  `neela`/`laal`/`hara`. All ASCII, so none of §3's Devanagari tokenise/edit-budget traps apply.
  `band` is a real English noun and needs a `spoken_for` guard. Plus Hindi numerals
  `ek do teen char paanch` in the slot parser — `fan ki speed teen kar do` already hits both anchor
  groups and is dropped only for want of a number.
* **#69d — relative fan speed intents** (`pankha tez karo` → faster, `pankha band karo` → 0). Nothing
  for "fan faster" to match in any language; not a Hindi problem.
* **#69e — transliterate the Vosk Hindi lane's Devanagari to Latin before the matcher.** This, not
  Swift, is the only route to the 0.4 s path: Vosk already produces the right words at 0.227x realtime
  and 57 ms to finalise, in the wrong script. Swift is the evidence that a Latin anchor set is the right
  target.

**`Prime` was not measured, deliberately.** It is not a slightly larger sibling — 6.17 GB of fp32 across
two shards, i.e. a whisper-large-v3 fine-tune at 1.55B params, 20x Swift. The download exceeds the
evaluation's 4 GB budget and `ct2-transformers-converter` needs the whole fp32 checkpoint resident
(~6.5 GB) against ~3.2 GB free with the wake-word trainer running. Revisit on a quiet machine only.

**Caveat that limits all of the above:** all 20 Hinglish/English corpus utterances are Piper-synthesised.
The only real audio is the three English `room-*.wav` ESP-mic captures, and that is precisely where Swift
did worst — it returned `Hello.` and `off.` for 20–25 s clips where Vosk found the actual command. Stock
`base` was no better (empty string on the same clip), so it is a Whisper-family weakness on long noisy
captures rather than something the fine-tune introduced — but nothing here proves the candidate works on
the user's own voice. Real-voice Hinglish is still the missing measurement.

### #70 — Put the phone on 5 GHz, and re-baseline everything that moves bytes

Measured on the new phone 2026-09-07: **RSSI -73, link speed 72 Mbps, frequency 2417 MHz** — that is
2.4 GHz, channel 2. Slow transfers, stuttering mirrors and dropped datagrams have all been travelling
over that. A long run of symptoms previously attributed to firmware, encoding and packet loss has a
simpler explanation.

Not a code change — a phone/router setting. It belongs in the backlog because **every throughput
measurement Orbit has ever taken was against this baseline**, so it should be redone afterwards rather
than trusted.

### #71 — ~~Run the link over USB when the cable is plugged in~~ **BUILT 2026-09-07** (developer form; AOA still to do)

Verified on the device: `adb reverse tcp:5290 tcp:5290`, then from the phone
`toybox nc -w 2 127.0.0.1 5290` returns **CONNECTED**. That is the phone reaching the daemon's real
protocol port through the cable, with no network involved.

Faster and far more reliable than 2.4 GHz at -73 dBm, and free whenever the phone is charging — which is
most of the time it sits on a desk. Needs the app to try `127.0.0.1:5290` as a candidate address
alongside the LAN ones, and the laptop to run `adb reverse` when a device appears. The daemon already
probes several addresses and picks the best, so this is a new candidate rather than a new mechanism.

Not USB tethering (this device did not report it available) — a loopback forward, needing no tethering
permission. Two things to think about: whether to prefer USB automatically or only on a weak link, and
what happens on unplug — the existing multi-address failover should cover it but has never been tested
against a transport disappearing mid-stream.

### #72 — Mirror in HEVC instead of H.264

The phone has a hardware HEVC encoder (`c2.exynos.hevc.encoder`, alongside h264 and vp8). HEVC at equal
quality is roughly 40-50% fewer bits, which on a weak link is the difference between a watchable mirror
and a slideshow. Check the laptop's decode side first: it reports `h264 decode=true encode=true
lowpower=true` and HEVC decode is unconfirmed.

### #73 — Companion Device Manager, and the `targetSdk` bump it unblocks

`android.software.companion_device_setup` is present on the new phone. CDM is the sanctioned route to
surviving Doze and background-data limits, granted once at pairing, and it is **the prerequisite for
raising `targetSdk` above 34** — a bump activates Android 15's 6-hour `dataSync` foreground-service cap,
which would kill an always-connected companion after six hours a day.

**Order matters: CDM first, then the bump.** The cap can be tested before committing, without bumping —
see `docs/ADB_SETUP.md` §5.

### #74 — Manifest defects found on the new phone — **two of three were wrong; closed 2026-09-28**

Re-read against the code before changing the manifest, and neither permission is needed:

* **Sending** any file type goes through the share sheet (`ShareActivity`, `ACTION_SEND` with `*/*`),
  which hands Orbit a per-URI read grant — no storage permission of any kind is involved. **Receiving**
  writes to `MediaStore.Downloads`, which needs none from API 29. `READ_MEDIA_IMAGES` exists only for
  `OrbitPhotos`' gallery scan. Declaring `READ_MEDIA_VIDEO`/`AUDIO` would ask for access nothing uses.
* **`BLUETOOTH_SCAN`** is required to *scan*. Nothing in the app scans — the beacon advertises, and call
  routing only connects — so it stays undeclared.
* The clipboard bullet stands and is already documented where it belongs (`OrbitClipboard`, Settings →
  About → Clipboard).

The original entry follows.


Three things that are broken regardless of any permission grant, all needing manifest work:

* `READ_EXTERNAL_STORAGE` has been ignored since Android 13, and `READ_MEDIA_VIDEO`/`READ_MEDIA_AUDIO`
  are not declared — so non-image file transfer cannot work. Photos are fine via `READ_MEDIA_IMAGES`.
* `BLUETOOTH_SCAN` is not declared and has been required since API 31.
* Clipboard reading cannot be fixed by a permission at all: since Android 10 `getPrimaryClip()` returns
  null unless the app has focus, is the default keyboard, or holds accessibility access.
  `OrbitClipboard.kt` needs a different mechanism, and this has very likely been broken on every phone
  since, not just this one.

### #75 — Three defects in shipped code, found by porting it

None of these were introduced by the Matter port; all three were found by reading the existing code
closely enough to reimplement it, which is the argument for the standing "read the thing you are
replacing" rule applying to our own tree.

**a. `effects.h:298` — the flare the comment says it prevents happens anyway.** `fxComet` writes:

```c
leds[i] = ColorFromPalette(pal, (now / 32) + i * 2, qsub8(beat, i * 8), LINEARBLEND);
```

with the comment above it explaining that `qsub8` was chosen over `beat - i * 8` precisely so the far
end of the strip fades instead of flaring. But `i` is `uint16_t`, `qsub8` takes `uint8_t`, and at
`i == 32` the expression `i * 8` is 256 — which narrows to **0**. So pixel 32 gets `qsub8(beat, 0)`,
i.e. full brightness, and the fade tail restarts there. The bug the comment describes, one wrap further
along. Visible on the strip as a bright band about a third of the way down during the comet effect.
Fix is to clamp before narrowing: `qsub8(beat, i > 31 ? 255 : (uint8_t)(i * 8))`. Affects the **shipped
ESP8266/C3 node today**, not just the port. Confirmed by `-Werror=overflow`.

**b. `daemon/src/integration/http.rs:78` claims Orbit Node has no `/win`.** It says the legacy
`/win&A=128` form "would have needed no POST at all, but Orbit Node does not implement it". It does —
`api.h:532` implements `/win` deliberately, routed through `onNotFound` because the daemon sends
`/win&FX=5` rather than `/win?FX=5`, and `A=` is among the handled keys. So the brightness path could be
a GET rather than a POST. The comment is not merely wrong, it is talked itself out of the faster route.

**c. `daemon/src/integration/light.rs:75` claims `/json/eff` times out.** It hardcodes a table of
"well-known WLED effect ids" because `/json/eff` "times out like `/json/info` does on this device".
`/json/eff` is a real route (`api.h:628`) and answers. Those timeouts were WLED's async server under
realtime load, not Orbit Node. The hardcoded table can be replaced by the authoritative list, which is
what the firmware's own comment says it exists for: "never desyncs the lists".

Left unfixed deliberately — (a) is firmware that needs a flash, and (b)/(c) change daemon behaviour
rather than comments. Each is small; none is mine to decide unprompted.

### #76 — Matter and Google Assistant: dropped 2026-09-09

**Decided by the user, after the firmware was built and flashed.** Not a technical failure — the node
commissions correctly and Google accepted its QR payload — but Google Home refuses to hold a Matter
fabric without one of its own hub devices (Nest Mini / Nest Hub / Nest Wifi Pro / Google TV Streamer).
The user will not buy hardware, and rejected the hub-free alternative (a cloud-to-cloud "Works with
Google Home" integration) because it requires a public HTTPS endpoint: *"i dont want any external
https dependencies"*.

**The planning miss worth keeping.** Matter was proposed, estimated in hours, and built without anyone
checking whether Google Home requires a hub. It is documented on Google's own support pages. The
project's standing rule — read the thing you are replacing — was applied thoroughly to FastLED, to the
ESP8266's own API and to esp-matter's internals, and not at all to the *platform requirement* the whole
feature depended on. Verify the gate before building the road to it.

**What survives.** `firmware/orbitmatter/` is a working ESP-IDF port of the node: the WLED-compatible
HTTP API the daemon already uses, a tested render path with the power limiter FastLED used to provide,
the ambient UDP listener, the encoder/button, mDNS and NVS persistence — all with native tests. It
pairs with any Matter controller if one ever appears. Stripping Matter from it would free ~900 KiB of
flash and most of the heap pressure, and is the obvious next step **if** the port is continued at all.

**Not to be re-proposed:** Matter, Google Home, cloud-to-cloud integrations, or anything requiring a
public endpoint or purchased hardware.

## 9. Wanted once, then lost — recovered 2026-09-10

Four features are named in `PROJECT_PLAN.md`'s Tier A list and appear in **neither this backlog nor
`STATUS.md`**. Not decided against, not parked, not built — simply never carried across when the plan
became a backlog. Found by diffing the two documents after the user asked whether any "good to have,
think about it later" items existed. They do, and this is where they should have been all along.

None of these is scheduled. They are here so that "we never decided" stops looking like "we decided
no".

### #77 — Notification categorisation

The plan's note is unusually specific and worth preserving verbatim: **"Train-first: collect + label,
demote only, never hide."** Someone had already thought through the failure mode — a classifier that
hides is a classifier that loses you a message, so the design allows demotion only. The collect-and-
label half would need a corpus, which the notification history already is.

### #78 — Trust profiles + audit log

Orbit has grown several things a trust model would govern — the unlock key, the API token, the
notification exclude list, `OrbitDirect`'s laptop-free path to both ESPs. There is no single place
that says what is trusted and nothing that records what was done in that trust's name.

### #79 — Alarm/wake sync

**A third of this shipped on 2026-09-10** as the sunrise alarm, though it was built as an LED feature
rather than as this. What is missing is the *sync*: the phone's alarm and the room's schedule are two
independent clocks, so moving a wake time means editing it twice, and the sunrise will happily ramp on
a morning the phone's alarm is switched off.

### #80 — Voice memo to laptop transcription

Parked behind the voice halt of 2026-08-31 rather than on its own merits. Note that it is the one
voice feature that needs no wake word and no always-on microphone — it is a deliberate recording,
handed over — so it does not carry the reasons voice was switched off in the first place.

### #81 — Bluetooth reach when the phone's radios are off — parked 2026-09-12

Wanted so the room still answers with the phone's Wi-Fi and mobile data switched off but the user
standing in the room. **Parked by the user the moment the constraint was clear**, to be revisited
when the ESP hardware is redesigned.

**The constraint: the relay node is an ESP8266, which has no Bluetooth at all.** Wi-Fi only, not a
firmware matter, not fixable in software. So the lights and the fan can never be reached over BLE from
the board that switches them.

**The shape that would work, and the reason it is worth writing down.** The *room's* Wi-Fi is still up
in this scenario — only the phone's radios are off. The ESP32-C3 has BLE. So:

```
phone --BLE--> ESP32-C3 --Wi-Fi--> ESP8266 relays
```

The C3 becomes a Bluetooth doorway into the room. That needs a GATT service on the C3 and a BLE client
in the Android app, and it inherits the C3's own constraint: BLE and Wi-Fi share one radio, so the
strip's realtime ambient stream and a live BLE link will contend. Acceptable for a handful of control
commands; not for anything continuous.

Revisit alongside #82 — if the mains side moves to an ESP32 of any kind, it gets BLE of its own and
the bridge is unnecessary.

## 10. #51 — Tailscale, unparked 2026-09-12

Wanted so the Routines shortcuts still fire when away from the house: *"i set any cpmmands and even
if i go off the network, it fires it up"*.

### The shape, and why it splits in two

The ESPs cannot run Tailscale — they are an ESP8266 and an ESP32. So "off-network" always means
something in the room bridges, and the only candidate is the laptop.

**Phase 1 — the room, via a subnet route. Code done.** The laptop advertises `192.168.1.0/24` to the
tailnet; the phone reaches `192.168.1.20` from anywhere. The room shortcuts already send straight to
that address, so *no app change was needed for the writes at all* — `staggered()` never consulted the
network type. The one change was `onWifi()`, which gated the **probe** on `TRANSPORT_WIFI` and so
reported both ESPs offline on mobile data without trying. It now accepts `TRANSPORT_VPN`, and the
display agrees with what the writes were already doing.

**Phase 2 — the laptop-dependent actions.** `laptop.lock` and `clip.send` need the phone's session
with the daemon, and discovery is a UDP broadcast that does not cross a tailnet. The app already
remembers a peer's last address (`KEY_LAST_ADDR`), so the missing piece is a way to *set* the laptop's
tailnet address rather than wait to discover it. That is the real content of #51 as originally written
— *"discovery across mutually-unroutable subnets"*.

> **Re-examined 2026-09-21, and it appears to need no code.** Two things changed under it since this
> was written. The app stopped waiting for a broadcast and now tries the **remembered address first**
> — done for reconnection speed, measured at up to 60 s saved, and it happens to be exactly the
> "connect to a known address" this asked for. And the hub's subnet route went live: `192.168.1.0/24`
> approved, `ip_forward` on and persisted, `ts-forward`/`ts-postrouting` present. So the phone should
> reach `192.168.1.101:5290` from mobile data with no change at all.
>
> **Corrected an hour later, after actually reading the phone's preferences over adb. It would not
> have worked, for two reasons, and the claim above was wrong.**
>
> 1. The remembered address for the laptop was **`127.0.0.1`** — the USB tunnel, persisted as though
>    it were where the laptop lives. Off the LAN it can only fail. **Fixed**; a loopback connection no
>    longer overwrites the stored address, verified in both directions.
> 2. The fast path is gated on a **pinned certificate**, and this phone has never pinned one — there
>    is no `pinned_fingerprint_*` key at all, because TOFU records a fingerprint without committing it
>    and only the Trust screen calls `pin()`. So `lastKnownPeer()` returns null and the phone waits
>    for a broadcast every time. **Not fixed in code on purpose** — auto-pinning would trust a
>    certificate nobody compared. It needs one tap in **More → Trust**.
>
> Both in `GOTCHAS.md`. Until the second is done, the home card will also keep reading "No laptop
> paired" while the link is plainly up.
>
> **Then the test, which is one minute:** turn Wi-Fi off, leave Tailscale on, see whether the app
> still says `linked` and media still shows. If the phone reached the laptop, the laptop logs the
> connection as coming from `192.168.1.10`, because the hub masquerades.
>
> The remote story closes either way: the ESP at `192.168.1.20` is inside the routed subnet, so
> Wake-on-LAN works from outside, and the WAKE/SLEEP button drives it.

### The constraint to state plainly

**The laptop must be awake.** It is the subnet router; asleep, it routes nothing and the room is
unreachable from outside however the app is configured. Nothing in this design can change that,
because the thing that would have to stay awake is the ESP, and it has no VPN.

### Setup, which is the user's to run

```bash
sudo dnf install -y tailscale
sudo systemctl enable --now tailscaled

# Subnet routing needs forwarding on. tailscale up warns about this and then works badly without it.
printf 'net.ipv4.ip_forward = 1\nnet.ipv6.conf.all.forwarding = 1\n' \
  | sudo tee /etc/sysctl.d/99-tailscale.conf
sudo sysctl -p /etc/sysctl.d/99-tailscale.conf

sudo tailscale up --advertise-routes=192.168.1.0/24
```

Then **approve the route** at login.tailscale.com → Machines → this laptop → Edit route settings →
tick `192.168.1.0/24`. An advertised route does nothing until it is approved, and the failure looks
exactly like a routing problem.

On the phone: install Tailscale, sign in with the same identity, and make sure subnet routes are
being used.

### Worth knowing before committing to it

Tailscale's *data* path is WireGuard, peer to peer — but the coordination server is theirs, in the
cloud, and identity comes from a third-party login. That is a different trade from the one made when
the Google cloud-to-cloud route was refused for needing a public endpoint, and it is worth being
deliberate about rather than sliding into. Headscale is the self-hosted control plane if that trade
is unwanted, at the cost of hosting it somewhere always-on.

### #75a — fixed 2026-09-19, **flashed 2026-09-25** with the clean ORBITNODE build over USB

The `qsub8` narrowing bug is corrected in `effects.h`, clamping before the cast:

```c
qsub8(beat, i > 31 ? 255 : (uint8_t)(i * 8))
```

Two corrections to the original entry, both found while fixing it:

* **The function is `fxBpm`, not `fxComet`.** Same line, different effect. Anyone searching for
  `fxComet` to verify the fix would not find it.
* **It is three bright bands, not one.** `i * 8` wraps every 32 pixels, so the flare repeats at
  pixels 32, 64 and 96 — on a 99-LED strip that is three of them, not "about a third of the way
  down". Verified by evaluating the expression at each pixel: with `beat = 200`, the old code gives
  brightness 200, 200 and 184 at those pixels where it should give 0.

Built clean at 1,281,586 bytes (97% of the slot) together with the `MIC_MAX_READS_PER_LOOP` fix.
**Both flashed over USB on 2026-09-19** after three OTA attempts failed — one cable, eleven seconds,
hash verified.

The microphone half is **measured on the device**: a 20-second capture went from 18.6 s delivered
(6.9% short) to **19.65 s (1.8% short)**, with the remaining fraction being stream start-up rather
than lost audio — the node now sends 654 datagrams in 20 s, which is 20.9 s of timeline, i.e. it is
keeping up. `dropped_samples` stayed 0 throughout.

**Caveat on that measurement, and it matters:** the flash was done with the C3 on the bench, **not
connected to the microphone board or the strip**. The I2S peripheral clocks and fills DMA at 16 kHz
whether or not anything is on the data line, so the *timing* result is real — it measures how fast
the firmware drains the peripheral, which is exactly what the constant changed. What it does **not**
show is that speech arrives intact; `level` read 52, which is what an unconnected data line looks
like. Re-measure once the board is reconnected: the number to watch is still delivered-seconds
against wall-clock, and it should stay near 19.6/20 with a live microphone rather than regressing.

The `fxBpm` half cannot be measured from here either; it needs eyes on the strip during the BPM
effect. The arithmetic was verified before the flash (brightness 200 -> 0 at pixels 32, 64 and 96)
and the image hash was verified during it.

(b) and (c) remain untouched — they change daemon behaviour rather than fixing a defect, and are
still the user's call.

## 11. `orbitd` on the hub — done 2026-09-20, **reverted 2026-09-21**

> **It took the phone's session and kept it.** Stopped and disabled the same day, after the user
> reported the laptop link dead. The build is still on the hub; re-enabling is one `systemctl --user
> enable --now`. **Do not, until the failover below has been tested with a phone in hand.**
>
> Three fixes have since landed that make a second instance survivable — honest `device_type`, a
> laptop-preferred `awaitAnnouncement`, and a primary peer slot the hub cannot take (see CHANGELOG
> 2026-09-21). None of them has been tested against two live daemons, which is exactly the test that
> matters and needs the user present. Until then this stays off.

### The original entry

## 11a. `orbitd` on the hub — built 2026-09-20

Chosen over the alternatives because the hub is the only machine in the house that is awake at 3am
and is already the room's microphone. Built natively on the hub (2m 00s, 109 crates) rather than
cross-compiled; `HUB.md` has the unit, the linger requirement and why a headless host is a supported
shape rather than a broken one.

Two things fell out of running the daemon on a second machine for the first time:

* **A capability probe that had never been true off the laptop.** `probe_ambient()` set
  `wled_reachable` below three early returns, so on any host without HyperHDR it was never probed at
  all. Fixed; both daemons now report `wled-direct=true`, and the laptop was quietly affected too.
  Recorded in `GOTCHAS.md`.
* **A test that only passed on a machine that had never copied anything.**
  `ClipboardPlugin::new()` loads the real `clipboard-history.json`, so
  `an_echo_enriches_the_entry_and_never_touches_the_clipboard` asserted `len() == 1` and saw 91.
  Pre-existing, unrelated to this work, found because this was the first full `cargo test` in a
  while. Given a `with_history` seam.

### Still open

`suspend.rs` logs *"the strip now follows the laptop into sleep"* on a host that is not a laptop and
does not sleep. Inert — the inhibitor is refused — but the message is a promise the hub should not
make. Left alone rather than branched on hostname.

## 12. "Hey Orbit" — partly addressed 2026-09-20, the real fix is blocked on recordings

`hey_orbit.onnx` recalled ~65% where `hey_jarvis` recalls 0.94-0.99, which is why the service still
runs `hey_jarvis`. The corpus was 10,000 positives, every one of them synthetic and every one of them
American-accented `libritts_r`.

**Done:** 1,200 train and 120 test positives added from piper `hi_IN-rohan-medium`,
`hi_IN-priyamvada-medium` and `en_GB-alba-medium` at varied rate and breathiness — 10.7% of the
positive corpus — and the model retrained on it. `HINDI.md` had already identified this as worth one
loop.

**Measured, and it says two things.** `score-wake.py`, threshold 0.6, held-out positives split by
slice:

| | base (libritts) | accent | fp/hour |
|---|---|---|---|
| before | 0.236 | **0.000** | 0.18 |
| after | 0.206 | **0.208** | 0.18 |

The old model was not *poor* at Indian-accented "hey orbit" — it was **deaf to it**, scoring zero at
every threshold from 0.4 up. That blind spot is gone, at no cost in false accepts, and it would
never have shown up in an aggregate recall number because the accented examples were not in the test
set either.

**And it did not fix the underlying weakness.** Overall recall is ~0.21 either way, and base recall
slipped 0.236 -> 0.206 — accent coverage paid for out of a 32-unit network's fixed capacity. A model
at 0.21 is not deployable, which is why the service still runs `hey_jarvis`.

Note `hey_jarvis` scores 0.003 on this test set, and that is correct rather than damning: the
positives are "hey orbit". The two cannot be compared until there are recordings of both phrases.

**Not done, and it is the part that matters.** No recording of the person who will actually say it
has ever been in the training set. Synthetic accent variation moves the corpus; it does not supply
this voice, this microphone or this room.

### The staged commands had never actually run — fixed 2026-09-24

They were written, reviewed and recorded as ready, but four separate things would have stopped a
session, three of them only *after* `orbit-wake` had been stood down:

* **`live_filter()` could never succeed.** systemd quotes any `Environment=` value containing a shell
  metacharacter, and the filter contains a pipe (`pan=mono|c0=c0`). `str.split` therefore handed back
  a token beginning with `"`, `startswith("ORBIT_FILTER=")` never matched, and the script exited with
  *"refusing to guess"*. It has been broken since the day the filter gained that pipe. Now
  `shlex.split`.
* **`audioop` was removed in Python 3.13**, which is what the hub runs. The import raised, so the
  failure would have looked like the recorder killing voice rather than never having started.
  Replaced with numpy.
* **The `peak < 1200` reject threshold was calibrated against a capture gain that no longer exists.**
  At the gain set on 2026-09-24 a real spoken command peaks around 1100–1600, so most of a session
  would have been thrown away as silence. Now measured off the warm-up second: `max(8 x room rms, 500)`,
  and printed at the start so it can be seen rather than guessed at.
* **A rejected take consumed one of the fifty.** The `continue` advanced a `for` loop over `TAKES`
  while printing *"say it again"* — a retry that never happened. Now loops until `kept == TAKES`, with
  a cap so an unplugged microphone cannot spin forever, and reports what it actually collected.

The lesson is the same one this file keeps recording: *staged and ready* is a claim about intent, not
about the code. None of these needed hardware or a voice to find — one smoke test with `TAKES=1` found
all four.

Two commands are staged and ready:

| | |
|---|---|
| `orbit-record-wake [n]` | prompts n times on the hub's own microphone, through the identical ffmpeg chain read live out of the `orbit-wake` unit. Rejects takes that are silent or clipped rather than counting them. Stands `orbit-wake` down (`hw:0,0` is exclusive) and puts it back even on interrupt. |
| `orbit-train-wake` | pulls them, folds them in, retrains, prints the deploy line |

The fold is idempotent: `fold-and-train.py` rebuilds the positive features from
`features/base_*.npy` — the pristine synthetic set — plus each slice, so running it twice does not
double a slice. Real samples get `REAL_ROUNDS=30` augmentation rounds because there will be tens of
them rather than thousands, and each round is a different room impulse response and a different
background rather than a copy.

`score-wake.py` compares any candidate against the pre-accent model and against `hey_jarvis` on the
same held-out features, reporting recall **and** false accepts per hour — either number alone is
trivially won by a model that always or never fires.

### Measured 2026-09-24: the corpus is the constraint, not the phrase

47 real recordings of the user's voice were collected and folded in. Held-out recall moved **0.210 ->
0.215** — nothing. Two things that measurement got wrong, and both matter:

**Held-out recall was understating the model by a factor of three.** It scores windowed features,
most of which do not contain the wake word. Streamed the way `orbit-wake` actually runs, the same
model wakes on **66%** of the real recordings. Any future judgement about a wake model has to be made
by streaming real audio; the recall column alone sent this in the wrong direction for an afternoon.

**The misses are not bad recordings.** Correlation of score against SNR **+0.20**, peak **+0.13**,
speech span **-0.15** — statistically nothing, and the woke/missed groups are indistinguishable:

| | n | peak | SNR dB | span s |
|---|---|---|---|---|
| woke (>= 0.6) | 31 | 689 | 16.7 | 0.56 |
| missed | 16 | 653 | 16.2 | 0.56 |

So recording more of the same will not help, and the user should not be asked to.

**What did help, and what it cost.** Raising capacity and relaxing the false-positive target:

| | recall on real audio | fp/hour |
|---|---|---|
| 32 units, fp target 0.2 | 66% | 0.18 |
| 64 units, fp target 0.6 | **77%** | **1.06** |
| `hey_jarvis`, deployed and working | reliable | 0.71 |

Both knobs were binding, and the second model is better at hearing its user and worse at ignoring
everything else. 1.06/hour is the room waking itself unprompted about once an hour. Neither is
deployable, and the trade between them is what a corpus this size buys.

**The actual number.** openWakeWord's own training notebook: *"The models released with openWakeWord
are often trained on >100,000 positive examples, and over 30,000 hours of negative data."* Ours had
**12,340** positives — and the synthetic generation had stopped early at **707** of the 2,000 clips it
was configured for, which nothing had noticed. `hey_jarvis` is one of those released models. The
comparison was never fair.

**Next, and it needs a GPU rather than the user.** `tools/train_hey_orbit_colab.ipynb` runs the same
pipeline on a Colab T4 at 30,000 clips, 3 augmentation rounds and 50,000 steps — upstream's scale.
The 47 recordings go in before augmentation, copied 20x, so each copy becomes a different room rather
than a duplicate. Cell 9 refuses to call it a success on recall alone: it measures false accepts on
the same 11.3 h negative set and prints a verdict against `hey_jarvis`'s 0.71/hour.

Bar for deploying: **recall >= 90% on streamed real audio, fp/hour <= 0.75.** Below that, "Hey Jarvis"
stays — a wake word that has to be repeated is worse than one with the wrong name.

### Overnight 2026-09-24/25: scale was the constraint, and it is half the answer

Corpus tripled from 10,150 to 30,799 clips (30,000 synthetic + the 47 real recordings at 5.6%,
proportional rather than a fixed count). Measured by streaming the real recordings the way
`orbit-wake` runs, which is the only faithful test:

| | recall | fp/hour | median score |
|---|---|---|---|
| 32 units, 10k corpus | 0.66 | 0.18 | 0.741 |
| 64 units, 10k corpus | 0.77 | 1.06 | 0.915 |
| **128 units, 30k corpus** | **0.894** | 2.57 | **0.996** |
| `hey_jarvis`, deployed | reliable | 0.71 | — |

**Scale worked.** Recall 0.77 -> 0.894 and the median score to 0.996. The full threshold curve for the
30k model, which matters more than any single number:

```
threshold   recall   fp/hour
  0.90        87%     0.97
  0.95        83%     0.71     <- hey_jarvis's own false-accept rate
  0.99        68%     0.27
```

So at a false-accept rate equal to the model already in daily use, this one gets **83%**.

**More negative weight is not the other half.** `max_negative_weight` 1500 -> 3000 (with the fp target
0.6 -> 0.2) gave 0.596 recall at 0.88 fp/hour — and comparing curves rather than single points, that
model is **worse at every matched false-accept rate**, by about 10 points of recall. Two variables
were changed at once, so which one did the damage is unknown; that was a bad experiment and the run
is uninterpretable beyond "this direction is wrong".

**The 83% is not yet trustworthy.** All 47 recordings are in the training set, copied 37x. The only
genuinely held-out audio is the 3 takes quarantined before the fold, and those were quarantined *for
being bad* (SNR 11.1/9.4/0.9 dB, speech spans 0.32/0.24/0.16 s), so their 1-of-3 result is not a
generalisation measurement. **What is needed is 20 fresh takes as a clean test set** — about two
minutes of the user's time, and far cheaper than another training run.

**Also capping recall:** 5 of the 47 takes score under 0.5 no matter the threshold or weighting.

### It was step count, not corpus size — and far-field recall went 59% -> 82%

The 60k corpus at 50,000 steps was worse than the 30k corpus at the same count. The obvious reading —
"more data does not help" — was wrong. `batch_n_per_class` is fixed at 50 positives / 50 adversarial
negatives / 1024 ACAV per batch **regardless of corpus size**, so the balance never moved; what moved
is that twice the data at the same step count is half the passes per example. Doubling the steps
recovers it and then some.

Held-out (17 takes, never trained on), identical synthetic degradations for each model:

| | dry | at desk | across the room | fp/hour |
|---|---|---|---|---|
| 30k, 50k steps @0.60 | 82% | 71% | 59% | 2.57 |
| 60k, 50k steps @0.30 | 71% | 65% | 47% | 2.48 |
| **60k, 100k steps @0.95** | **88%** | **82%** | **82%** | **1.59** |

The last row is better on *both* axes than anything before it — more recall at every distance and
fewer false wakes. The median score across the room tells the story best:

```
30k               far median 0.855   (undecided; sitting on the threshold)
60k, 100k steps   far median 0.994   (as certain at distance as up close)
```

**That is the reported symptom largely addressed.** "Only works when I say it right into the mic" was
a model whose far-field median was 0.855 against a threshold of 0.95; it is now 0.994.

Not deployed: the bar is recall >= 90% at <= 0.75 fp/hour and the closest point is threshold 0.98,
giving 76% recall at 0.88. `hey_jarvis` stays until something clears it.

**Two lessons worth more than the model.** Step count must scale with corpus size, and nothing in
openWakeWord's config couples them — `steps` is an absolute number and doubling the data silently
halves the training each example gets. And the first explanation for the regression (positive/negative
ratio) was disproved by one grep; it would have sent the next run in entirely the wrong direction.

### Doubling the corpus a second time made it worse — measured 2026-09-25

10,150 -> 30,799 clips took recall from 0.77 to 0.894 and that was read as "corpus size is the
constraint". It does not extrapolate. 30,799 -> 62,914, with the real takes raised from 6% to 8% of
the corpus, on the **17 held-out takes that were never trained on**, with identical synthetic
degradations applied to both models:

| | dry | at desk | across the room | fp/hour |
|---|---|---|---|---|
| **30k @ 0.60** | **82%** | **71%** | **59%** | 2.57 |
| 60k @ 0.30 | 71% | 65% | 47% | 2.48 |

Matched on false accepts, the smaller corpus wins by about 11 points everywhere, and the gap in
median score is starker still — 0.995 against 0.558 on dry audio. The 60k model is not merely less
sensitive, it is less certain about everything.

**The shape of the regression narrows the cause.** Recall fell *and* false accepts fell, together —
not the trade a capacity limit produces. The first explanation written here was that doubling the
corpus also doubled the adversarial negatives and shifted the balance. **That was wrong**, and
checking it took one grep: `batch_n_per_class` is fixed at 50 positives, 50 adversarial negatives and
1024 ACAV samples per batch, *regardless of corpus size*. The ratio never moved.

What did move is how often each example is seen. `steps` stayed at 50,000 while the data doubled, so
every clip got half the passes. The 60k model is **undertrained**, not mis-balanced — which predicts
that the same corpus at 100,000 steps should recover, and that is the next run.

The 30k model is canonical meanwhile, with the 60k one kept in `models/v60k/` for comparison.

### Preserving an ONNX model means preserving a directory, not renaming two files

The comparison above was run twice because the first attempt was meaningless. These exports keep nine
tensors in a sibling `hey_orbit.onnx.data`, and **the path is recorded inside the graph**. So:

* renaming only `hey_orbit.onnx` leaves a graph with no weights (this destroyed a model on 2026-09-25
  and is recorded above);
* renaming *both*, to `hey_orbit.onnx.30k-best` and `hey_orbit.onnx.data.30k-best`, is equally
  broken in a quieter way — the renamed graph still points at `hey_orbit.onnx.data`, so it silently
  loads whatever currently owns that filename. The "comparison" of two models was one model twice,
  and it looked plausible enough to write up.

The only safe form is a **directory per version, with the canonical filenames inside it**:
`models/v30k/hey_orbit.onnx` + `models/v30k/hey_orbit.onnx.data`. Distinct md5s of the `.data` files
are the check that they are genuinely different.

### Why it only works close to the microphone — measured 2026-09-25

The complaint was "it only works when I say it right into the mic". That is now characterised rather
than guessed at. The 17 held-out takes were degraded synthetically and rescored through the deployed
30k model — reverb from the 270 MIT impulse responses, attenuation, and room noise mixed at a set
SNR:

| condition | recall @0.6 | median score |
|---|---|---|
| dry, as recorded | 82% | 0.995 |
| mild room, 20 dB SNR | 76% | 0.992 |
| desk at distance, 12 dB SNR | 71% | 0.986 |
| **across the room, 6 dB SNR** | **59%** | **0.751** |

Tested separately, reverb alone costs 11 points (82% -> 71%) and attenuation alone costs 11
(82% -> 71% at -18 dB). **Together with noise they cost 23.** The median score is the more telling
number: it holds at 0.99 until the far-field case, where it falls to 0.751 — onto the threshold
itself. Up close the model is emphatic; across the room it is merely undecided, and a threshold that
works for one cannot work for the other.

The user's real experience is worse than 59%, so this simulation is optimistic — a real room adds
microphone directionality and speaking angle, which convolution with an impulse response does not
reproduce. The direction is nonetheless confirmed, and it justifies both levers now in flight:

* **More far-field representation of this voice.** The real takes are folded in at 8% of a 60,000
  clip corpus with 2 augmentation rounds, giving roughly 200 room-and-background variants per take
  against 74 before. RIR augmentation is precisely the tool for synthesising distance from close-mic
  audio, and it is the only one available without new recordings.
* **New recordings from where the wake word is actually said.** `orbit-record-wake` now names a
  position per take rather than printing "vary it" once; the corpus that produced this model had a
  1.8x peak spread and a tightly clustered 15.6 dB SNR, i.e. one distance, repeated 64 times.

A third lever worth testing if those fall short: **a low threshold plus a custom verifier model**.
At 6 dB SNR the median is 0.751, so a threshold near 0.3 would recover most of the lost recall; what
stops that is false accepts, and openWakeWord's verifier models exist exactly to reject activations
that are not the enrolled speaker. Blocked on one thing — the verifier needs ~10 s of the user's
speech *without* the wake phrase, which nothing has yet recorded.

### Costs, measured, so the next decision is informed

| stage | laptop (8 cores) | Colab free T4 (2 vCPU) |
|---|---|---|
| generate 19,000 clips | 78 min | ~15 min |
| augment 30,799 clips x2 | **62 min** | >6 h, never finished |
| train 50,000 steps | 45 min | — |

Colab is 5.6x faster at the one GPU-bound stage and four times slower at the CPU-bound one that
dominates. Its free tier then reclaimed the runtime mid-augmentation and deleted `/content` entirely,
and refused further GPU allocation. **Local is the right place for this**, which is the opposite of
the assumption the Colab notebook was written under.

Getting from 83% to 90% means ~100,000 positives (upstream's figure). Locally that is roughly
5 h generation + 3 h augmentation + 1 h training. Scripted and resumable, but a full day of the
machine — not started without the user asking.

### Two mistakes worth not repeating

* **These ONNX exports keep 9 tensors in a sibling `.onnx.data` file.** Preserving a model by renaming
  only the 13 KB `.onnx` keeps a graph with no weights. Doing that destroyed the first 0.894 model:
  the next run rewrote `.onnx.data`, and the "preserved" copy then scored 60% — identical to the
  model that had replaced it, which is precisely why it went unnoticed until measured. Always move
  both files.
* **Held-out recall understated the model threefold** (0.21 against a true 66%) because it scores
  windowed features, most of which contain no wake word. Every judgement here must come from
  streaming real audio.

## 13. Remote unlock, done properly — asked and **built** 2026-09-21

The user's problem, in their words: *"if i wake the pc, it does get up, but it doesn't ask for unlock
prompt unless we press any key on keyboard… this doesn't work on remote as in remote, we can't use
trackpad if the system is locked."*

That is a real dead end and not a configuration mistake. The unlock prompt appears when the greeter
starts its PAM conversation; the greeter starts it on input; remote input needs the trackpad plugin;
the trackpad plugin needs an unlocked session. Waking the machine from the phone therefore gets you a
machine you cannot get into.

**The shortcut that looks like the answer is a security hole.** `SetActive(false)` unlocks outright —
measured, see `GOTCHAS.md`. It was briefly shipped and has been removed.

### Built, and not the way this entry first proposed

This entry originally specified a challenge/response: the daemon verifying a signature itself before
touching the screensaver. **The user proposed something better** — *"can we not have basic input
method like escape or space active even when locked?"* — and it is better because it needs no new
authentication path at all. `orbit-greeter-wake` presses Escape and Space on a `/dev/uinput` device
below the compositor, which starts the ordinary PAM conversation; the unlock then happens exactly as
it always did. Nothing new verifies anything, so nothing new can get verification wrong.

Measured: `LockedHint=yes` → one run → `1 prompts raised`, **still locked** → fingerprint given →
`1 signatures returned`, `LockedHint=no`. See CHANGELOG 2026-09-21 (evening).

Install with `daemon/dist/install.sh helpers`. Setuid-root, no arguments, two keycodes.

### The design this replaced, kept because the reasoning still applies elsewhere

The daemon already has every piece; what it lacks is the order.

1. Phone asks to unlock.
2. Daemon generates a 32-byte nonce and sends it as a challenge — the *same* challenge form
   `orbit-unlock-helper` uses.
3. Phone raises `BiometricPrompt`, signs `domain ‖ nonce` with the hardware-backed, non-exportable,
   fingerprint-gated P-256 key.
4. **Daemon verifies the signature against `/etc/orbit/unlock.pub`** — root-owned, and the daemon
   cannot rewrite it — reusing `auth/unlock.rs`, which already has 9 tests covering replay,
   wrong-key, tampered-signature, expired and wrong-curve.
5. Only then `SetActive(false)`.

The security property is then identical to the PAM path: a fresh fingerprint, on enrolled hardware,
verified against a key the daemon cannot forge. The difference is only that the daemon initiates
rather than PAM — which is precisely what makes it work with no keyboard.

Rate limiting comes along for free if it goes through the unlock plugin (3 prompts per 60 s, backoff
after 5 unanswered).

**Do not implement step 5 before step 4.** That sentence is the whole entry.

## 14. Stealth mode — asked and **built** 2026-09-21

*"when i remotely access my computer and see its screen … i can press a button to hide the screen
content in my monitor, but visible on phone clearly."* The laptop sits lid-closed under a table
driving a Samsung LF24T35 over HDMI.

**The mechanism works and was measured.** DDC/CI power control, VCP `D6`:

| | |
|---|---|
| Off | `ddcutil --bus 3 setvcp D6 04` |
| On | `ddcutil --bus 3 setvcp D6 01` |

The panel goes dark while `card1-HDMI-A-1` stays `connected`/`enabled`, Mutter keeps both monitors,
and the framebuffer is untouched — so a screencast to the phone is completely unaffected. This is
strictly better than disabling the output, which would reconfigure the desktop and kill the capture.

**The trap, hit once already: address the bus, never the display.** `ddcutil --display 1 setvcp D6 04`
turns it off, and then `--display 1` cannot turn it back on — with the panel off the monitor stops
answering EDID enumeration, so `ddcutil` reports `Display not found`. `--bus 3` still works, because
it skips enumeration. **Turning the monitor off with `--display` is a one-way trip**, recoverable only
by the monitor's physical power button.

The monitor also exposes `10` (Brightness, currently 13/100) and `60` (Input Source). Input-source
switching is a second route worth trying if `D6` ever proves unreliable on this panel — it would hand
the screen to another input rather than blanking it.

Left unbuilt: which surface triggers it. It should almost certainly be tied to the mirror session —
stealth on while the phone is watching, and **restored automatically when the mirror stops**, because
a monitor left dark by a crashed daemon is indistinguishable from a dead monitor.

## 15. Stealth's mute is undone by the phone's volume keys — **fixed 2026-09-22**

Reported immediately after stealth shipped: *"when i hide it, the audio gets mute, but if i press
volume key on phone, it control laptop audio and it gets unmute."*

**Neither half is wrong, which is why this was not anticipated.** `deskmedia` says so itself:

> `volume` command unmutes on the way past — the same choice `set_master_volume` already makes
>
> Separate from mute/unmute, which unmutes as a side effect because setting a level implies you want
> to hear it

That is correct in every context that existed before stealth did: somebody reaching for the volume
keys wants sound. Inside stealth it is exactly backwards — the one thing the user has just asked for
is for the room to stay quiet — and the failure is silent, because the phone shows the volume going
up and gives no hint that a laptop in another room has started playing out loud.

### Fixed by the smallest of the three shapes

`set_master_volume` no longer clears the mute **while stealth is on**. The level still lands, so it is
there when the room is un-hidden; only the unmute is skipped, and a line says so in the journal.

The second shape — pointing the volume keys at the `audio-out` stream instead — is still the better
answer and is now *possible*, since §16 gave the phone its own view of whether it is playing. Left
undone because the simple fix removes the harm and the better one can be judged with the feature in
use.

### The shapes, as first written

* **Suppress the unmute while stealth is on.** Smallest change, and it makes the volume keys feel
  broken in a way nothing explains — the level moves and nothing is audible, which is a lie the phone
  is telling.
* **Make the volume keys drive the `audio-out` stream instead while stealth is on.** The keys keep
  working and control the thing the user is actually listening to. Better, and it needs the phone to
  know stealth is on, which it currently does not — `stealth` is fire-and-forget with no state
  pushed back.
* **Refuse to leave stealth by the side door.** Unmuting via the volume keys could end stealth
  entirely, screen included. Honest, and probably surprising.

The second is the one to cost first.

## 16. Audio rerouting, reachable from the phone — **built 2026-09-22**

Asked directly: *"though it should have an option for rerouting the audio. why not built? or given
option?"*

**Because I decided it rather than offering it.** The reasoning is in CHANGELOG 2026-09-21 (late):
separate switches, because "silence is always wanted, whereas pushing audio to a phone costs its
battery and its data and should be asked for". That argument is fine for the default and is not an
argument for there being no option — and the two are one tap apart in a place the user would never
look, since `orbitctl audio-out on` is a laptop-side CLI verb and the person using stealth is by
definition not at the laptop.

The gap this leaves is the obvious one: stealth mutes the speakers and then the sound has nowhere to
go, so the user loses the audio entirely unless they already knew a separate command existed.

Shape, when it is built: HIDE on the mirror chrome and the stealth op both take the audio with them —
either as a second tap, or as one action with the route chosen once in settings. It should also make
§15 easier, because the phone would then know stealth is on.

### §16 addendum — the actual blocker, found 2026-09-21 while scoping it

Confirmed as wanted: *"yes audio rerouting is needed to be another option."* A separate control, not
bundled into stealth.

**The phone cannot currently ask for it, and that is the whole of the work.** `plugin/deskaudio.rs`
is laptop-initiated by design — `start()` sends `op: start` *to* the phone and the phone dials the
bulk plane back. Its inbound `handle()` accepts exactly three ops, all of them reports:

| inbound | meaning |
|---|---|
| `progress` | frames played/dropped/delay, every 10 s |
| `playing` | the far end really is playing |
| `stopped` | the phone gave up — audio focus lost, link dropped, user tapped its notification |

There is no "please start". So every existing route in — the `AudioOutStart` D-Bus method and
`orbitctl audio-out on` — is laptop-side, which is exactly the wrong side for a feature whose user is
by definition not at the laptop.

**What it needs, in order:**

1. An inbound op in `deskaudio.rs`'s `handle()` that calls `self.start()`. **Do not name it `start`
   or `stop`** — those are the *outbound* names this plugin already sends to the phone, and reusing
   them on the inbound path would make a packet's meaning depend on its direction. `request` and
   `release` are free.
2. A sender in `OrbitDeskAudio.kt`.
3. The control itself, and there are two places it belongs rather than one:
   * **The Home volume row**, beside the existing mute button and "Laptop volume" slider — that row
     is already where the laptop's sound is managed, so a headphone toggle needs no explaining.
   * **The mirror chrome**, next to `HIDE` — the one context where hiding the screen and moving the
     sound are a single intention.

Doing (1) also unblocks §15: once the phone can start and stop the stream itself, it knows whether it
is listening, and the volume keys have something correct to drive while stealth is on.

## 16. Laptop Do Not Disturb from the phone — asked and **built** 2026-09-28, not yet installed

*"the dnd mode activation, especially of laptop controlled from phone. this lets me to control from my
phone that if i wanna hide notifications showing on my laptop."* `daemon/src/plugin/dnd.rs` reads and
writes GNOME's own switch (`show-banners`, inverted), pushes on every change via `gsettings monitor`,
and takes absolute `set` requests only. The phone's row is at the bottom of Home's laptop card
(`LaptopQuietRow`). Built and unit-tested (daemon 744/744); **needs the daemon installed and the APK on
the phone** before it can be seen working. The extension's tile needs nothing — it reads the same key.

## 17. The mirror screen: joystick fixed, floating trackpad and keyboard — built 2026-09-28, not yet installed

*"the joystick control is kind of glitchy as only works well when clicked on outer circle, sliding from
inner circle just presses the button. also … it needs to have floating trackpad and or keyboard."*

* **Joystick:** a touch starting on the knob cycled the mode and never grabbed the stick. It is now
  undecided until it moves past touch slop (a drag) or lifts in place (the mode tap). `MirrorStick.kt`.
* **Floating trackpad:** a real `TrackpadPad` in a draggable plate, its own joystick stood aside.
* **Floating keyboard:** type a line and send it, stays open between lines; Esc, Tab, Backspace and the
  arrows beneath. The window resizes to the phone's keyboard so the whole picture stays visible.
* Both open from a small column above the stick, which fades with the rest of the chrome.

Needs the phone to verify; nothing in it could be exercised without a stream.

### 17a. The laptop screen sometimes takes over a minute to start — **fixed 2026-09-30, same day**

**Cause, from the user:** *"that delay happened because youtube was on full screen, i changed the screen
then only it took over."* Mirroring used `RecordMonitor`, which delivers nothing while a fullscreen window
is scanned out directly — already measured on 2026-08-25 and the reason the strip records an area.
Mirror-out now records the monitor's area too (`stream/mod.rs`), with the pointer still bound to the
connector. Verified with YouTube fullscreen on HDMI-1: first frame in ~2 s, ~1.1 Mbps sustained. The
"suspect" paragraph below was wrong about the mechanism and is kept only as the record of the symptom.


Measured on the first real run of the new mirror screen: the bulk plane opened at 08:37:24 and the
phone's decoder got its first SPS at **08:38:46** — 82 s of "Waiting for the first frame". The laptop's
encoder had used no CPU in that time, so Mutter's screencast node was delivering nothing; then it
streamed normally (130 frames). An immediate retry started in 2 s. The same shape is in the journal on
2026-09-26 17:41 (several `mirror-out … frames=0`), so it predates the floating panels. The strip's own
capture of the same monitor was running throughout. Suspect: Mutter only sends a frame on damage, and
the first one is not forced — worth checking whether the pipeline should request a keyframe or whether
the screencast should be started with `cursor-mode` or a forced first frame.

