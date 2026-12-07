# Orbit — gap analysis, 2026-08-23

Written at your request, before touching any code. Everything below is grounded in the actual files —
`docs/PROJECT_PLAN.md` for what was decided, `docs/TASKS.md`/`docs/WORK_IN_PROGRESS.md`/`docs/GOTCHAS.md` for
prior status notes (some stale, called out where wrong), and a fresh read of the Android, daemon, GNOME
extension, browser extension and firmware source. Where a doc's claim disagreed with the code, the code
won and the doc is flagged as stale.

This replaces whatever was previously in this file (the ordered task list from 2026-08-22/23 — items 1–3 of
it are done, item 4 is not; that work continues after this report, not instead of it).

---

## 1. The plan, briefly, and what changed on the way

The original plan (`PROJECT_PLAN.md`, 2026-08-13) rests on four foundations — transport (Wi-Fi/USB
two-plane split), a capability system (graceful degradation on this specific hardware), a performance
matrix (measure everything, never estimate), and profiles/automation/component-library. All four exist and
work. Six real decisions were reversed or corrected on the way, none silently:

- **KDE Connect wire compatibility, dropped.** Orbit has its own protocol on port 5290 instead. Right
  call, in hindsight — it removed the GSConnect port conflict entirely.
- **`pipewire-rs` git dependency, dropped.** GStreamer covers everything needed; the daemon builds with
  zero git pins.
- **WLED-via-HyperHDR's stated reason was wrong; the conclusion held anyway.** The API doesn't starve
  under streaming (measured later: 12/12 reads and 3/3 writes all answered) — it's override precedence,
  not starvation. HyperHDR is still the right integration point, for the corrected reason.
- **Per-tab MPRIS players, assumed possible, measured false.** Firefox publishes one MPRIS name per
  *process*, not per tab. Fixed by building the browser extension the plan already scoped for this, rather
  than by abandoning the feature.
- **`com.rohit.roomcontrol` merge, upgraded from "open question" to "definite yes."** Not yet done — see
  §5.
- **Direct-to-ESP room control killed, then partly regretted.** Routing every actuation through the daemon
  closed a real safety hole (a second HTTP client defeats the relay stagger's brownout guard) but made the
  laptop a single point of failure for two devices that don't need it. This tension is open — see §6.4.

None of this is drift in the bad sense — each reversal is measured and recorded. The drift worth worrying
about is different: **the daemon and protocol layer are far ahead of the phone UI.** Nearly every Tier-A
plugin in the feature register has a working daemon-side implementation with tests; a large fraction of
them have no phone-side screen at all (by design in some cases, by omission in others — distinguished
below).

---

## 2. Where the project stands, phase by phase

| Phase | Plan's own label | Actual state, verified now |
|---|---|---|
| 0 — De-risk | Complete | Confirmed complete, unchanged. |
| 1 — Spine (protocol, capability system, transport) | Complete | Confirmed complete. `cargo test --release`: **305 passed, 0 failed** as of today. |
| 2 — The look | "Indicator done; menus need a visual pass; roomcontrol not folded in" | **Still true.** `island.js` (indicator) and `quicksettings.js` (in-popup grid) exist; roomcontrol merge has not started (§5); no settings-link button exists yet because the settings page it would link to doesn't exist (§4). |
| 3 — Everyday features | "Done except clipboard rich content" | Rich clipboard *write* works both ways now; only laptop-side *paste of rich content* is architecturally blocked (Wayland selection rules, documented as accepted, not a gap). Browser extension shipped and verified end-to-end; **not permanently installed** (needs your AMO account) and **tab-share is unbuilt** (§5). |
| 4 — Automation | Complete, hardware-verified | Confirmed. Lights tab now also *writes*, not just reads (built 2026-08-22). |
| 5 — Screen, camera, remote control | Complete | Webcam has real, catalogued defects parked by your own call (§3). Everything else in this phase works. |
| 6+ — Node, sound, voice, long tail | "Not started" (stale) | **Substantially further than the doc says.** Voice control works end-to-end (minus wake word). Sound-reactive ambient lighting works, with a real crash-recovery fix applied 2026-08-21. Orbit Node firmware for the ESP32-C3 is **written and compiles**, just never flashed (§5). Photo streaming, sticky notes and SMS are all real, tested plugins — `TASKS.md`'s "Long tail: photo streaming, sticky notes, full SMS sync" line is stale and should be corrected. |

---

## 3. What's actually broken right now

Short list — most of the "known-broken" items from `WORK_IN_PROGRESS.md` have since been fixed and
verified (ambient-audio crash loop, the clipboard flicker, no media timeline, the Lights tab). What's left:

1. **Phone-as-webcam has five real, catalogued defects**, parked by your own explicit call ("it needs its
   own fixes, but right now we will park it"): it appears under OBS's name (`/dev/video9` is OBS's node,
   not Orbit's own), apps opened before Orbit starts streaming never see the camera (`exclusive_caps=1`),
   `max_buffers=2` starves consumers (28.8 fps vs 22.5 fps for two readers of the same stream), PipeWire
   apps see nothing until WirePlumber is restarted, and the phone's `cameraserver` occasionally dies
   mid-session while the pipeline still self-reports `running`. Fix is scoped (`daemon/src/...`, needs a new
   modprobe config with two loopback nodes, root, and a probe-order change) but not started.
2. **Stream/pipeline health reporting is structurally blind.** `Status::bytes` counts bytes into a child
   process's stdin; `pipeline_running` only checks the child is alive. Neither can see a pipeline that
   accepts input and silently emits nothing — which is *why* the webcam bug went unnoticed for weeks. Not
   webcam-specific; the same blindness applies to any future stream feature.
3. **`ambient off` immediately followed by `ambient on` fails** ("ambient audio is already running") because
   stop only sets a flag and the loop exits on its next line. A couple of seconds' wait works around it.
   Minor, unfixed.
4. **Two visual slider vocabularies on the Media tab** — the hand-drawn playhead and Material 3's `Slider`
   for laptop volume don't match (gap+thumb+stop-dot vs a plain track). Cosmetic, explicitly deferred by you
   pending a shared `OrbitTrack` component. *(Note: the laptop-volume slider on the Lights tab's sibling —
   Home.kt's — was already replaced with a hand-drawn bar in the recent UI work; this note is about the
   **Media** tab's copy, which was not touched and still uses M3's `Slider`.)*
5. **Dead code found while reading the Lights tab** (harmless, but worth a cleanup pass): `Brightness(...)`
   and `Toggle(...)` in `Lights.kt` are fully-built composables with zero callers, superseded by other code
   and never deleted; `AcGrid`/`AC_BUTTONS` is a complete AC-button grid UI that is unreachable because the
   `AC` screen falls into the generic `NotBuiltYet` placeholder instead of calling it; two unused imports
   (`awaitEachGesture`, `awaitFirstDown`) trigger build warnings. None of this affects behaviour; it's
   confusing for anyone reading the file next.
6. **`OrbitRoom.kt`'s `acButton(button: Int)` is dead** — defined, never called from any composable,
   consistent with the AC screen being a stub but confirming there's no hidden wiring underneath it.

---

## 4. Not yet designed — no plan exists yet, not even a spec note

- **A real AC remote UI.** There's a complete 12-button IR grid built (`AcGrid`) but genuinely nothing
  designed for *what it should feel like* — AC state (power/mode/temperature) can't be read back at all
  (IR is one-way, per the ESP firmware), so any UI has to either track intended state optimistically or
  present itself honestly as a remote with no feedback. This design question hasn't been discussed with
  you yet, unlike Schedules and the traffic-light rings which have specs recorded even though unbuilt.
- **Schedules.** No design note anywhere beyond "leave as WIP." The ESP already exposes
  `/api/getAlarms`/`/api/saveAlarm` (confirmed in the v1.5 firmware and already surfaced as
  `/esp/alarms` on the automation API), so the backend plumbing exists — but there's no UI concept for it
  at all: list view? per-day toggles? which of the ESP's alarm fields map to which controls?
- **A generic settings *content* design.** `WORK_IN_PROGRESS.md` specifies *where* settings should live (a
  laptop-hosted page reached by one button from the GNOME popup, replacing a second phone-side settings
  build) but not what the page should look like or how its dozen-plus config files
  (`~/.config/orbit/{ambient,call-duck,commands,input,photos,profiles,screenguard,volumekeys}.json` plus
  device-address env vars) should be grouped and labelled for a human.
- **Universal search from laptop, Wi-Fi credential sharing, ephemeral browser fallback share, screenshot
  sync + annotation handoff, a todo board alongside sticky notes, focus-mode sync (vibrate).** All of these
  are named in the original Tier-A feature register with zero elaboration beyond their one-line entry, and
  none has since gained a design note. They are not forgotten so much as never begun as concepts.
- **Local LLM automation composer.** Tier B in the plan, explicitly the weakest feature even there
  ("CPU-only... async only... never conversational"). No design work has happened since the plan was
  written; voice control was built instead and deliberately kept LLM-free for latency reasons that would
  apply just as hard here.

---

## 5. Not yet implemented — planned or specified, but no code (or only a stub)

Ordered roughly by how close each is to being picked up (closest first):

| Item | State | Evidence |
|---|---|---|
| **Traffic-light status rings + ESP-independent optimistic controls** | Specified in detail (`WORK_IN_PROGRESS.md`), explicitly next in the task order, not started | This was item 4 of the just-finished task list — see the note at the end of this report. |
| **A local settings page on the daemon's automation server** | Fully specified, zero routes exist | `automation/mod.rs`'s route table has no `/settings*` path. The plan explicitly says build this before the phone's More tab, so the More tab's current diagnostics-only state is correct to leave as-is until this exists. |
| **`com.rohit.roomcontrol` merge into the phone app** | Decided ("a definite yes"), not started | `legacy/roomcontrol-android/` still stands alone; no roomcontrol code exists in the new `extension/` or `android/` trees. |
| **AC screen** | Backend UI built (`AcGrid`) but unreachable; no state model | See §3 item 5, §4. |
| **Schedules screen** | Nothing — zero data model on the phone | `OrbitRoom.kt` has no schedule/alarm fields at all; only the `RoomScreen.SCHEDULES` enum entry and its icon exist. |
| **Orbit Node firmware (ESP32-C3, replacing WLED)** | Written, compiles, **never flashed** | `firmware/orbitnode/ORBITNODE_v0.1/` is a complete implementation (WLED-compatible DRGB realtime UDP, `/json/state`, standalone sound mode via the PCB's INMP441 mic, idle glow, OTA, mDNS) — its own README says "compiles, never run on hardware." A full WLED backup exists dated 2026-08-22, suggesting a flash attempt is imminent but hasn't happened. The real device is presumably still on stock WLED. |
| **Wi-Fi Tailscale / cross-network reachability** | Listed as not-started in `TASKS.md`, confirmed still absent | No code found. |
| **Browser tab share (send-tab both directions)** | Explicitly scoped in `docs/ORBIT.md`, not built | Confirmed by grep across `browser/` and the daemon's HTTP routes — zero hits for tab-share/send-tab. |
| **Browser extension permanent install (AMO signing)** | Deliberately deferred by you ("fix it in place once satisfied, so it's a one-item process") | Still a temporary `about:debugging` load, lost on Firefox restart. |
| **A2DP sink (phone audio → laptop → headset)** | System-level plumbing exists (adapter advertises Audio Sink, PipeWire bluez present); no Orbit-side code | Matches the plan's own 🟡 caveat; TASKS.md's "needs Orbit-side plumbing" is still accurate. |
| **Focus-mode sync (vibrate)** | Named in Tier A, no code | Only passive DND-respecting behaviour exists in notification posting; nothing that *sets* the phone's ringer mode from the laptop. |
| **Universal search, Wi-Fi credential sharing, ephemeral browser share, screenshot sync+annotate, todo board** | All named in Tier A, zero code | Confirmed absent by targeted grep across `daemon/src`. |
| **Local LLM automation composer** | Tier B, zero code | Voice's own module explicitly documents *not* doing this, for good latency reasons; nobody has revisited whether the composer use-case (propose-then-approve automations) is different enough to still want it. |
| **A phone notification list, SMS thread view, in-app photo gallery, file-transfer progress screen, voice-control UI** | All exist only as background services / system notifications, **by design**, not oversight | Each of these routes through Android's own notification surface deliberately (sticky notes are literally *designed* to be notifications, not a screen). Flagging them here only because "not yet implemented" could be misread as a gap — they are closed design decisions, not open ones. The one place this is worth revisiting: a phone-side notification *list* screen (distinct from the live notifications) was never actually discussed as a decision either way — it just never came up. |
| **Pannable trackpad while mirroring** | Specified 2026-08-21, not started | Self-contained (a phone-side view transform, no daemon change needed) — the easiest of the parked "asked for during the UI phase" items. |
| **Super+V floating clipboard history on the laptop** | Specified, not started | Needs a GNOME keybinding registration with take-it-if-free semantics. |
| **"Same tab" for search-and-play** | New-tab path built; same-tab explicitly marked WIP | Needs Orbit to remember which tab it opened and replace it. |
| **Mute + Do-Not-Disturb, each device from the other** | Both directions checked feasible, neither built | Phone DND needs a new permission (`ACCESS_NOTIFICATION_POLICY`) not currently declared. |
| **Shift+Enter / triple-tap Enter on the joystick centre** | Fully specified with a UX caveat flagged for your confirmation, not built | Deferred specifically to avoid two agents editing `TrackpadPad` at once — no blocker now. |
| **Frequency-positioned brightness (ambient lighting)** | Split-by-edge already shipped; the moving-bright-region-by-frequency part deliberately deferred by you to "future task" | `tools/orbit-ambient.py` already computes the bands this needs. |
| **Notification ripple on the LED top edge** | Fully specified (geometry, compositing strategy, edge cases), explicitly a future task | Needs to composite into the ambient frame pipeline rather than issue a separate WLED call, which is the one non-trivial part. |
| **A shared `OrbitTrack` slider component** | Would resolve the two-slider-style inconsistency (§3.4) | Not started; low priority per your own note. |

---

## 6. The thing you specifically flagged: strip light modes and their screen

This is the freshest UI in the app (built 2026-08-22–23) and it is genuinely half-built — your instinct is
right, and here's exactly where the seams are.

### 6.1 What's real

`StripModePane` and `StripPanelPane` (`ui/StripScreens.kt`) are not mockups — they send real commands.
The effect list is a `LazyColumn` bound to `OrbitRoom.effects` (populated from a live WLED catalogue fetch,
correctly filtering out WLED's reserved/empty slot names without renumbering the rest); speed and
intensity are hand-drawn 0–255 bars wired to `OrbitRoom.setStripLook(speed=…, intensity=…)`, which reaches
the real WLED segment fields (`seg[0].sx`/`ix`) through `lights.rs`'s `"strip"` op. This is the backend I
built and tested against the actual device (30 effects, 10 palettes, correctly showing the current
amber-colour / Default-palette selection) — none of it is fake.

### 6.2 What's missing, concretely

- **No continuous colour selection.** `Swatches` is a fixed list of 12 hardcoded RGB triples chosen for
  bias-lighting bias (warm-then-saturated, pure green deliberately excluded) — there is no HSV/RGB wheel,
  no hex entry, nothing beyond "pick one of these twelve." If what you actually want is a specific shade,
  today there is no way to get it from the app.
- **No custom presets.** You cannot save a combination of effect + palette + speed + intensity + colour
  under a name and recall it later. Every visit to the screen starts from whatever WLED currently reports;
  there's no "favorites" concept at all, on the phone or in the daemon.
- **The live/HyperHDR conflict is only a banner, not a real gate.** When the laptop is streaming to the
  strip (`stripLive`), both screens show `LiveNotice()` — a warning that anything chosen here is
  overwritten by ambient — but every control stays fully live and will still fire a command that's
  immediately clobbered. There's no "preview without committing" mode and no disabling of controls while
  live. This produces a specific bad experience: pick an effect while ambient lighting is running, watch it
  not stick, and get no feedback about *why* beyond a banner you may not connect to the button you just
  pressed.
- **Single segment only.** `Room`'s strip fields (`stripEffect`, `stripPalette`, `stripSpeed`,
  `stripIntensity`, `stripColor`) are flat scalars, not a list. There is no per-segment or per-LED editor —
  if the strip is ever split into multiple WLED segments, this UI has no concept of that and would only
  ever address one.
- **The AC screen sits right next to these two and is a complete no-op** (§3/§5) — worth noting because it
  is the third of the five sub-screens on the same dial, and its blank "not built yet" text sits one swipe
  away from two screens that do real things, which makes the whole tab feel less finished than it is.
- **Dead code adjacent to this area**: `Brightness(...)` in `Lights.kt` — a fully built brightness-slider
  composable — has zero callers, superseded by `StripScreens.kt`'s `LabelledBar` but never removed. Not a
  functional bug, but it means there are now two brightness-slider implementations in the codebase and only
  one is reachable.

### 6.3 Read together

The honest summary: **the strip screens are a real, working effect/palette/speed/intensity/colour-swatch
control surface with no colour freedom, no memory, and a soft-fail interaction with ambient lighting.**
That's a coherent "phase one" of a strip control screen, not a broken one — but it stops well short of what
a bias-lighting/mood-lighting control screen usually promises (pick any colour, save what you like, know
clearly when you're fighting the ambient engine). If this is the thing to fix next, the three highest-value
additions in order would be: (1) a real colour picker, since "twelve presets" is the most visible ceiling;
(2) gating controls (or offering a "pause ambient for 5 min" shortcut) instead of a banner when `stripLive`
is true, since right now the UI silently loses input; (3) named presets, which is the smallest add of the
three and makes the first two more useful once they exist.

### 6.4 The related, still-open architectural question

Per `WORK_IN_PROGRESS.md`'s "ESPs are independent of the laptop" note: right now *nothing* on the strip
screens works at all if the laptop is unreachable, even though the ESP32-C3 itself would happily answer a
direct request. This is the same tension item 4 of the prior task list is about to address (optimistic,
interactive-when-offline controls) — worth doing together with the colour-picker/preset work above rather
than as two separate passes over the same two files.

---

## 7. Everything that went "off board" from the original plan

Collected here because you asked specifically about drift, not just gaps:

1. **Direct-to-ESP access, cut entirely, then found to be too strict.** The original and still-current
   design routes every actuation through the daemon for a real safety reason (relay stagger). The cost —
   room control dying whenever the laptop is off — was not foreseen in the plan and is now an open,
   deferred question (§6.4).
2. **The Shell menus were built and never given a visual pass**, exactly as phase 2 predicted they might
   be ("some are probably ugly") — this was a deliberate, stated tradeoff (UI after features), not neglect,
   but it means the actual current visual quality of the clipboard history/notification list/quick-settings
   grid inside the GNOME popup is unverified against the level of polish the Lights tab has now received.
3. **`docs/TASKS.md` has drifted from the code in the optimistic direction** — it lists photo streaming,
   sticky notes and full SMS sync under "Long tail" (not started), when all three are real, tested plugins.
   Worth a pass to correct that document so it stops undercounting finished work.
4. **The scanner's real bug (a `noHistory="true"` activity flag silently killing every scan) was found
   late** and is a good example of "not yet designed" masquerading as "feature incomplete" for a long time
   — the multi-page/EXIF/OCR work all happened downstream of a capture path that could never deliver a
   result, and nobody noticed because a scan failing silently looks identical to a scan not being attempted.
5. **Per-tab media player support was assumed free, measured impossible, and rebuilt correctly** via the
   already-planned browser extension rather than being cut — a good example of the plan surviving contact
   with reality by using a component it had already scoped for a different stated reason.
6. **Two independent "wrong instinct, corrected by measurement" episodes on the ambient-lighting engine**
   (band-averaging hid treble by 58×; `parec` delivering nothing during silence looked like silence but was
   actually the absence of data) — both fixed, but worth remembering as the shape of bug this codebase
   produces: a plausible first read that measurement disproves.

---

## 8. What's next

Per the task order already agreed and restated for reference, **item 4 — traffic-light status rings around
the settings icon, and making every room control interactive-but-optimistic when its ESP is unreachable —
was the next item queued before this analysis was requested.** It remains queued. Given what this report
found, the natural companion to it is the strip-screen gap in §6 (colour picker, the `stripLive` soft-fail,
presets), since both touch the same files and the same "what happens when the device isn't really there"
question. Recommend deciding between:

- (a) do item 4 as originally scoped, then return to the strip-screen gaps as a second pass, or
- (b) fold the two together now, since the offline-interactive design decision item 4 requires directly
  informs how `stripLive` should behave.

Everything else in §§4–5 is real backlog, not urgent, and is recorded here so none of it has to be
rediscovered later.
