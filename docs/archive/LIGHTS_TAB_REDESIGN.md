# The Lights tab, redesigned — spec

Recorded 2026-08-22 from the user's brief, after the functional version shipped the same day. The tab
*works* now (`plugin::lights`, `OrbitRoom.kt`, `ui/Lights.kt`); what follows replaces how it **looks** and
how you move around it. Nothing here changes the transport or the daemon plugin.

The functional version is deliberately plain — stacked rows of Material-ish toggles. The user's verdict on
it, verbatim: *"the elements in it gotta be properly shown, like the lights fan and strip light power with
toggels? that is not good."* That is a fair reading. A room is not a settings screen.

---

## 1. Navigation: the edge dial

**Revised 2026-08-22 — a FULL dial, not a half one.** The first version of this spec assumed a semicircle
because the other half would be off-screen. The user corrected it: the dial is full and circular, and what
changes is not the shape but *how much of it is populated*.

> the light doesnt need to have half dial, it can have a full dial in the form of circular linked list -
> but the view when not engaged, will have the full dial. [...] in a dial thing we can have as many as we
> want, the only one that will be visible when not engaged are the one we are on, highlighted, one before
> it, one after it, everything else is hidden. but when engaged and holding up, we can pop up the slider
> and show maybe total 5? well the appearence changes as we rotate.

So the dial's *geometry* is constant and its *contents* are windowed:

| | visible entries | why |
|---|---|---|
| at rest | **3** — previous, current (highlighted), next | enough to say "there is more this way" without becoming a menu |
| engaged | **~5** | the window widens under the finger, so the destination is visible before release |

* **Right edge, vertically centred.** A full circle, most of it off-screen — which is what makes it read as
  a dial rather than a list.
* **Circular and infinite**, both directions: past the last entry is the first. No end stops, nothing
  rubber-bands.
* **Release commits.**

### Traps, each of which is silent when you get it wrong

* Index by `Math.floorMod`, never `%`. Kotlin's `%` returns negative for a negative left operand, so
  dragging *upward* past zero indexes backwards off the list.
* Let the **angle** accumulate and wrap only the **index**. Wrapping the angle makes the dial visibly jump
  at the seam.
* The window widening from 3 to 5 changes what is on screen while a gesture is in flight. The entries must
  be positioned by their *angle*, not by their slot in a list, or they will re-shuffle mid-drag.
* With no end stops there is no natural "end of list" feedback, so the per-position **haptic tick** carries
  that job. It is not decoration.

### Live preview versus commit on release

Preview the label live; **mount the screen only on release.** Mounting live means every screen the finger
passes through fires its own state request, and one of those (`OrbitRoom.refresh()`) is a round trip to the
laptop and then to an ESP8266 that must not be polled. The dial shows names as it turns; the content
switches once.

### Rotation must not fight the scroll

These screens scroll vertically and the dial is driven by a vertical drag; they cannot both own the
gesture. The handle takes the gesture on its own `ACTION_DOWN`, which Android then delivers entirely to it
— the property the trackpad's joystick already relies on. Keep the resting handle narrow so a scroll
started at the right edge is not stolen, and let only the *engaged* dial overhang the content.

### The sub-screens — settled by the user

1. **Light control** — the three relay toggles, fan speed, and the dimmer commands.
2. **Strip mode** — mode selection for the LED strip (and anything else with modes).
3. **AC** — the remote. Low priority; see below.
4. **Strip panel** — the WLED-like surface: colour selection and animation/pattern selection.
5. **Schedules** — the alarms, which the ESP already exposes via `/api/getAlarms`.

Explicitly **not** a sub-screen: the status/activity view from the earlier design. The user: *"another was
the status, or activity that was designed earlier but is not needed now. that comes in the overall app
somewhere if designed."*

Note that (1) is the whole of the current screen, and (2)+(4) split the strip into modes versus
colour/animation. So the first build step is to move today's content into sub-screen 1 behind the dial, not
to write five screens at once.

---

## 2. Elements

### Lights and strip power: cards that glow, not toggles

> we will have pretty card with border/ glow that show if they are on or not

Each switchable thing becomes a **card** whose *own* appearance carries its state, rather than a card with
a control on it:

* **On**: a lit border and an outward glow in the accent colour. The glow is the state.
* **Off**: flat, bordered dim, no glow.
* **Unknown** (the device did not answer): visibly a third thing, not "off". This distinction already
  exists in the data (`OrbitRoom.relayShown()` returns `Boolean?`) and the current screen shows the word
  "unknown"; the redesign must keep it legible without a word if possible — a dashed border is the
  established idiom in this app (`NowPlaying`'s missing-art tile uses dashed to mean "deliberately empty").

Frame-cost note, learned from the joystick: **do not blur.** A glow is a cached radial gradient or a
pre-multiplied layer, not a runtime blur, and the gradient must be cached and keyed on size — rebuilding a
`RadialGradient` per frame was explicitly rejected there on frame cost.

Tap target: the whole card. One tap, one change — which is also the artboard's own note.

### Fan: a dial

> also a dial thing for the fan speed that we can drag or move or something like that

Five positions (Off, 1–4). A dial and not a slider, and it must **snap** to the five: every intermediate
value the finger passes through would otherwise be a real command to a real fan. Send on **settle**, not
continuously — the same rule the strip's brightness bar already follows, and for the same reason.

The joystick's geometry work is directly reusable here: fractions of a radius rather than absolute dp so it
scales, a dead zone in the middle, and a 90°-sector highlight showing which position is selected rather
than a full ring.

### Dimmer: three buttons, and it stays that way

The artboard is explicit — *"The dimmer is not a brightness slider"* — and the firmware agrees: `DimMode`
is 0/1/2, three discrete commands. Whatever else changes, this must not become a slider.

### AC: a remote — LOW PRIORITY, deferred

> AC should also look like a good remote. but ac one is the least priority and can go in WIP

Deferred by the user. When it happens: it should read as a physical remote, and the one hard constraint is
that **infrared is one-way**. There is no acknowledgement and no way to read what the AC currently thinks,
so no button may render as "on". A remote that shows state would be inventing it. Momentary presses only —
which is what the current grid does correctly, if plainly.

### LED strip: per the artboard, plus what we add

> the led strip needs the redesign based on the features we will be adding and also the ui we saw in
> artifact, right?

Yes. `design/Lights.dc.html` already specifies, and these are now reachable because Orbit Node serves
`/json/eff` and `/json/pal`:

* **Colour** — twelve swatches.
* **Animation** — a searchable list. The artboard says "220 available", which was WLED's count; Orbit Node
  keeps a deliberately smaller set (see `effects.h` for which and why), so **the number must come from
  `/json/eff` rather than being written into the UI**.
* **Bias light** — "following the laptop's audio", with a Following state. This is the ambient engine, and
  it is already live (`orbitctl ambient`, mode `perimeter`).
* **Profiles** — already exist in the daemon (`automation::profiles`).

Also queued for the strip and worth designing around now rather than bolting on: the notification ripple
on the top edge (indices 30–60, centre 45) and frequency-positioned brightness, both already recorded in
`WORK_IN_PROGRESS.md`.

---

## 3. What must not be lost in the redesign

The plain version got several things right that are easy to drop while making it pretty:

1. **"Measured" versus "intended".** The firmware says which it is giving and the screen says so too. An
   intended state cannot notice a wall switch being flipped, a relay failing, or the Arduino rebooting.
2. **Per-device failure.** The ESP and the strip are different devices and fail separately. A dead strip
   must not make the ceiling light look unreachable.
3. **Refusals are shown, not just logged.** A control that silently does nothing is the exact failure the
   whole plugin was written to remove.
4. **Optimism expires and is dropped, never merged.** A local guess makes a tap feel instant; real state
   supersedes it entirely, because the device's measurement is the only thing that knows.
5. **No polling of the ESP.** State is read when asked for and after an actuation. It is a single-core
   device running a web server, an IR blaster and a relay queue on one loop.

## 4. Two traps already paid for

* `Orbit.colors.accentText` **is** the accent colour (`0xFFA78BFA` in dark — identical to `accent`). It
  means "text in the accent colour", for an ordinary background. On accent it is invisible: it rendered the
  fan's selected step as a blank purple block and made the toggle knobs vanish. Use a fixed ink
  (`OnAccent = 0xFF17151B` in `ui/Lights.kt`), the same remedy the joystick's centre label uses.
* `Modifier.padding` on an already-sized `Box` shrinks its content instead of moving the box, so it cannot
  make anything travel. `absoluteOffset` can.


## 5. Content partitioned around the arc — specified 2026-08-22, not built

> see by the way, the other elements on each screen where this dial is there — they will be placed around
> the dial with proper partition and arc-ed shape partition so that the screen looks clean

So the content does not merely *avoid* the dial with a rectangular inset (which is what it does today, a
flat `padding(end = …)` on the fan dial). Its edges follow the arc, and the two interlock.

**The geometry is already available and exact.** The dial's circle is centred at
`(screenRight + CENTRE_OFFSET, screenCentreY)` with radius `CENTRE_OFFSET + depth`. So for any element at
vertical offset `dy` from the dial's centre, the arc's inner edge sits

```
inset(dy) = sqrt(R² − dy²) − CENTRE_OFFSET      // zero once |dy| ≥ the arc's half-height
```

in from the right edge. That single expression is the whole partition: an element knows its own `dy` from
`onGloballyPositioned`, and `inset(dy)` is how much room the arc takes from it.

**Two ways to spend it, in increasing order of effort:**

1. **Per-element inset.** Each card ends `inset(dy)` short of the right edge, so cards near the dial's belly
   are shorter and cards above and below it run full width. Cheap, no custom shapes, and it already reads as
   nesting because the *staircase* of card ends traces the arc.
2. **True arc-ed edge.** Each card's right edge is a concave curve — a `GenericShape` that is the rounded
   rect minus the dial's circle. Visually correct and what the brief literally describes. The cost is that
   every affected element needs a shape parameterised by its own `dy`, so it cannot be a shared constant,
   and background, border and any glow all have to use the same shape or they disagree at the edge.

**Do (1) first.** It is a fraction of the work, it can be judged on screen, and if it looks clean the
expensive version buys little. If it does not, (2) is a refinement of the same numbers rather than a
different approach.

**One thing to be careful of:** the inset must be computed from `DEPTH_REST`, not from the live depth. The
arc grows when engaged, and content that reflowed every time a finger touched the dial would be worse than
content that never moves. The engaged arc is allowed to overlay — that is the whole point of it being
transient.
