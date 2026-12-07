#!/usr/bin/env python3
"""Measure whether a Mutter screencast's *pixels change*, not whether frames arrive.

    tools/capture-diff.py --method area    --rect 0,0,1920,1080 --seconds 6
    tools/capture-diff.py --method monitor --connector HDMI-1    --seconds 6
    tools/capture-diff.py --method monitor --connector HDMI-1 --seconds 8 --drag 960,300

Why this exists rather than another frame counter
-------------------------------------------------
Two investigations of the drag freeze measured the frame *rate* during a drag, saw ~30 fps
and declared the capture healthy. **A frozen buffer delivered on time still counts as
30 fps.** `orbitctl ambient status` cannot see the fault either: `frames` counts ticks and
`grabbed` counts arrivals, and both stay perfectly healthy while the picture is stale (see
`docs/GOTCHAS.md`). So this tool reports, per frame:

  * a hash of the **whole** buffer, so "identical to the previous frame" is a fact and not
    an impression drawn from four band averages;
  * the four LED bands (15% of height top/bottom, 5% of width left/right — the geometry
    `tools/screen-color-probe.py` and `ambient.rs` use), so a change can be attributed;
  * the largest run of consecutive byte-identical frames and how long it lasted, which is
    the single number that answers "did the strip have anything to follow?".

Both capture methods are here on purpose. `RecordArea` and `RecordMonitor` reach Mutter
through different stream sources with different frame triggers
(`meta-stream-source-area.c` vs `meta-stream-source-monitor.c`), and comparing them needs
one harness — running two different scripts invites the two runs to differ in something
other than the method.

`--drag` drives the drag through **`org.gnome.Mutter.RemoteDesktop`**, not `xdotool`.
That matters: on Wayland `xdotool` can only reach XWayland clients, so a scripted
`xdotool` drag never entered Mutter's window-drag path at all and did not reproduce the
fault — which was read as "the fault is not real" rather than "the drag was not a drag".
RemoteDesktop injection enters at the compositor's own virtual input device, so Mutter
starts a genuine `MetaWindowDrag`, the same as a hand on the mouse.

Traps already paid for, all still live:

  * **Never put `framerate` in the caps.** It must stay variable (0/1) or negotiation fails
    with `not-negotiated (-4)` and the error names the wrong element.
  * **`RecordArea` coordinates are logical pixels**; buffers arrive in device pixels. This
    desk currently runs one 1920x1080 logical monitor at scale 1.0 so they coincide, but
    they do not on the 1.25-scaled laptop panel.
  * **Absolute pointer motion needs an associated ScreenCast session** and that session
    must *not* be started directly — starting the RemoteDesktop session starts it. See the
    module comment in `daemon/src/stream/input.rs`.
"""
import argparse
import hashlib
import sys
import threading
import time

import numpy as np
import gi

gi.require_version("Gst", "1.0")
gi.require_version("GstApp", "1.0")
# GstApp is imported for its side effect: without it `appsink` comes back as a plain
# GstElement and `try_pull_sample` does not exist on it.
from gi.repository import Gio, GLib, Gst, GstApp  # noqa: E402,F401

SC = "org.gnome.Mutter.ScreenCast"
SC_PATH = "/org/gnome/Mutter/ScreenCast"
RD = "org.gnome.Mutter.RemoteDesktop"
RD_PATH = "/org/gnome/Mutter/RemoteDesktop"

BTN_LEFT = 0x110

# Same band geometry as tools/screen-color-probe.py, so numbers from the two are comparable.
HORIZ_DEPTH_PCT = 15
VERT_DEPTH_PCT = 5


def bus():
    return Gio.bus_get_sync(Gio.BusType.SESSION, None)


def call(b, path, iface, method, params=None, dest=SC, timeout=8000):
    return b.call_sync(dest, path, iface, method, params, None,
                       Gio.DBusCallFlags.NONE, timeout, None)


# ---------------------------------------------------------------- capture session

def open_capture(b, method, rect, connector, cursor_mode):
    """Create and start a ScreenCast session; return (session_path, node_id).

    The signal subscription is established before `Start`, because Mutter emits
    `PipeWireStreamAdded` as part of starting and subscribing afterwards is a race that
    loses whenever the machine is busy — and it loses as a *timeout*, which reads like
    Mutter not answering rather than like a missed signal.
    """
    sess = call(b, SC_PATH, SC, "CreateSession",
                GLib.Variant("(a{sv})", ({},))).unpack()[0]
    props = {"cursor-mode": GLib.Variant("u", cursor_mode)}
    if method == "area":
        x, y, w, h = rect
        stream = call(b, sess, f"{SC}.Session", "RecordArea",
                      GLib.Variant("(iiiia{sv})", (x, y, w, h, props))).unpack()[0]
    elif method == "monitor":
        stream = call(b, sess, f"{SC}.Session", "RecordMonitor",
                      GLib.Variant("(sa{sv})", (connector, props))).unpack()[0]
    else:
        raise SystemExit(f"unknown method {method!r}")

    got = {"id": None}
    loop = GLib.MainLoop()
    b.signal_subscribe(None, f"{SC}.Stream", "PipeWireStreamAdded", stream, None,
                       Gio.DBusSignalFlags.NONE,
                       lambda *a: (got.__setitem__("id", a[5].unpack()[0]), loop.quit()))
    call(b, sess, f"{SC}.Session", "Start")
    GLib.timeout_add_seconds(10, lambda: (loop.quit(), False)[1])
    loop.run()
    if got["id"] is None:
        raise SystemExit("Mutter did not emit PipeWireStreamAdded within 10s. "
                         "For a monitor target check the connector name — RecordMonitor "
                         "accepts a wrong one and then simply never produces a stream.")
    return sess, got["id"]


# ---------------------------------------------------------------- synthetic drag

class Pointer:
    """Absolute pointer control through Mutter RemoteDesktop.

    Absolute coordinates need a ScreenCast stream to be meaningful, so this creates one
    with `remote-desktop-session-id` set and never consumes it. An unconsumed stream costs
    nothing — Mutter only enables the stream source once a PipeWire consumer connects — but
    it does light GNOME's screen-sharing indicator for as long as it exists.
    """

    def __init__(self, b, connector):
        self.b = b
        res = call(b, RD_PATH, RD, "CreateSession", None, dest=RD).unpack()[0]
        self.session = res
        sid = b.call_sync(RD, self.session, "org.freedesktop.DBus.Properties", "Get",
                          GLib.Variant("(ss)", (f"{RD}.Session", "SessionId")),
                          None, Gio.DBusCallFlags.NONE, 5000, None).unpack()[0]
        sc_sess = call(b, SC_PATH, SC, "CreateSession",
                       GLib.Variant("(a{sv})",
                                    ({"remote-desktop-session-id":
                                      GLib.Variant("s", sid)},))).unpack()[0]
        self.stream = call(b, sc_sess, f"{SC}.Session", "RecordMonitor",
                           GLib.Variant("(sa{sv})",
                                        (connector,
                                         {"cursor-mode": GLib.Variant("u", 0)}))).unpack()[0]
        # Only the RemoteDesktop session is started. Starting the associated ScreenCast
        # session directly is refused with "Must be started from remote desktop session",
        # which does not hint that the fix is to do less.
        call(b, self.session, f"{RD}.Session", "Start", dest=RD)

    def move(self, x, y):
        call(self.b, self.session, f"{RD}.Session", "NotifyPointerMotionAbsolute",
             # (sdd), not (odd): Mutter takes the stream path as a plain string here,
             # and an object-path variant is refused with a type-mismatch that names both
             # signatures — the one useful D-Bus error in this whole file.
             GLib.Variant("(sdd)", (self.stream, float(x), float(y))), dest=RD)

    def button(self, pressed, code=BTN_LEFT):
        call(self.b, self.session, f"{RD}.Session", "NotifyPointerButton",
             GLib.Variant("(ib)", (code, pressed)), dest=RD)

    def stop(self):
        try:
            call(self.b, self.session, f"{RD}.Session", "Stop", dest=RD)
        except Exception:
            pass


def run_drag(b, connector, start, marks, hold=0.4, travel=560, steps=56, dwell=0.03):
    """Press at `start`, sweep right then left, release. Appends marks with wall times."""
    p = Pointer(b, connector)
    try:
        x0, y0 = start
        p.move(x0, y0)
        time.sleep(hold)
        marks.append(("press", time.monotonic()))
        p.button(True)
        time.sleep(0.1)
        marks.append(("drag-start", time.monotonic()))
        for i in range(steps):
            p.move(x0 + travel * (i + 1) / steps, y0)
            time.sleep(dwell)
        for i in range(steps):
            p.move(x0 + travel * (steps - i - 1) / steps, y0)
            time.sleep(dwell)
        marks.append(("drag-end", time.monotonic()))
        p.button(False)
        marks.append(("release", time.monotonic()))
        time.sleep(0.6)
    finally:
        p.stop()


# ---------------------------------------------------------------- band arithmetic

def band_means(a):
    """(top, bottom, left, right) mean RGB of an (h, w, 4) RGBx array.

    Subsampled 4x in both axes: 16x less arithmetic, and the quantity being compared is a
    mean over tens of thousands of pixels either way. A *hash* of the full buffer is what
    decides identity, so nothing is being hidden by the subsample.
    """
    h, w, _ = a.shape
    bv = max(h * HORIZ_DEPTH_PCT // 100, 1)
    bh = max(w * VERT_DEPTH_PCT // 100, 1)
    out = []
    for sl in ((slice(0, bv), slice(None)),
               (slice(h - bv, h), slice(None)),
               (slice(None), slice(0, bh)),
               (slice(None), slice(w - bh, w))):
        band = a[sl[0], sl[1], :3][::4, ::4]
        out.append(tuple(int(round(v)) for v in band.reshape(-1, 3).mean(axis=0)))
    return out


# ---------------------------------------------------------------- main

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--method", choices=("area", "monitor"), required=True)
    ap.add_argument("--rect", default="0,0,1920,1080",
                    help="x,y,w,h in LOGICAL pixels, for --method area")
    ap.add_argument("--connector", default="HDMI-1")
    ap.add_argument("--seconds", type=float, default=6.0)
    ap.add_argument("--cursor-mode", type=int, default=1,
                    help="0 hidden, 1 embedded, 2 metadata. The daemon uses 1.")
    ap.add_argument("--drag", metavar="X,Y",
                    help="also drag from this point via Mutter RemoteDesktop")
    ap.add_argument("--travel", type=int, default=560,
                    help="horizontal drag distance in logical px; negative goes left")
    ap.add_argument("--dwell", type=float, default=0.03,
                    help="seconds between injected motion events; 0.03 is ~33 Hz, a real "
                         "mouse reports at 125-1000 Hz")
    ap.add_argument("--per-frame", action="store_true",
                    help="print a line per frame instead of a summary only")
    args = ap.parse_args()

    rect = tuple(int(v) for v in args.rect.split(","))
    b = bus()
    Gst.init(None)

    sess, node = open_capture(b, args.method, rect, args.connector, args.cursor_mode)
    print(f"method={args.method} node={node} "
          f"target={'x'.join(map(str, rect[2:])) if args.method == 'area' else args.connector}")

    # No framerate in the caps — it must stay variable (0/1) or negotiation fails.
    # RGBx rather than RGB so the stride is width*4 and always 4-byte aligned; an RGB
    # stride can be padded and a reshape over padded rows silently shears the image.
    desc = (f"pipewiresrc path={node} ! videoconvert ! video/x-raw,format=RGBx ! "
            f"appsink name=sink max-buffers=8 drop=true sync=false")
    pipe = Gst.parse_launch(desc)
    sink = pipe.get_by_name("sink")
    pipe.set_state(Gst.State.PLAYING)

    marks = []
    if args.drag:
        sx, sy = (int(v) for v in args.drag.split(","))
        t = threading.Thread(target=run_drag,
                             args=(bus(), args.connector, (sx, sy), marks),
                             kwargs={"travel": args.travel, "dwell": args.dwell},
                             daemon=True)
        # Give the consumer a moment to actually be streaming before the drag starts, so
        # the first frames in the log are pre-drag reference frames.
        time.sleep(1.0)
        t.start()

    frames = []          # (t, digest, bands)
    t_start = time.monotonic()
    deadline = t_start + args.seconds
    while time.monotonic() < deadline:
        sample = sink.try_pull_sample(50 * Gst.MSECOND)
        if sample is None:
            continue
        buf = sample.get_buffer()
        caps = sample.get_caps().get_structure(0)
        w = caps.get_value("width")
        h = caps.get_value("height")
        ok, info = buf.map(Gst.MapFlags.READ)
        if not ok:
            continue
        try:
            digest = hashlib.blake2b(info.data, digest_size=8).hexdigest()
            a = np.frombuffer(info.data, dtype=np.uint8, count=w * h * 4).reshape(h, w, 4)
            bands = band_means(a)
        finally:
            buf.unmap(info)
        frames.append((time.monotonic(), digest, bands))
        if args.per_frame:
            same = len(frames) > 1 and frames[-2][1] == digest
            print(f"  {frames[-1][0] - t_start:6.2f}s {digest} "
                  f"{'SAME' if same else 'diff'} "
                  f"top{bands[0]} bot{bands[1]} left{bands[2]} right{bands[3]}")

    pipe.set_state(Gst.State.NULL)
    try:
        call(b, sess, f"{SC}.Session", "Stop")
    except Exception:
        pass

    report(frames, marks, t_start, args)


def longest_identical_run(frames):
    """(run_length, seconds, start_index) of the longest byte-identical stretch.

    Length counts frames, so a run of 1 means every frame differed from its predecessor.
    The duration is measured from the first frame of the run to the last, which
    understates the freeze by one frame interval — deliberately, because it is the
    interval over which the pixels are *known* to have been stale.
    """
    best = (0, 0.0, 0)
    i = 0
    while i < len(frames):
        j = i
        while j + 1 < len(frames) and frames[j + 1][1] == frames[i][1]:
            j += 1
        run = j - i + 1
        if run > best[0]:
            best = (run, frames[j][0] - frames[i][0], i)
        i = j + 1
    return best


def report(frames, marks, t_start, args):
    n = len(frames)
    if n == 0:
        print("NO FRAMES AT ALL in "
              f"{args.seconds}s — this is the fullscreen-unredirection failure, not a "
              "content failure.")
        sys.exit(1)

    span = frames[-1][0] - frames[0][0]
    changed = sum(1 for i in range(1, n) if frames[i][1] != frames[i - 1][1])
    distinct = len({f[1] for f in frames})
    run, run_s, run_at = longest_identical_run(frames)

    print(f"\nframes            {n} in {span:.2f}s  ({n / max(span, 1e-6):.1f} fps)")
    print(f"content changed   {changed}/{n - 1} frame-to-frame transitions "
          f"({100.0 * changed / max(n - 1, 1):.0f}%)")
    print(f"distinct frames   {distinct}")
    print(f"longest identical run  {run} frames over {run_s:.2f}s "
          f"starting at t+{frames[run_at][0] - t_start:.2f}s")

    if marks:
        print("\nmarks")
        for name, t in marks:
            print(f"  {name:<11} t+{t - t_start:.2f}s")
        d0 = next((t for k, t in marks if k == "drag-start"), None)
        d1 = next((t for k, t in marks if k == "drag-end"), None)
        if d0 and d1:
            during = [f for f in frames if d0 <= f[0] <= d1]
            if during:
                ch = sum(1 for i in range(1, len(during))
                         if during[i][1] != during[i - 1][1])
                dr, dr_s, _ = longest_identical_run(during)
                print(f"\nDURING THE DRAG   {len(during)} frames over "
                      f"{during[-1][0] - during[0][0]:.2f}s, "
                      f"{ch}/{max(len(during) - 1, 1)} transitions changed, "
                      f"longest identical run {dr} frames / {dr_s:.2f}s")
                print(f"  first  top{during[0][2][0]} bot{during[0][2][1]} "
                      f"left{during[0][2][2]} right{during[0][2][3]}")
                print(f"  last   top{during[-1][2][0]} bot{during[-1][2][1]} "
                      f"left{during[-1][2][2]} right{during[-1][2][3]}")
            after = [f for f in frames if f[0] > d1]
            if after:
                print(f"  after  top{after[-1][2][0]} bot{after[-1][2][1]} "
                      f"left{after[-1][2][2]} right{after[-1][2][3]}")


if __name__ == "__main__":
    main()
