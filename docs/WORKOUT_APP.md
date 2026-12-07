# A workout tracker, read out of the spreadsheet that already works

Asked 2026-09-16: *"i want ease in tracking my workout, plus reliability plus whatever you thiknk
is best."* Source material: `Customized Workout Tracker.xlsx` (849 logged sets, 2026-01-02 to
2026-09-16) and its `onEdit` Apps Script, saved at `docs/code.gs`.

The sheet is not a rough draft to be replaced. It is a working specification, and most of what
follows is taken from it rather than invented.

---

## 1. What the data says about how you actually train

Everything here is measured from the log, not assumed.

| Observation | Number | Why it matters for the app |
|---|---|---|
| **You log live, set by set** | median **116 s** between consecutive rows; median session **58 min** | The app is used *during* rest, one-handed, mid-workout. This is the single most important design fact. |
| **You train at dawn** | **652 of 849** entries between 06:00 and 08:00 | Dark gym, cold hands, half awake. Big targets, high contrast, no typing. |
| **Three sets, two exercises per muscle** | median **3** sets/exercise (221 of 279 exercise-sessions) | Pre-create 3 set rows. Matches `FILL_ROWS = 3` and `6` in your script. |
| **35 exercises, 7 muscle groups** | Legs 181, Chest 167, Shoulders 132, Triceps 131, Back 113, Biceps 109, Forearms 16 | A fixed library, not free text. |
| **Progression is real** | Chest Press 45 -> 52.5, Leg Extension 52.5 -> 67.5 | Worth graphing; it is genuine signal. |
| **Notes are rare but rich** | 41 of 849 rows | Not a chore field. Keep it optional and one tap away. |

### The finding that matters most

**45 training days across a 258-day span — 17%.** The gaps:

```
2026-01-17   19 days
2026-02-21   23 days
2026-03-17   14 days
2026-04-20  149 days   <-- and you restarted on 2026-09-16
```

The tracking is not what is failing. **Adherence is.** An app that makes logging 10% faster solves
a problem you do not have; the 149-day gap is the problem you do have. That should shape what gets
built, and it is the argument for §5 rather than for more logging features.

You restarted **today** — 15 sets, 5 exercises. Which is the right week to build this.

---

## 2. Four things the spreadsheet cannot express, and pays for

These are schema problems, visible in the data:

1. **Drop sets live in Notes.** `4x30 + 6x22.5`, `22.5x6 + 15x6`, `30/25 dropped`. The row model is
   one weight per set, so a drop set has nowhere to go. It should be a real field.
2. **The script pollutes Notes.** `code.gs` writes `Last: 37.5kg` into the Notes column as a hint.
   It is help, stored as data, in the same field as `ego lifting?`. A hint belongs in the UI.
3. **A date ended up in Notes** (`2026-07-10 00:00:00`) — a mis-entry that a typed field prevents.
4. **The exercise names do not match between sheets.** `SCHEDULE` says `Chest Press Machine`;
   `EXERCISES` and the log say `Chest Press (Machine)`. Also `Preacher Curk`, `Sumo Squates`. Free
   text plus manual dropdowns guarantees this. **A single exercise table with ids removes the whole
   class of bug** — and this must be cleaned during import, or the history splits in two.

`EXERCISE_VIEW` is a hand-built pivot of the log. An app generates that for free; it need not be
ported.

---

## 3. What to build

**Verdict: worth building.** Not because the sheet is bad, but because the sheet cannot do the two
things that would help most — a rest timer, and pre-filled last-session numbers you confirm rather
than type.

### Shape

**A separate Android app.** Not a screen inside Orbit: it is used in a gym, on a schedule, by one
person, and it should not break when the daemon is restarted or the ESPs are reflashed.

**It reuses Orbit's transport for sync, and nothing else.** Pairing, discovery and the encrypted
session already exist and are debugged. Rebuilding them would be the least reliable part of a new
app. So: new app, existing pipe.

```
  Phone (source of truth)              Laptop (a view, never an author)
  ┌──────────────────────┐             ┌────────────────────────────┐
  │ Room/SQLite          │  one-way    │ orbitd  `workout` plugin   │
  │ offline always       │  push  ──>  │ stores a copy              │
  │ logging never waits  │             │ Barycentre page: graphs    │
  └──────────────────────┘             └────────────────────────────┘
                     └── CSV / XLSX export, so you are never locked in
```

**One-way, phone to laptop.** This is the reliability decision. Two-way sync needs conflict
resolution, and conflict resolution is where sync apps break. The laptop reads and graphs; it never
edits. Nothing is ever lost to a merge.

**Offline first, always.** A set is written to local SQLite before anything touches the network. The
gym has no Wi-Fi and that must be irrelevant. Sync is a button, plus an automatic attempt when the
phone is on the home network — exactly what you described.

### Data model

```
exercise(id, name, muscle, is_unilateral, default_sets)     -- fixed library, ids not strings
session(id, date, started_at, ended_at, bodyweight_kg?)
set_entry(id, session_id, exercise_id, set_no, reps, weight,
          drop_reps?, drop_weight?,      -- so drop sets stop living in Notes
          rpe?, logged_at, note?)
bodyweight(date, kg)
```

`logged_at` per set is kept because your existing timestamps are what revealed the 116 s rest
pattern. It costs nothing and it is the only reason any of §1 could be measured.

---

## 4. The screens, and why each exists

**Today** — opens on the split for today's weekday, read from `SCHEDULE` (Mon chest+triceps,
Tue back+biceps, Wed legs+shoulders, Thu chest+triceps, Fri back+biceps, Sat legs+shoulders). No
choosing at 6 a.m. One tap into an exercise.

**Logging a set** — the screen that matters:

* **Last session's weight and reps are the default value, not a hint.** Your script already computes
  this and writes it to Notes; here it is the number in the field, and most sets are one tap.
* **+/- steppers, no keyboard.** Weight in 2.5 kg steps (your data is almost entirely 2.5 kg
  multiples), reps in 1s.
* **Rest timer starts on save**, defaulting to your own median of ~120 s.
* **PR detection**, carried over from `code.gs` — green, immediate, and it is the one moment of
  celebration in the whole app.
* **Three set rows pre-created**; add or drop with one tap.

**History** — per exercise: weight over time, estimated 1RM, and the last five sessions as a table.
This replaces `EXERCISE_VIEW`.

**Body weight** — a number and a date. Four entries exist in `WEIGHT_TRACKER`; keep it trivial.

Explicitly **not** in v1: social features, workout "programs" with periodisation, a food log
(`Sheet20` is empty — it was started and abandoned, which is its own answer), and anything needing
an account.

---

## 5. The adherence problem, treated as a feature

Given §1, this is not decoration:

* **A streak and a calendar heatmap** on the home screen. Visible, honest, and the standard reason
  people keep logging.
* **A 6 a.m. nudge on training days** — and Orbit already has both the schedule engine and the phone
  link, so this is nearly free. It could even ride the existing sunrise alarm, which already fires
  at 06:15.
* **"Last trained: Chest, 4 days ago"** per muscle group, so an imbalance is visible before it is
  three weeks old.
* **Returning after a break should be a first-class state.** After the 149-day gap your Lat Pulldown
  went 37.5 -> 30, which is correct and healthy, but the app should say *"welcome back, here is
  60-70% of your last working weight"* rather than showing a PR you cannot currently hit. Nothing
  else on this list would have helped you in September; this would have.

---

## 6. Plan

| Phase | What | Why this order |
|---|---|---|
| **0** | Import the 849 rows, reconciling the name mismatches from §2.4 | The history is the app's main asset on day one, and PRs are meaningless without it |
| **1** | Android app: Today, log-a-set, rest timer, PRs, local SQLite | This is the whole product. Usable at the gym the next morning. |
| **2** | CSV/XLSX export from the phone | Lock-in insurance before any sync exists |
| **3** | `workout` daemon plugin + sync button + Barycentre graphs | The laptop view you asked for |
| **4** | Streaks, heatmap, nudges, return-from-break | The thing the data actually argues for |

Phase 1 is the one that has to be good. Phases 2-4 are additive and can be dropped without the app
becoming useless — which is the test of whether the split is right.

## Open questions

1. **Reps and weight per set, or per exercise?** Today you log each set separately, which is more
   faithful but more taps. Keep it.
2. **Is the 6-day split fixed**, or does it drift? If it drifts, Today needs an easy override.
3. **Unilateral work** — `left hand gave up` suggests per-side numbers would sometimes help. Worth a
   field, or is a note enough?
4. **Does bodyweight matter enough to prompt for it**, or stay manual? Four entries in nine months
   suggests manual.

---

# 7. Decisions, 2026-09-16 — these supersede the sections above

## 7.1 The graph metric: **best set by Epley e1RM**, with volume as a second line

The question asked was whether 2 reps at 15 kg beats 10 reps at 7.5 kg. Both, measured:

| | Epley e1RM | Brzycki | Volume |
|---|---|---|---|
| 2 x 15.0 kg | **16.0** | 15.4 | 30 kg |
| 10 x 7.5 kg | 10.0 | 10.0 | **75 kg** |

**So the instinct was half right.** For *strength*, 2x15 wins clearly — 16.0 against 10.0. For
*work done*, 10x7.5 wins by 2.5x. They measure different things and neither is wrong, which is why
the app draws both rather than picking a winner.

**Formula: Epley, `e1RM = weight x (1 + reps / 30)`.** Chosen over Brzycki on this specific data:
95% of sets fall at 4-12 reps where the two agree closely, but 41 sets run at 14-18 reps, and
Brzycki degrades badly above 12 (its denominator `37 - reps` collapses). Epley stays sane.

Per session, per exercise: **best set = the single set with the highest e1RM.** That is the line.
Total volume (`sum of reps x weight`) is the second, fainter line on the same chart.

Sanity-checked against real history — it tracks what actually happened:

```
Chest Press (Machine)   18 sessions   start  60.0 -> peak  66.5 kg e1RM
Leg Extension           15 sessions   start  73.5 -> peak 110.0 kg e1RM
Lateral Raises          15 sessions   start  10.0 -> peak  14.0 kg e1RM
```

(The *latest* values all sit far below peak because 2026-09-16 is the first session back after the
149-day gap. That is not a bug in the metric — it is exactly the case §5 says to handle gently.)

## 7.2 The rest timer is cut, and batch entry replaces it

> *"i rest, and sometime i come after completing 2 or 3 set to track all the sets value... looking
> at screen a lot is what tires the brain."*

This kills the rest timer as a core feature, and it is a better constraint than the one it replaces.
It also explains the 116 s median gap: that is not rest, it is batching.

**So the logging screen changes shape entirely.** Not one-set-at-a-time with a timer, but:

```
  Chest Press (Machine)            PR 52.5 kg
  ┌─────┬──────────┬────────────┐
  │ Set │   Reps   │   Weight   │
  │  1  │  [ 10 ]  │  [ 45.0 ]  │   <- pre-filled from last session
  │  2  │  [ 10 ]  │  [ 47.5 ]  │
  │  3  │  [  8 ]  │  [ 50.0 ]  │
  └─────┴──────────┴────────────┘
     + add set            [ SAVE ]
```

All three sets visible and editable at once, pre-filled with last session's numbers, **one save**.
Walk over after two or three sets, adjust only what differs, save, pocket the phone. Target: under
ten seconds per exercise and one screen visit, rather than three.

A rest timer may still appear as an off-by-default toggle. It will not be assumed.

## 7.3 Today is a suggestion, never a checklist

> *"the split stay consistent mostly, but when i come after break, it goes here and there. also i
> soemtime drop exercises from teh day, like only 2 of chest instead of 3."*

The weekday split is the default ordering and nothing more. **Doing 2 of 3 is a complete workout, not
a failed one** — no progress rings, no "incomplete" state, no amber warning. Any exercise from the
library is one tap away regardless of the day, and the day's suggestion can be swapped wholesale
(a Wednesday that is actually chest).

## 7.4 No per-side fields

Dropped, as asked. The free-text note already carries `left hand gave up` on the rare occasion it
matters, and that is proportionate.

## 7.5 Body weight on a prompt, at a wide interval

Prompted every **10 days**, at the end of a session rather than the start, and dismissible without a
trace. Four entries in nine months says this must never become a nag.

## 7.6 Streak counter — yes

Asked for explicitly. Current streak, longest streak, and a calendar heatmap. Counted in **training
days per week against the split**, not consecutive calendar days: a 6-day split means a rest day
would otherwise break a "streak" that was never broken.

---

# 8. Estimates

My working time, not wall clock. Android build-install-look-at-it cycles dominate, and UI taste
needs a round or two of "no, not like that" — which is expected rather than a failure.

| Phase | What | Estimate | What would blow it up |
|---|---|---|---|
| **0** | Import 849 rows, reconcile the name mismatches, seed the exercise library | **30-60 min** | Only if the name mapping needs your eyes — I will show you the ambiguous ones rather than guess |
| **1** | **The app.** Room schema, Today, the batch-entry grid, PRs, streak, history, body weight | **6-10 h**, realistically 2-3 sessions | Compose layout iteration without seeing the screen. Mitigated: your phone is on adb, so I build, install, you glance, I fix |
| **2** | CSV export from the phone | **30-45 min** | Nothing. Deliberately placed before sync as lock-in insurance |
| **3** | `workout` daemon plugin, sync button, Barycentre page with graphs | **4-6 h** | The plugin pattern is established (`shortcuts.rs` is a direct template), so the graphs are the soft part |
| **4** | Heatmap, nudges, return-from-break weights | **2-4 h** | Small and additive |

**Phase 1 is the only one that has to be good.** Everything after it is additive and can be dropped
without the app becoming useless — which is the test of whether the phasing is honest.

**Total: roughly 14-22 hours** to all four. A usable-at-the-gym app arrives at the end of Phase 1.

One caveat on these numbers, given recent form: my estimates on this project have run optimistic.
Treat Phase 1 as "2-3 sessions" rather than a single sitting, and judge it by whether you can log
Thursday's chest session on it.

---

# 9. Built, 2026-09-16 — Phase 0 and Phase 1 shipped

Installed on the phone as **Lift** (`dev.orbit.lift`), a separate APK from the companion app. Same
Gradle project, its own module (`android/lift/`), so it shares the toolchain and cannot be broken by
anything Orbit does at runtime.

## Phase 0 — the history came across whole

**Every one of the 849 logged rows matched the exercise library exactly**, which was the risk worth
checking first: a single name mismatch would have split an exercise's history in two and made every
PR wrong. Only the `SCHEDULE` sheet disagreed, and those fifteen names were mapped by hand rather
than by fuzzy match — `Dumbbell Pullover` scored 0.73 against `Dumbbell Curl`, a different muscle
entirely, and a similarity threshold would have taken it.

Two spelling fixes applied on the way in (`Dumbbel Prone Row`, and `Preacher Curk` / `Sumo Squates`
from the schedule). **31 `Last: NNkg` notes were dropped** — those were written by `code.gs` as a UI
hint and were never data.

Seeded on the device in **209 ms: 978 rows** — 49 exercises, 39 plan entries, 45 sessions, 841 sets,
4 body weights.

## Phase 1 — what is on the phone

* **Today** — the weekday split, streak, a 26-week heatmap, and per-muscle volume over 28 days.
  Nothing reports a shortfall.
* **Logging** — the batch grid: every set at once, pre-filled, 2.5 kg steppers, one Save.
* **Progress** — per exercise, e1RM against volume, plus the last five sessions.
* **Body** — weight with a chart, prompted at most every 10 days.

### Verified on the device, not assumed

| | |
|---|---|
| Seed | `LiftDb: seeded 978 rows in 209 ms` |
| Unit tests | **11/11**, covering e1RM, the streak rules and the comeback curve |
| Save round trip | stepped 10 -> 12.5 -> 15 kg, saved, read back from SQLite: `841 -> 844` sets |
| Comeback back-off | Squats, last trained 153 days ago at `10x15 8x25 8x25`, pre-filled **10 / 15 / 15 kg** |
| Streak | 1 week, best 4 — correct against the real gaps |

That comeback line is the one worth keeping: the app opened on the first morning back and suggested
60% of April's working weight, rounded to plates, instead of showing an untouchable PR.

### Fixed while looking at it

* **No window insets** — the Save button sat under the gesture bar. Applied to all five screens.
* **The floating nav pill was translucent over a scrolling list**, so rows read through it as noise.
  Solid now, with a scrim behind it.
* `Icons.Rounded.MonitorWeight` collapses into a blob at 22 dp; swapped for `Person`.
* Two compile errors of my own making: a `clipRect` helper that shadowed `DrawScope.clipRect` and
  would have recursed, and a hand-rolled no-ripple modifier that was not worth its imports.

## Deliberately not built

* **CSV export** — explicitly deferred: *"no need for csv export feature right now, it can wait for
  last."*
* **Sync and the laptop view** (Phase 3) — the phone is the source of truth and is complete without
  it.
* **A rest timer** — cut in §7.2 and not missed.

## Next, when wanted

Phase 3 (`workout` daemon plugin, sync button, Barycentre graphs), then Phase 4 (nudges on training
mornings — Orbit already has the scheduler and the phone link, so it is nearly free).

## 9.1 Two gaps closed the same day

**Adding an off-plan exercise had no affordance.** §7.3 promised the split was only a suggestion and
that any exercise was one tap away; the app then provided no tap. Raised immediately: *"the plan was
of leg but i did tricep. how will i add it? there is no add card."*

Fixed with an **Add exercise** card at the end of Today's list, opening a picker: search across all
49, filter by muscle, and sorted by **most recently trained first** — swapping to something familiar
is the realistic case, not discovering a new movement at 6 a.m. Each row carries its last-trained
date and PR so the choice can be made from the list.

**The Last time / Personal best tiles are now tappable**, opening that exercise's chart and recent
sessions. Asked for, and obviously right: the tiles show a number, so they should show the number's
history.

It is rendered as an **overlay inside the logging screen, not a separate destination**. Leaving the
screen would drop the `drafts` list and silently discard half-entered sets — losing typed work to a
curious tap is the kind of bug that gets an app deleted. Back closes the overlay and the sets are
exactly as they were; verified by bumping a weight to 20 kg, opening history, coming back, and
finding 20 kg still there.

## 9.2 A note on test data

Verifying the save path wrote three sets of Squats into the real log for 2026-09-16 — a workout that
did not happen. Removed through the app's own delete path rather than by editing the database
underneath a running app, and confirmed: **841 sets, the same as before the testing began**, with
the morning's genuine 15 sets untouched.

## 9.3 Four more, 2026-09-16

**Time in / time out.** A Start / Finish card at the top of Today, with a live ticking clock while a
session is open and the duration once it closes. Two explicit taps rather than inferring a session
from the first and last logged set — logging happens in batches well after the work, so those
timestamps would measure when the phone came out, not how long the gym took. Once a few sessions
exist it offers *"you usually train about N min"* from the median.

Schema v1 -> v2 adds `session.started_at` / `ended_at` by **ALTER TABLE, not a rebuild**: the history
is the entire value of this database, and recreate-and-copy is the classic way to lose it. Both
nullable, so all 45 imported sessions stay valid with nothing back-filled and no invented start
times for a workout in January. Verified on the device: `migrated to v2: session timing`, 841 sets
still present.

**Delete a whole exercise from a day.** A bin in the logging header, shown *only* when the day
already holds that exercise — an always-present delete button invites the accident it exists to
undo. Behind a confirmation naming the exercise and the number of sets, because it is not undoable.
Removing the last exercise of a day also removes the empty session, unless the clock recorded
something: a day whose only record is time-in still happened.

**The breathing flame was a layout bug, not a style one.** It animated `Modifier.size`, which made
the halo a layout participant, so every breath re-measured the row and nudged the streak number and
its caption. Now a fixed 46.dp box scaled through `graphicsLayer` — the same motion, affecting
nothing around it. Worth remembering generally: **animate `graphicsLayer`, never `size`, unless the
reflow is the point.**

**Swiping the Progress card** moves to the next exercise **that has history** — 35 of the 49, so
paging through fourteen empty charts to reach the next real one is avoided entirely. Unrecorded ones
remain one tap away in the list below, which is the right place to go looking for something new.
Threshold is a quarter of the screen width so a vertical scroll that wanders sideways cannot flip
the chart out from under the reader, and a small "3 of 35 with history" caption makes the gesture
discoverable.

**The launcher icon lost its background plate.** Transparent background, and because adaptive icons
mask *both* layers the barbell was redrawn to sit inside the safe zone (21..87 of 108) — otherwise a
circular mask would shear the ends off the bar. A `monochrome` layer is declared too, so themed
icons work.

### One bug I shipped into this round

The confirm dialog first read **"Remove ${ex.name}?"** literally. Writing the Kotlin through a
generator, I escaped the interpolation as `${'$'}{...}` out of habit — which is precisely the escape
for *suppressing* it. Four occurrences across two files, caught on screen rather than by the
compiler, since both spellings compile perfectly.

---

# 10. Phase 3, hub half — built 2026-09-19

`orbit-lift` runs on the hub and holds a copy of the log for viewing.

```
POST http://192.168.1.10:8773/sync            the phone pushes its rows
GET  http://192.168.1.10:8773/summary         totals, 28-day volume by muscle, top exercises
GET  http://192.168.1.10:8773/history?name=…  per-exercise e1RM, volume and top weight by session
GET  http://192.168.1.10:8773/ui              a minimal page
```

**On the hub rather than the laptop.** The original plan in §6 put this beside Barycentre, because
the hub did not exist then. It does now, it never sleeps, and it is on the tailnet — so the log is
reachable from the gym, not only from the desk. Nothing about the phone app changes; it posts to an
address either way.

**One-way, and that is the reliability decision.** The phone is the source of truth and this never
writes back. `POST /sync` replaces the stored copy wholesale rather than merging, because a partial
merge would invent a state neither side had. No merge means no conflict resolution, which means no
way to lose a set to one.

## Verified with the real log, not a fixture

The 841 sets were pushed and read back:

```
841 sets · 45 sessions · 201t · 2026-01-02 .. 2026-09-16
Chest Press (Machine)  54 sets  best e1RM  66.5   heaviest 52.5
Leg Extension          44 sets  best e1RM 110.0   heaviest 75.0
Tricep Pushdown        43 sets  best e1RM  47.5   heaviest 37.5
```

Those e1RM figures match what the phone app shows for the same exercises, which is the check that
matters — the same Epley formula computed independently on both sides agreeing.

`/history?name=Leg Extension` returns all 15 sessions, and the shape tells the story on its own:
`2026-04-16` at 67.5 kg and e1RM 94.5, then `2026-09-16` at 37.5 kg and e1RM 50.0 — the 149-day gap,
visible in the data rather than described.

Reachable over the tailnet, survives a service restart, enabled at boot.

## The Android half — built and verified the same day

`data/Sync.kt` plus a **Send to hub** card on the Body screen, and an automatic push on launch.

* **Manual:** tap Send. Verified on the device — the hub went `841 -> 870` sets and `45 -> 47`
  sessions, matching what the phone held.
* **Automatic:** on launch, at most once a day, and only on Wi-Fi, Ethernet or a tailnet — never
  mobile data, where it would be a silent bill. Silent either way: a failed sync is not worth
  interrupting someone on the way to the gym, and the log is already safe on the phone.
* **Session clocks survived the round trip**: 2026-09-17 came across as a 46-minute session and
  2026-09-18 as 89 minutes, from the `started_at`/`ended_at` columns added in v2.

**Cleartext is permitted to the hub and nowhere else.** Android blocks plain HTTP from API 28, which
is right; rather than reopening it globally with `usesCleartextTraffic="true"`, `network_security_config.xml`
names the two addresses it is allowed for (the LAN IP and the tailnet IP) and leaves the base config
refusing everything else.

A note on testing the automatic path: clearing the hub's copy and relaunching did **not** refill it,
which is correct — `last_sync` was already today, so the once-a-day guard skipped it. Both paths call
the same `push()`, which the manual test exercised.

CSV export (phase 2) remains deferred, as asked: *"no need for csv export feature right now, it can
wait for last."*
