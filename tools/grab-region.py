#!/usr/bin/env python3
"""Grab a frame of a screen region via Mutter ScreenCast RecordArea.

    tools/grab-region.py X Y W H out.png

Why this exists rather than a screenshot call: the Shell's Screenshot D-Bus API is
access-denied outside a portal, but `RecordArea` is the same mechanism Phase 0 already
proved works for virtual monitors, and it needs no portal prompt.

Lives in tools/ because it kept being written to /tmp and lost to a reboot. It is the only
way to *see* the indicator from a terminal session, which makes it the only way to verify
any of the Phase 2 visual work.

Two traps, both already paid for:

  * **Never put `framerate` in the caps.** It must stay variable (0/1) or the pipeline
    fails to negotiate with `not-negotiated (-4)`.
  * **This display is scaled 1.25**, and RecordArea coordinates are in *logical* pixels
    while the buffer comes back in *device* pixels. A 1920x40 request yields a 2400x50
    PNG. That is correct, not a bug — divide by the scale if you need to map back.
"""
import subprocess, sys, time
from gi.repository import Gio, GLib

BUS = Gio.bus_get_sync(Gio.BusType.SESSION, None)
SC = "org.gnome.Mutter.ScreenCast"

def call(path, iface, method, params=None, dest=SC, t=8000):
    return BUS.call_sync(dest, path, iface, method, params, None,
                         Gio.DBusCallFlags.NONE, t, None)

x, y, w, h = (int(v) for v in sys.argv[1:5])
out = sys.argv[5]

sess = call("/org/gnome/Mutter/ScreenCast", SC, "CreateSession",
            GLib.Variant("(a{sv})", ({},))).unpack()[0]
nid = {"v": None}
loop = GLib.MainLoop()
try:
    stream = call(sess, f"{SC}.Session", "RecordArea",
                  GLib.Variant("(iiiia{sv})",
                               (x, y, w, h, {"cursor-mode": GLib.Variant("u", 0)}))
                  ).unpack()[0]
    BUS.signal_subscribe(None, f"{SC}.Stream", "PipeWireStreamAdded", stream, None,
                         Gio.DBusSignalFlags.NONE,
                         lambda *a: (nid.__setitem__("v", a[5].unpack()[0]), loop.quit()))
    call(sess, f"{SC}.Session", "Start")
    GLib.timeout_add_seconds(10, lambda: (loop.quit(), False)[1])
    loop.run()
    if nid["v"] is None:
        print("no stream"); sys.exit(1)
    # No framerate in caps — it must stay 0/1 (variable), per Phase 0.
    cmd = ["gst-launch-1.0", "pipewiresrc", f"path={nid['v']}", "num-buffers=8",
           "!", "video/x-raw",
           "!", "videoconvert", "!", "pngenc", "snapshot=true",
           "!", "filesink", f"location={out}"]
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=30)
    print("gst exit", r.returncode)
    if r.returncode != 0:
        print((r.stdout + r.stderr)[-500:])
finally:
    try: call(sess, f"{SC}.Session", "Stop")
    except Exception: pass
