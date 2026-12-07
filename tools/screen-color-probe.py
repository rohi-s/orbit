#!/usr/bin/env python3
"""Measure what the screen-following mapping *decides*, so "not rich enough" becomes a number.

    tools/screen-color-probe.py --live
    tools/screen-color-probe.py --image /path/to/test.png
    tools/screen-color-probe.py --video /path/to/clip.mp4 --at 42
    tools/screen-color-probe.py --synthetic

Why this exists rather than an eyeball: colour richness is the one property of this feature that
cannot be reviewed by reading the code and cannot be argued about usefully in words. The daemon
reduces a 96x54 grid to 99 RGB values; this reproduces that reduction in Python for both the old
and the new arithmetic, against the *same* source frame, and prints saturation and value for each.
A claim about richness that is not accompanied by two numbers from this tool is a guess.

## The three columns, and which one is the truth

  * **srgb-mean** is what `ScreenGrid::mean` did: the arithmetic mean of the gamma-encoded 8-bit
    cells. It is the reference for "before".
  * **linear** is the mean taken in linear light — decode sRGB, average, re-encode. This is not a
    tasteful alternative to the first one, it is the *physically correct* average of the light the
    screen region is emitting, and it is what HyperHDR's `ImageColorAveraging` does. Averaging
    gamma-encoded values answers a question nobody asked.
  * **linear+gamma** adds HyperHDR's user gamma of 1.5, applied to the re-encoded value exactly as
    `InfiniteProcessing::applyyAllProcessingSteps` orders it. This is the daemon's new output.

`truth` is computed from the *full-resolution* source rather than the 96x54 grid, so it also
answers the separate question of whether the downsample loses anything.

## Reading the numbers

Saturation and value are HSV, 0..1. For bias lighting the interesting failure is a *low* value or
a *low* saturation where the screen region actually contains something vivid — a region that is a
bright saturated object on a dark background. Watch the `dark-fraction` column: the higher it is,
the further the sRGB mean falls behind, because black contributes nothing in linear light but
drags an sRGB mean down proportionally.
"""
import argparse
import colorsys
import os
import subprocess
import sys
import tempfile

import numpy as np
from PIL import Image

# ── The daemon's constants, mirrored ────────────────────────────────────────────────────────────
# Kept as literals rather than parsed out of the Rust: a parser would be another thing to be wrong,
# and `the_probe_constants_match_this_module` in wled.rs pins these from the other side.
GRAB_W, GRAB_H = 96, 54
BOTTOM_RIGHT_RUN, RIGHT_EDGE_LEN, TOP_LEN, LEFT_EDGE_LEN, BOTTOM_LEFT_RUN = 12, 18, 31, 18, 20
LAYOUT_LEDS = BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN + TOP_LEN + LEFT_EDGE_LEN + BOTTOM_LEFT_RUN

# HyperHDR's own tuned values, read out of ~/.config/HyperHDR/db/hyperhdr.db on this machine:
# ledConfig.classic.hdepth = 15, ledConfig.classic.vdepth = 5, color.channelAdjustment[0].gamma = 1.5,
# backlightThreshold = 0.0039 with backlightColored = true.
HORIZ_DEPTH_PCT = 15  # top/bottom bands, percent of frame height
VERT_DEPTH_PCT = 5    # left/right bands, percent of frame width
OLD_DEPTH_PCT = 15    # what Orbit used for *both* axes before this change
GAMMA = 1.5
BACKLIGHT_FLOOR = 0.0039


def split(length, parts, k):
    """`wled.rs::split` — multiply-then-divide so the parts tile exactly, min one cell wide."""
    if parts == 0 or length == 0:
        return (0, 0)
    k = min(k, parts - 1)
    a = min(k * length // parts, length - 1)
    b = min(max((k + 1) * length // parts, a + 1), length)
    return (a, b)


def led_region(i, w, h, vert_depth_pct):
    """`wled.rs::led_region`. Returns (x0, y0, x1, y1), y1/x1 exclusive, row 0 at the top."""
    band_v = max(h * HORIZ_DEPTH_PCT // 100, 1)
    band_h = max(w * vert_depth_pct // 100, 1)
    right_start = BOTTOM_RIGHT_RUN
    top_start = BOTTOM_RIGHT_RUN + RIGHT_EDGE_LEN
    left_start = top_start + TOP_LEN
    bottom_left_start = left_start + LEFT_EDGE_LEN
    bottom_len = BOTTOM_LEFT_RUN + BOTTOM_RIGHT_RUN

    if i < right_start or i >= bottom_left_start:
        pos = (i - bottom_left_start) if i >= bottom_left_start else (BOTTOM_LEFT_RUN + i)
        x0, x1 = split(w, bottom_len, pos)
        return (x0, h - band_v, x1, h)
    if i < top_start:
        a, b = split(h, RIGHT_EDGE_LEN, i - right_start)
        return (w - band_h, h - b, w, h - a)
    if i < left_start:
        x0, x1 = split(w, TOP_LEN, (top_start + TOP_LEN - 1) - i)
        return (x0, 0, x1, band_v)
    a, b = split(h, LEFT_EDGE_LEN, (left_start + LEFT_EDGE_LEN - 1) - i)
    return (0, h - b, band_h, h - a)


# ── The three reductions ────────────────────────────────────────────────────────────────────────
def srgb_to_linear(a):
    a = a.astype(np.float64) / 255.0
    return np.where(a <= 0.04045, a / 12.92, ((a + 0.055) / 1.055) ** 2.4)


def linear_to_srgb(a):
    a = np.clip(a, 0.0, 1.0)
    return np.where(a <= 0.0031308, a * 12.92, 1.055 * a ** (1 / 2.4) - 0.055)


def reduce_srgb_mean(block):
    """The old arithmetic: mean of the gamma-encoded bytes, truncated as the u32 division did."""
    return np.floor(block.reshape(-1, 3).astype(np.float64).mean(axis=0)).astype(np.uint8)


def reduce_linear(block, gamma=None, floor=None):
    """Mean in linear light, re-encoded. `gamma` and `floor` replicate HyperHDR's later steps.

    The floor is applied to the colour as a whole, not per channel — see `BACKLIGHT_FLOOR` in
    `wled.rs` for why the daemon takes HyperHDR's uncoloured branch. Per-channel would turn pure red
    into (255, 1, 1) and cost the "a pure colour stays pure" invariant for no visible gain.
    """
    lin = srgb_to_linear(block.reshape(-1, 3)).mean(axis=0)
    out = linear_to_srgb(lin)
    if gamma is not None:
        out = out ** gamma
    if floor is not None and out.mean() < floor:
        out = np.full(3, floor)
    return np.round(out * 255.0).clip(0, 255).astype(np.uint8)


def box_downsample(img, w, h):
    """True area average to w x h — the ground truth `videoscale method=4` approximates."""
    a = np.asarray(img.convert("RGB"), dtype=np.float64)
    sh, sw = a.shape[0], a.shape[1]
    ys = (np.arange(h + 1) * sh // h)
    xs = (np.arange(w + 1) * sw // w)
    out = np.empty((h, w, 3))
    for j in range(h):
        for i in range(w):
            out[j, i] = a[ys[j]:ys[j + 1], xs[i]:xs[i + 1]].reshape(-1, 3).mean(axis=0)
    return np.round(out).clip(0, 255).astype(np.uint8)


def hsv(px):
    r, g, b = (int(c) / 255.0 for c in px)
    h, s, v = colorsys.rgb_to_hsv(r, g, b)
    return s, v


def stats(frame):
    """Four numbers, because HSV saturation alone is a trap here.

    HSV saturation is `1 - min/max`, so it says a region is *fully* saturated whether it reads
    (255,0,0) or (8,0,0). A pure-red region averaged down to near-black scores 1.0 and looks like
    nothing on a wall. Chroma — `(max - min)/255` — is the one that tracks what the LED actually
    emits, and it is the number to quote when arguing about richness.

    `spread` is the standard deviation of value across all 99 LEDs. It is the direct measure of
    "washed out": a strip whose every LED settled on the same murky mid-tone has a low spread
    regardless of how each individual LED scores.
    """
    a = np.array(frame, dtype=np.float64)
    sat = float(np.mean([hsv(p)[0] for p in frame]))
    val = float(np.mean([hsv(p)[1] for p in frame]))
    chroma = float(np.mean((a.max(axis=1) - a.min(axis=1)) / 255.0))
    spread = float(np.std(a.max(axis=1) / 255.0))
    return sat, val, chroma, spread


def analyse(name, img, send=None):
    grid = box_downsample(img, GRAB_W, GRAB_H)
    full = np.asarray(img.convert("RGB"), dtype=np.uint8)
    fh, fw = full.shape[0], full.shape[1]

    old, new, lin_only, truth = [], [], [], []
    dark_fracs = []
    for i in range(LAYOUT_LEDS):
        x0, y0, x1, y1 = led_region(i, GRAB_W, GRAB_H, OLD_DEPTH_PCT)
        old.append(reduce_srgb_mean(grid[y0:y1, x0:x1]))

        x0, y0, x1, y1 = led_region(i, GRAB_W, GRAB_H, VERT_DEPTH_PCT)
        block = grid[y0:y1, x0:x1]
        new.append(reduce_linear(block, GAMMA, BACKLIGHT_FLOOR))
        lin_only.append(reduce_linear(block))
        flat = block.reshape(-1, 3)
        dark_fracs.append(float((flat.max(axis=1) < 16).mean()))

        # Truth from the full-resolution source, same geometry, no grid in the way.
        fx0, fy0, fx1, fy1 = led_region(i, fw, fh, VERT_DEPTH_PCT)
        truth.append(reduce_linear(full[fy0:fy1, fx0:fx1]))

    print(f"\n=== {name} ===  source {fw}x{fh}, grid {GRAB_W}x{GRAB_H}, "
          f"dark cells (max<16) {np.mean(dark_fracs) * 100:.1f}% of region area")
    print(f"{'reduction':<24}{'hsv-sat':>8}{'value':>8}{'chroma':>8}{'spread':>8}"
          f"{'d(chroma)':>11}{'d(spread)':>11}")
    base = stats(old)
    for label, frame in (("srgb-mean (before)", old), ("linear only", lin_only),
                         ("linear+gamma (after)", new), ("truth (full-res linear)", truth)):
        s, v, c, sp = stats(frame)
        first = label.startswith("srgb")
        dc = "" if first else f"{(c - base[2]) / max(base[2], 1e-9) * 100:>+10.1f}%"
        ds = "" if first else f"{(sp - base[3]) / max(base[3], 1e-9) * 100:>+10.1f}%"
        print(f"{label:<24}{s:>8.3f}{v:>8.3f}{c:>8.3f}{sp:>8.3f}{dc:>11}{ds:>11}")

    # Where the grid itself loses information: new-vs-truth is the downsample's own error.
    err = np.abs(np.array(new, dtype=int) - np.array(
        [reduce_linear(np.array([t]), GAMMA, BACKLIGHT_FLOOR) for t in truth], dtype=int))
    print(f"grid vs full-res, per-channel abs error: mean {err.mean():.1f}, max {err.max()}")

    if send:
        ab_on_strip(send, old, new)
    return old, new


def _packet(frame):
    """Protocol 2 (DRGB) with a 2 s timeout byte, exactly as `wled.rs` builds it."""
    return bytes([2, 2]) + b"".join(bytes(int(c) for c in p) for p in frame)


def send_frame(host, frame, seconds=2.0):
    """Push the frame to the strip so the change can be seen, not just read.

    UDP and fire-and-forget: this strip's Wi-Fi stalls about one request in three and there is
    nothing to wait for. Resent at 20 fps for `seconds` because WLED — and Orbit Node with it —
    reverts to its own effect two seconds after the last realtime packet, so a single datagram is a
    flicker rather than a look.

    **Stop the daemon's ambient engine first** (`orbitctl ambient off`). Realtime UDP is
    last-writer-wins, so two senders at 20 fps produce a strobing average of both and measure
    nothing.
    """
    import socket
    import time
    pkt = _packet(frame)
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        sock.sendto(pkt, (host, 21324))
        time.sleep(0.05)


def ab_on_strip(host, old, new, seconds=5.0, rounds=2):
    """Alternate the two reductions on the real strip, announcing which is showing.

    The only honest way to settle a subjective question: same source frame, same geometry, same
    strip, seconds apart. Printing the label before each leg matters — an A/B where the observer
    cannot tell which leg is which measures expectation, not colour.
    """
    for r in range(rounds):
        for label, frame in (("BEFORE (srgb-mean)", old), ("AFTER (linear+gamma)", new)):
            a = np.array(frame, dtype=np.float64)
            print(f"  round {r + 1}: {label:<22} "
                  f"mean rgb {tuple(int(v) for v in a.mean(axis=0))}, "
                  f"chroma {np.mean((a.max(axis=1) - a.min(axis=1)) / 255.0):.3f}",
                  flush=True)
            send_frame(host, frame, seconds)


def synthetic():
    """The cases that separate the reductions, each one a thing that actually happens on screen."""
    out = []

    def img(a):
        return Image.fromarray(a.astype(np.uint8), "RGB")

    a = np.zeros((1080, 1920, 3), np.uint8)
    a[:, :] = (255, 0, 0)
    out.append(("solid pure red", img(a)))

    # A saturated object on a dark background — the case a mean is worst at, and it has to *touch*
    # an edge band or no LED region sees it at all. The first version of this test put the object in
    # the middle of the screen and measured nothing: every reduction scored an identical 0.000
    # saturation, because a 15%-deep band never reaches the centre. That is worth keeping as a
    # warning, since it is the obvious way to write this test and it is silently useless.
    a = np.full((1080, 1920, 3), 8, np.uint8)
    a[300:780, 0:260] = (255, 40, 40)     # a red panel down the left edge
    a[0:150, 700:1300] = (40, 80, 255)    # a blue banner across the top
    out.append(("saturated panels at the edges, near-black elsewhere", img(a)))

    # 2.39:1 letterbox over 16:9 — 100% of the top and bottom band is pure black.
    a = np.zeros((1080, 1920, 3), np.uint8)
    a[314:766] = (200, 60, 40)
    out.append(("2.39:1 letterbox, warm content", img(a)))

    # SMPTE-ish vertical bars, the standard saturation reference.
    bars = [(192, 192, 192), (192, 192, 0), (0, 192, 192), (0, 192, 0),
            (192, 0, 192), (192, 0, 0), (0, 0, 192), (0, 0, 0)]
    a = np.zeros((1080, 1920, 3), np.uint8)
    for k, c in enumerate(bars):
        a[:, k * 240:(k + 1) * 240] = c
    out.append(("colour bars", img(a)))
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--live", action="store_true", help="grab the screen via tools/grab-region.py")
    ap.add_argument("--image")
    ap.add_argument("--video")
    ap.add_argument("--at", type=float, default=30.0, help="video timestamp in seconds")
    ap.add_argument("--synthetic", action="store_true")
    ap.add_argument("--send", metavar="HOST", help="also push the new frame to a strip")
    args = ap.parse_args()

    cases = []
    if args.synthetic or not (args.live or args.image or args.video):
        cases += synthetic()
    if args.live:
        here = os.path.dirname(os.path.abspath(__file__))
        with tempfile.NamedTemporaryFile(suffix=".png", delete=False) as f:
            path = f.name
        subprocess.run([sys.executable, os.path.join(here, "grab-region.py"),
                        "0", "0", "1920", "1080", path], check=True,
                       stdout=subprocess.DEVNULL)
        cases.append(("live screen", Image.open(path)))
    if args.image:
        cases.append((os.path.basename(args.image), Image.open(args.image)))
    if args.video:
        with tempfile.NamedTemporaryFile(suffix=".png", delete=False) as f:
            path = f.name
        subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-ss", str(args.at),
                        "-i", args.video, "-frames:v", "1", path], check=True)
        cases.append((f"{os.path.basename(args.video)} @{args.at}s", Image.open(path)))

    for name, im in cases:
        analyse(name, im, send=args.send)


if __name__ == "__main__":
    main()
