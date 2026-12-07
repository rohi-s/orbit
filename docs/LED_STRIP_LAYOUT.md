# The LED strip's physical layout

Told to me by the user on 2026-08-21, by walking the strip and counting. Written down because **nothing
in software can discover it** — the strip is one electrical chain and the daemon cannot see how it was
routed around the monitor. Every stereo or positional effect depends on this file being right.

## The counts

Total **99 LEDs**, which matches what the hardware reports (`seg[0].len = 99`, `stop = 99`) — the
independent check that these numbers are correct rather than approximate.

Index order is data order: LED 0 is the first the controller drives.

| Segment | LEDs | Indices | Where it physically is |
|---|---|---|---|
| Bottom, right-hand run | 12 | `0–11` | along the bottom, ending at the bottom-right corner |
| Right edge | 18 | `12–29` | up the right-hand side |
| Top | 31 | `30–60` | across the top, right to left |
| Left edge | 18 | `61–78` | down the left-hand side |
| Bottom, left-hand run | 20 | `79–98` | along the bottom from the bottom-left corner |

All directions are **as seen from in front of the screen**, which is the only frame of reference that
matters for a bias light and the one the user used when counting.

Bottom totals 12 + 20 = 32 against a top of 31, which is the consistency check that the loop closes: the
run starts on the bottom edge 12 LEDs short of the bottom-right corner and ends 20 LEDs short of the
bottom-left corner, so the two ends meet at a point on the bottom.

## What this means for stereo, and the bug it explains

Splitting the strip down the middle of the *index* range does not split it down the middle of the
*screen*. Index 49 is not the centre of anything physical — it is partway along the top.

**Each edge splits on its own pixel count, not on where the strip's seam falls.** This was got wrong first
time and the user spotted it: a single midpoint index put **20** bottom-edge pixels on the left against
**12** on the right, because the seam sits 12 LEDs in from the bottom-right corner rather than at the
bottom's centre. The bottom is 32 pixels, so its true centre is 16 from each corner — which lands between
indices 94 and 95, and means the right side owns `95–98` as well as `0–44` and is **not one contiguous
run**. Sides are therefore an index *set*, not a range.

Grouped by which side of the screen they light:

| Side | Indices | LEDs |
|---|---|---|
| **Right** | `0–44` and `95–98` (bottom-right run, right edge, right half of top, plus the part of the bottom-left run that is right of centre) | 49 |
| **Left** | `45–94` (left half of top, left edge, the left 16 of the bottom) | 50 |

The halves are 49 against 50. The single remaining pixel of asymmetry is the **top**, whose 31 LEDs cannot
halve; every other edge is exactly even. Any code that assumes the sides are contiguous ranges is wrong on
this strip.

These two ranges are now what `set_halves` uses, derived in code from the segment lengths above rather
than written out as literals — `integration::wled::Layout` is this table transcribed, and
`the_left_channel_lands_on_the_left_of_the_screen` in that module is the regression guard that was
missing. Measured after the fix, hard-panned test tones read back off the strip's own live view: left
channel → indices 45-98 lit, 0-44 dark; right channel → 0-44 lit, 45-98 dark.

The consequence, and it is the bug this file was written to fix: `set_halves` in
`daemon/src/integration/wled.rs` assigned the **first** `div_ceil(99/2) = 50` pixels to the **left**
audio channel. Indices 0–49 are physically on the **right** of the screen. So the left channel was
lighting the right-hand side and vice versa — the channels were mirrored, and nobody could have noticed
from the code alone because the code looks symmetric and correct.

## Where LED 0 is, precisely

On the bottom edge, 12 LEDs in from the bottom-right corner, with the data running **towards** that
corner. An earlier note in `PROJECT_PLAN.md` said "~12 LEDs from the bottom-right corner", which is the
same fact stated loosely; this file is the precise version and should be preferred.

## If the strip is ever re-routed

Re-count and rewrite this table, then check the two derived things above: the left/right index groups,
and the edge-only ranges below. Nothing else in the codebase encodes the geometry, and nothing will warn
you — a wrong table produces lights that look plausible and are mirrored.

## The bottom edge, for the keyboard light

The run nearest the desk, and the only edge that is **two index runs**:

| | Indices | LEDs | Walked left to right |
|---|---|---|---|
| Bottom edge | `79–98` **and** `0–11` | 32 | `79, 80, … 98, 0, 1, … 11` |

The seam is why: the strip enters the frame 12 LEDs in from the bottom-right corner, so the two ends of the
data meet on the bottom edge rather than at a corner. Anything that treats the bottom as one range lights
20 of its 32 pixels and 12 pixels that are somewhere else entirely.

This is `wled::bottom_edge()`, which returns the indices in the physical left-to-right order above rather
than in index order, so a future sub-span of the bottom (the middle 60%, say) can slice it. It is what
`integration::keylight` — the keyboard light, backlog #63 — holds at a warm floor whatever else is driving
the strip. On a strip that is not 99 LEDs it returns nothing, the same refusal `led_region` makes.

Three other places in the code already encode this same fact — the bottom walk in `led_region`,
`BOTTOM_MID_SPLIT` for the stereo split, and a literal `(79..99).chain(0..12)` in an existing test — and
the keyboard light's tests assert agreement with all three, so a re-count that moves one has to move them
all.

**How well is "nearest the desk" actually established?** Better than it first looks, and still not by
looking at the bottom edge itself. Three pieces of evidence, only the last of which is a hand count:

1. The hand count in this file's first table.
2. The left/right split, read off the wall with hard-panned test tones — but that pins *sides*, not
   top-versus-bottom.
3. **The VU-meter measurement in the section below**, which does pin it: a quiet right channel lit indices
   **12-16** and a quiet left channel **74-78**, and both were observed *at the bottom of the screen*. The
   right edge starts at 12 because the bottom-right run ends at 11, so 12 sitting at the bottom is the same
   fact as `0–11` being along the bottom. That is an independent observation of the seam's position.

What has never been checked by eye is the bottom edge lit *on its own*. If the keyboard light turns out to
light the top edge, this whole table is inverted, the VU observation above was mis-recorded, and the fix
belongs here rather than in the feature.

## The two edges, for VU-style effects

For an effect that uses only the vertical edges (each one bouncing with its own channel):

| | Indices | LEDs | Bottom-to-top direction |
|---|---|---|---|
| Right edge | `12–29` | 18 | index increases **upward** (data goes up this side) |
| Left edge | `61–78` | 18 | index increases **downward** (data comes down this side) |

The two edges run in **opposite** directions, and that is the detail worth being careful about: a VU
meter that fills from the bottom must fill from index 12 upward on the right and from index 78 *downward*
on the left. Filling both from their low index would make one meter grow up and the other grow down —
which looks deliberate enough that it would be mistaken for a design choice rather than a bug.

Both edges are 18 LEDs, so the two meters have equal resolution. This is `orbitctl ambient mode edge`; the
other mode, `perimeter`, is the whole-strip split above. Measured on the live strip: a quiet left
channel lit indices 74-78 and a quiet right channel lit 12-16 — both at the bottom of the screen,
which is the direction check this section exists for.
