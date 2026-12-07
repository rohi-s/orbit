#!/usr/bin/env python3
"""Turn "the strip reacts way too much" into two numbers that move in opposite directions.

    tools/screen-smoothing-probe.py                 # synthetic walk + cut, both filters
    tools/screen-smoothing-probe.py --video clip.mp4
    tools/screen-smoothing-probe.py --sweep         # stiffness/damping taste table

## Why this exists rather than watching the wall

"Reacts too much" and "not real time" are the *same* measurement read in two directions, and a
change that fixes one by breaking the other looks like success if you only look at one. This tool
replays a single target stream — the 99 RGB values the daemon's reduction actually decides, tick by
tick — through both the old filter and the new one, so the only difference between the two columns
is the filter. Comparing two live runs cannot do that: the content differs, so the numbers differ
for reasons that have nothing to do with the smoothing.

Three numbers, and all three have to be read together:

  * **jitter** — mean |Δ| per channel between consecutive *sent* frames, in 0-255 counts, measured
    over the walking segment. This is the complaint. Lower is calmer.
  * **lag** — mean |output − target| over the same segment, in counts. This is the *cost* of
    lowering jitter, and it is the "not real time" complaint. A filter that flattens everything
    scores a perfect jitter and a terrible lag.
  * **rise** — ms to cross 90% of a hard black→bright cut. This is whether a real scene change still
    arrives promptly. A spring that absorbs jitter by being slow shows up here.

The failure mode to avoid is a big jitter win paid for entirely out of lag and rise. The point of
the spring is that it is not a trade along that one axis: it attenuates a *one-frame* excursion far
more than it attenuates a *sustained* move, because acceleration has to integrate twice before the
output goes anywhere. An exponential filter cannot tell those apart at all — it applies the same
fraction to both — which is exactly why lowering its coefficient made the mode feel laggy without
making it calm.
"""
import argparse
import importlib.util
import math
import os
import subprocess
import sys
import tempfile

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))

# The reduction is already mirrored, tested, and pinned from the Rust side; importing it means this
# tool cannot disagree with the daemon about what the *target* is, which is the one thing both
# filters have to share for the comparison to mean anything.
_spec = importlib.util.spec_from_file_location(
    "screen_color_probe", os.path.join(HERE, "screen-color-probe.py")
)
probe = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(probe)

LEDS = probe.LAYOUT_LEDS
GRAB_W, GRAB_H = probe.GRAB_W, probe.GRAB_H

# ── The daemon's two filters, mirrored ──────────────────────────────────────────────────────────
SCREEN_FPS = 20
TICK_MS = 1000.0 / SCREEN_FPS

# "Before": exponential blend plus a hard slew clamp, in 0-255 counts.
OLD_SMOOTH = 0.63
OLD_SLEW = 45.0

# "After": HyperHDR's InfiniteHybridRgbInterpolator defaults, read from the user's own
# ~/.config/HyperHDR/db/hyperhdr.db (every value was HyperHDR's shipped default).
STIFFNESS = 150.0
DAMPING = 26.0
SUBSTEP_MS = 20.0  # updateFrequency = 50 Hz — the rate the constants were tuned at
FINISH_THRESHOLD = 0.0013732906 / 10.0
VELOCITY_THRESHOLD = 0.0005


def old_filter(targets):
    """Exponential blend then slew clamp, per channel, in counts. `targets` is (T, LEDS, 3) uint8."""
    out = np.empty(targets.shape, dtype=np.uint8)
    sm = np.zeros((targets.shape[1], 3), dtype=np.float64)
    for t in range(targets.shape[0]):
        step = (targets[t].astype(np.float64) - sm) * OLD_SMOOTH
        sm += np.clip(step, -OLD_SLEW, OLD_SLEW)
        out[t] = np.round(sm).clip(0, 255).astype(np.uint8)
    return out


def spring_filter(targets, stiffness=STIFFNESS, damping=DAMPING, substep_ms=SUBSTEP_MS):
    """HyperHDR's HybridRgbInterpolator: semi-implicit Euler spring-damper on 0..1 nonlinear RGB.

    Ported from sources/infinite-color-engine/InfiniteHybridRgbInterpolator.cpp at tag
    v22.0.0.0beta2 (the exact build installed on this machine).
    """
    out = np.empty(targets.shape, dtype=np.uint8)
    cur = targets[0].astype(np.float64) / 255.0  # first frame seeds, as setTargetColors does
    vel = np.zeros_like(cur)
    n = max(1, int(math.ceil(TICK_MS / substep_ms)))
    dt = (TICK_MS / n) / 1000.0
    for t in range(targets.shape[0]):
        tgt = targets[t].astype(np.float64) / 255.0
        for _ in range(n):
            diff = tgt - cur
            # Per-LED (whole float3), not per-channel: maxelem over the vector, as the C++ does.
            done = (np.abs(diff).max(axis=1) < FINISH_THRESHOLD) & (
                np.abs(vel).max(axis=1) < VELOCITY_THRESHOLD
            )
            acc = stiffness * diff - damping * vel
            vel += acc * dt
            cur += vel * dt
            # Clamping kills the velocity on that channel — anti-windup, so a colour pinned at the
            # rail does not keep accumulating speed and then shoot off when the target releases.
            at_rail = (cur < 0.0) | (cur > 1.0)
            vel[at_rail] = 0.0
            np.clip(cur, 0.0, 1.0, out=cur)
            cur[done] = tgt[done]
            vel[done] = 0.0
        out[t] = np.round(cur * 255.0).clip(0, 255).astype(np.uint8)
    return out


# ── Content with the failure mode in it ─────────────────────────────────────────────────────────
def synthetic_frames(ticks=200, seed=7):
    """A dark subject walking across a multicoloured background, then a hard cut to bright.

    This is the user's own description turned into pixels: vertical colour bands so that every LED's
    band sees a *different* colour, and a subject wide enough to cover two or three bands at a time
    so each LED's average swings as it passes. The bob and the noise are what make the target stream
    jitter between consecutive ticks rather than ramp smoothly — that jitter is the complaint.

    Returns (frames uint8 (T, GRAB_H, GRAB_W, 3), cut_tick).
    """
    rng = np.random.default_rng(seed)
    bands = np.array(
        [
            (200, 40, 40), (40, 180, 60), (50, 60, 210), (220, 190, 40),
            (200, 60, 190), (40, 200, 200), (240, 130, 30), (120, 60, 200),
        ],
        dtype=np.float64,
    )
    cut = ticks * 3 // 4
    frames = np.empty((ticks, GRAB_H, GRAB_W, 3), dtype=np.uint8)
    for t in range(ticks):
        if t >= cut:
            # A genuine scene change: full-frame bright. This is what must still arrive promptly.
            f = np.full((GRAB_H, GRAB_W, 3), 235.0)
        else:
            # The background *pans*, which is what a real camera move does and what makes every
            # LED's band see a new colour every tick rather than a static one. A still background
            # with only a subject moving across it understates the problem badly: it leaves most of
            # the 99 LEDs looking at a constant colour, and their zero contribution drags the mean
            # jitter down to something the complaint would never be made about.
            pan = t * 1.7
            f = np.empty((GRAB_H, GRAB_W, 3), dtype=np.float64)
            for x in range(GRAB_W):
                f[:, x] = bands[int(x + pan) % GRAB_W * len(bands) // GRAB_W]
            f *= np.linspace(0.55, 1.0, GRAB_H)[:, None, None]
            # Global exposure breathing: an auto-exposure hunting is a real and very visible source
            # of whole-strip jitter, and it is coherent across all 99 LEDs rather than averaging out.
            f *= 1.0 + 0.10 * math.sin(t * 1.3)
            # Subject: wide enough to cover two or three colour bands, walking and bobbing.
            cx = int(6 + (GRAB_W - 12) * (t / max(1, cut - 1)))
            bob = int(3 * math.sin(t * 0.9))
            x0, x1 = max(0, cx - 7), min(GRAB_W, cx + 8)
            y0, y1 = max(0, 4 + bob), min(GRAB_H, GRAB_H - 2 + bob)
            f[y0:y1, x0:x1] *= 0.18  # dark silhouette
            f += rng.normal(0.0, 3.0, f.shape)  # capture/compression noise
        frames[t] = np.round(f).clip(0, 255).astype(np.uint8)
    return frames, cut


def video_frames(path, ticks, start=0.0):
    """Decode `ticks` frames at SCREEN_FPS straight to the daemon's grab size."""
    with tempfile.TemporaryDirectory() as td:
        raw = os.path.join(td, "f.rgb")
        subprocess.run(
            ["ffmpeg", "-v", "error", "-ss", str(start), "-i", path,
             "-vf", f"fps={SCREEN_FPS},scale={GRAB_W}:{GRAB_H}",
             "-frames:v", str(ticks), "-f", "rawvideo", "-pix_fmt", "rgb24", raw],
            check=True,
        )
        a = np.fromfile(raw, dtype=np.uint8)
    n = a.size // (GRAB_W * GRAB_H * 3)
    return a[: n * GRAB_W * GRAB_H * 3].reshape(n, GRAB_H, GRAB_W, 3), None


def reduce_to_leds(frames):
    """Every frame through the daemon's reduction — the target stream both filters chase."""
    regions = [probe.led_region(i, GRAB_W, GRAB_H, probe.VERT_DEPTH_PCT) for i in range(LEDS)]
    out = np.empty((frames.shape[0], LEDS, 3), dtype=np.uint8)
    for t, fr in enumerate(frames):
        for i, (x0, y0, x1, y1) in enumerate(regions):
            out[t, i] = probe.reduce_linear(
                fr[y0:y1, x0:x1], gamma=probe.GAMMA, floor=probe.BACKLIGHT_FLOOR
            )
    return out


# ── Metrics ─────────────────────────────────────────────────────────────────────────────────────
def jitter(sent, lo, hi):
    """Mean and sd of per-channel |Δ| between consecutive sent frames, in counts."""
    d = np.abs(np.diff(sent[lo:hi].astype(np.float64), axis=0))
    return d.mean(), d.std()


def lag(sent, targets, lo, hi):
    """Mean |output − target| in counts.

    Read this with care: it is *not* purely lag. Against a target that is itself jittering by 17
    counts a tick, any filter that smooths at all must deviate from it — that deviation is the whole
    point. So a higher number here is partly the jitter rejection being paid for and partly real
    delay, and the two cannot be separated from this statistic alone. `phase_ms` below is the honest
    responsiveness number; this one is kept because it bounds how far from the picture the strip can
    ever be, which is worth knowing even if it over-attributes.
    """
    return np.abs(sent[lo:hi].astype(np.float64) - targets[lo:hi].astype(np.float64)).mean()


def phase_ms(sent, targets, lo, hi, max_shift=20):
    """True delay: the shift, in ms, that best aligns the output's mean level with the target's.

    This is the "not real time" complaint measured properly. Deviation from a noisy target conflates
    delay with noise rejection; a cross-correlation peak does not, because shifting the signal cannot
    change how noisy it is — only how well it lines up in *time*.
    """
    a = sent[lo:hi].astype(np.float64).mean(axis=(1, 2))
    b = targets[lo:hi].astype(np.float64).mean(axis=(1, 2))
    a = a - a.mean()
    b = b - b.mean()
    if a.std() < 1e-9 or b.std() < 1e-9:
        return float("nan")
    best, best_k = -2.0, 0
    for k in range(max_shift + 1):
        # Output shifted *back* by k against the target: positive k means the output trails.
        x, y = a[k:], b[: len(b) - k] if k else b
        c = float(np.corrcoef(x, y)[0, 1])
        if c > best:
            best, best_k = c, k
    return best_k * TICK_MS


def rise_ms(sent, targets, cut, pct=0.90):
    """Ms after a cut before the mean level crosses `pct` of the way to its new value."""
    before = sent[cut - 1].astype(np.float64).mean()
    after = targets[cut:].astype(np.float64).mean(axis=(1, 2))[-1]
    if abs(after - before) < 1.0:
        return float("nan")
    want = before + (after - before) * pct
    lvl = sent[cut:].astype(np.float64).mean(axis=(1, 2))
    hit = np.nonzero((lvl >= want) if after > before else (lvl <= want))[0]
    return float(hit[0] + 1) * TICK_MS if hit.size else float("nan")


def report(name, sent, targets, walk, cut):
    jm, js = jitter(sent, *walk)
    lg = lag(sent, targets, *walk)
    rs = rise_ms(sent, targets, cut) if cut else float("nan")
    print(f"  {name:<28} {jm:7.2f} {js:7.2f} {lg:8.2f} {rs:8.0f}")
    return jm, js, lg, rs


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--video", help="clip to measure instead of the synthetic walk")
    ap.add_argument("--ticks", type=int, default=200)
    ap.add_argument("--start", type=float, default=0.0)
    ap.add_argument("--sweep", action="store_true", help="stiffness/damping taste table")
    args = ap.parse_args()

    if args.video:
        frames, cut = video_frames(args.video, args.ticks, args.start)
        # A real clip has no known cut, so append a synthetic one to keep the rise column honest.
        cut = frames.shape[0]
        bright = np.full((args.ticks // 4, GRAB_H, GRAB_W, 3), 235, dtype=np.uint8)
        frames = np.concatenate([frames, bright])
        src = f"{os.path.basename(args.video)} @ {args.start}s"
    else:
        frames, cut = synthetic_frames(args.ticks)
        src = "synthetic walk (dark subject, 8 colour bands)"

    targets = reduce_to_leds(frames)
    walk = (2, cut)  # skip the seeding tick

    tj = np.abs(np.diff(targets[walk[0]:walk[1]].astype(np.float64), axis=0)).mean()
    print(f"\ncontent : {src}")
    print(f"ticks   : {frames.shape[0]} at {SCREEN_FPS} fps, cut at tick {cut}")
    print(f"target  : raw target jitter {tj:.2f} counts/tick — what the filters have to absorb\n")
    print(f"  {'filter':<28} {'jitter':>7} {'sd':>7} {'lag':>8} {'rise90':>8}")
    print(f"  {'':<28} {'counts':>7} {'':>7} {'counts':>8} {'ms':>8}")
    print("  " + "-" * 60)

    report("none (raw target)", targets, targets, walk, cut)
    old = report("old: exp 0.63 + slew 45", old_filter(targets), targets, walk, cut)
    new = report("new: spring 150/26 @50Hz", spring_filter(targets), targets, walk, cut)
    # Does the slew clamp still earn its place on top of the spring? Same spring, clamp added.
    sp = spring_filter(targets)
    clamped = np.empty_like(sp)
    prev = sp[0].astype(np.float64)
    clamped[0] = sp[0]
    for t in range(1, sp.shape[0]):
        step = np.clip(sp[t].astype(np.float64) - prev, -OLD_SLEW, OLD_SLEW)
        prev = prev + step
        clamped[t] = np.round(prev).clip(0, 255)
    report("new + slew 45 (redundant?)", clamped, targets, walk, cut)
    print()

    # Does the clamp ever bind? A clamp that never engages is not a safety net, it is dead code that
    # future readers have to reason about. Measured over the whole run, cut included — the cut is the
    # only place a 45-count step is even plausible.
    ostep = np.abs(np.diff(old_filter(targets).astype(np.float64), axis=0))
    sstep = np.abs(np.diff(sp.astype(np.float64), axis=0))
    print(f"  largest single-tick step, any channel: old {ostep.max():.0f} counts, "
          f"spring {sstep.max():.0f} counts (clamp is {OLD_SLEW:.0f})")
    print(f"  channel-ticks the clamp would bind on the spring: "
          f"{int((sstep > OLD_SLEW).sum())} of {sstep.size}")
    print(f"  jitter {old[0]:.2f} -> {new[0]:.2f} counts "
          f"({100 * (1 - new[0] / old[0]):.0f}% calmer), "
          f"lag {old[2]:.2f} -> {new[2]:.2f}, rise {old[3]:.0f} -> {new[3]:.0f} ms")

    if args.sweep:
        print("\n  stiffness/damping sweep (zeta = damping / 2*sqrt(stiffness))")
        print(f"  {'k':>5} {'c':>5} {'zeta':>6} {'jitter':>8} {'lag':>8} {'rise90':>8}")
        print("  " + "-" * 50)
        for k in (100.0, 150.0, 200.0, 300.0):
            for c in (20.0, 26.0, 34.0):
                s = spring_filter(targets, k, c)
                jm, _ = jitter(s, *walk)
                print(f"  {k:5.0f} {c:5.0f} {c / (2 * math.sqrt(k)):6.2f} {jm:8.2f} "
                      f"{lag(s, targets, *walk):8.2f} {rise_ms(s, targets, cut):8.0f}")

    # A single one-tick spike is the cleanest possible statement of the difference in *shape*.
    print("\n  one-tick impulse (target jumps 255 for a single tick, then back):")
    imp = np.zeros((12, 1, 3), dtype=np.uint8)
    imp[5] = 255
    o = old_filter(imp)[:, 0, 0].astype(int)
    s = spring_filter(imp)[:, 0, 0].astype(int)
    print(f"    old   : {list(o)}  peak {o.max()}")
    print(f"    spring: {list(s)}  peak {s.max()}")
    print(f"    a single stray frame moves the strip {o.max()}/{max(1, s.max())} = "
          f"{o.max() / max(1, s.max()):.1f}x further under the old filter\n")


if __name__ == "__main__":
    main()
