#!/usr/bin/env python3
"""
The mirroring window, with the phone controllable from inside it.

## Why this exists instead of `gtkwaylandsink`

The daemon used to hand the phone's H.264 to `gst-launch ... ! gtkwaylandsink`, which displays it
perfectly and accepts no input at all: clicking the phone's screen on the laptop did nothing. Mirroring
without control is a screenshot that moves — you can watch a message arrive and not reply to it.

This is a drop-in replacement for that sink. The daemon pipes frames to a pipeline's **stdin**, so this
reads `fd=0` exactly as `fdsrc` did and needs no protocol change: it is spawned in the same slot, with the
same arguments contract.

## How control gets to the phone

Not over Orbit's own link. Injecting input on Android needs `INJECT_EVENTS`, which is signature-level and
no ordinary app can hold — so the phone-side app cannot do it even for itself. ADB can, because `adb
shell` runs as the `shell` user, which has the permission. That is the same route scrcpy takes.

So clicks and keys go out through the daemon's existing `Phone*` D-Bus methods, which shell out to ADB.
The honest cost is latency: each event starts a JVM on the phone, measured at about 86 ms. Taps, keys and
typing are comfortable. Dragging is not, and this deliberately does not pretend otherwise — a drag is sent
as a single `swipe` on button release rather than as a stream of moves, because sending fifty moves at
86 ms each would take four seconds and arrive as a slideshow.

## Coordinate mapping

The window scales the video, so window pixels are not phone pixels. The paintable keeps the stream's
aspect ratio and letterboxes, so the mapping has to account for the bars — otherwise every click lands
progressively further off as the window shape diverges from the phone's.
"""

import os
import sys
import threading

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Gst", "1.0")
from gi.repository import Gdk, GLib, Gst, Gtk  # noqa: E402

# The phone's panel, corrected from the stream's own caps once they are known.
DEFAULT_W, DEFAULT_H = 720, 1600

BUS = "dev.orbit.Daemon"
PATH = "/dev/orbit/Daemon"
IFACE = "dev.orbit.Daemon1"

# A press-and-release closer together than this, and closer in space than DRAG_SLOP, is a tap.
DRAG_SLOP = 12


def log(msg):
    # stderr: stdout is not ours to write to — the daemon may be reading it for other stream kinds.
    print(f"[mirror-view] {msg}", file=sys.stderr, flush=True)


class Control:
    """Sends input to the phone through the daemon, off the UI thread."""

    def __init__(self):
        self._bus = None
        self._lock = threading.Lock()
        try:
            from pydbus import SessionBus

            self._bus = SessionBus().get(BUS, PATH)
            log("connected to the daemon over D-Bus")
        except Exception as e:
            # Fall back to the CLI rather than losing control entirely. `orbitctl` is always installed
            # alongside the daemon, and a subprocess per event is affordable next to ADB's own 86 ms.
            log(f"pydbus unavailable ({e}); falling back to orbitctl")

    def _call(self, fn, *args):
        def run():
            with self._lock:
                try:
                    if self._bus is not None:
                        getattr(self._bus, fn)(*args)
                    else:
                        import subprocess

                        cmd = {
                            "PhoneTap": ["phone", "tap", str(args[0]), str(args[1])],
                            "PhoneSwipe": ["phone", "swipe", *[str(a) for a in args]],
                            "PhoneKey": ["phone", "key", str(args[0])],
                            "PhoneType": ["phone", "type", str(args[0])],
                        }[fn]
                        subprocess.run(
                            ["orbitctl", *cmd],
                            stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL,
                            timeout=8,
                        )
                except Exception as e:
                    log(f"{fn} failed: {e}")

        # One thread per event, serialised by the lock. Sending on the UI thread would freeze the video
        # for the whole 86 ms round trip, which is visible as a stutter on every click.
        threading.Thread(target=run, daemon=True).start()

    def tap(self, x, y):
        self._call("PhoneTap", int(x), int(y))

    def swipe(self, x1, y1, x2, y2, ms):
        self._call("PhoneSwipe", int(x1), int(y1), int(x2), int(y2), int(ms))

    def key(self, name):
        self._call("PhoneKey", name)

    def text(self, s):
        self._call("PhoneType", s)


# Keys worth forwarding. Anything not listed is left to the text handler, so ordinary typing goes as text
# rather than as fifty individual key events.
KEYMAP = {
    Gdk.KEY_BackSpace: "DEL",
    Gdk.KEY_Return: "ENTER",
    Gdk.KEY_KP_Enter: "ENTER",
    Gdk.KEY_Escape: "BACK",
    Gdk.KEY_Home: "HOME",
    Gdk.KEY_Tab: "TAB",
    Gdk.KEY_Up: "DPAD_UP",
    Gdk.KEY_Down: "DPAD_DOWN",
    Gdk.KEY_Left: "DPAD_LEFT",
    Gdk.KEY_Right: "DPAD_RIGHT",
    Gdk.KEY_Page_Up: "PAGE_UP",
    Gdk.KEY_Page_Down: "PAGE_DOWN",
    Gdk.KEY_F5: "APP_SWITCH",
}


class Window(Gtk.ApplicationWindow):
    def __init__(self, app, control):
        super().__init__(application=app, title="Orbit — phone")
        self.control = control
        self.vid_w, self.vid_h = DEFAULT_W, DEFAULT_H
        self.press = None

        Gst.init(None)
        self.sink = Gst.ElementFactory.make("gtk4paintablesink", "sink")
        if self.sink is None:
            log("gtk4paintablesink is missing; cannot display")
            sys.exit(2)

        # Show each frame the moment it is decoded, instead of pacing it against a clock.
        #
        # This is the single biggest cause of the mirror feeling laggy, and it is not obvious because
        # nothing is being buffered on purpose. A video sink defaults to sync=True, which holds every
        # buffer until its timestamp matches the pipeline clock. The timestamps here are synthesised by
        # h264parse from the declared 30fps, so they advance at exactly 30fps forever — while real frames
        # arrive over Wi-Fi, in bursts, sometimes late. The first time the network hiccups the pipeline
        # falls behind the clock, and because the clock never catches up, that delay is kept for the rest
        # of the session. Twenty minutes of mirroring accumulates every hiccup that happened in it.
        #
        # A mirror is not a video file: there is nothing to stay in sync *with*, and the newest frame is
        # always the one worth showing. So the clock is taken out of the path. This is what scrcpy does,
        # and it is most of why scrcpy feels immediate.
        self.sink.set_property("sync", False)
        # QoS would send lateness events upstream to a decoder that has nothing to skip — the frames are
        # already here — so it can only add work.
        self.sink.set_property("qos", False)
        # Nothing is late once the clock is out of the path, but a stale default here would still drop
        # frames on a slow first paint.
        self.sink.set_property("max-lateness", -1)

        # The same decode chain the daemon uses, and for the same reasons — hardware decode keeps the
        # frames on the GPU through conversion, which is both cheaper and what the sink will accept.
        self.pipeline = Gst.Pipeline.new("mirror")
        elements = []
        for name in ("fdsrc", "h264parse", "vah264dec", "vapostproc"):
            e = Gst.ElementFactory.make(name, name)
            if e is None:
                log(f"missing GStreamer element {name}")
                sys.exit(2)
            elements.append(e)
        elements[0].set_property("fd", 0)
        for e in elements + [self.sink]:
            self.pipeline.add(e)
        chain = elements + [self.sink]
        for a, b in zip(chain, chain[1:]):
            if not a.link(b):
                log(f"could not link {a.get_name()} -> {b.get_name()}")
                sys.exit(2)

        self.picture = Gtk.Picture()
        self.picture.set_paintable(self.sink.get_property("paintable"))
        self.picture.set_can_shrink(True)
        # Keeping the aspect ratio is what makes the letterbox mapping below necessary; stretching would
        # make clicks land correctly and the phone look wrong, which is the worse trade.
        self.picture.set_content_fit(Gtk.ContentFit.CONTAIN)
        self.set_child(self.picture)
        self.set_default_size(420, 900)

        self._wire_input()

        bus = self.pipeline.get_bus()
        bus.add_signal_watch()
        bus.connect("message", self._on_bus)
        self.pipeline.set_state(Gst.State.PLAYING)

    # -- input ---------------------------------------------------------------

    def _wire_input(self):
        click = Gtk.GestureClick.new()
        # Button 0 means "any button", so right and middle clicks arrive too.
        click.set_button(0)
        click.connect("pressed", self._pressed)
        click.connect("released", self._released)
        self.picture.add_controller(click)

        scroll = Gtk.EventControllerScroll.new(Gtk.EventControllerScrollFlags.BOTH_AXES)
        scroll.connect("scroll", self._scroll)
        self.picture.add_controller(scroll)

        keys = Gtk.EventControllerKey.new()
        keys.connect("key-pressed", self._key)
        self.add_controller(keys)

    def _to_phone(self, wx, wy):
        """Window coordinates to phone coordinates, accounting for the letterbox."""
        aw = self.picture.get_width()
        ah = self.picture.get_height()
        if aw <= 0 or ah <= 0:
            return None
        # CONTAIN fits the whole frame inside the widget, so one axis has bars.
        scale = min(aw / self.vid_w, ah / self.vid_h)
        shown_w = self.vid_w * scale
        shown_h = self.vid_h * scale
        ox = (aw - shown_w) / 2.0
        oy = (ah - shown_h) / 2.0
        x = (wx - ox) / scale
        y = (wy - oy) / scale
        # A click in the bars is not on the phone at all. Dropping it beats clamping it to an edge,
        # which would fire an unintended tap on whatever is at the screen border.
        if not (0 <= x < self.vid_w and 0 <= y < self.vid_h):
            return None
        return int(x), int(y)

    def _pressed(self, gesture, n_press, x, y):
        self.press = (x, y, GLib.get_monotonic_time())

    def _released(self, gesture, n_press, x, y):
        if self.press is None:
            return
        px, py, t0 = self.press
        self.press = None
        start = self._to_phone(px, py)
        end = self._to_phone(x, y)
        if start is None or end is None:
            return
        moved = abs(x - px) > DRAG_SLOP or abs(y - py) > DRAG_SLOP
        if moved:
            ms = max(60, int((GLib.get_monotonic_time() - t0) / 1000))
            # One swipe on release, not a stream of moves. See the module note on latency.
            self.control.swipe(start[0], start[1], end[0], end[1], ms)
        else:
            self.control.tap(start[0], start[1])

    def _scroll(self, controller, dx, dy):
        # A scroll becomes a swipe through the middle of the screen. `input` has no scroll verb, and a
        # swipe is what the gesture means on a touchscreen anyway.
        cx, cy = self.vid_w // 2, self.vid_h // 2
        step = int(self.vid_h * 0.25)
        if dy > 0:
            self.control.swipe(cx, cy + step // 2, cx, cy - step // 2, 120)
        elif dy < 0:
            self.control.swipe(cx, cy - step // 2, cx, cy + step // 2, 120)
        return True

    def _key(self, controller, keyval, keycode, state):
        if keyval in KEYMAP:
            self.control.key(KEYMAP[keyval])
            return True
        ch = Gdk.keyval_to_unicode(keyval)
        if ch and ch >= 32:
            self.control.text(chr(ch))
            return True
        return False

    # -- pipeline ------------------------------------------------------------

    def _on_bus(self, bus, msg):
        t = msg.type
        if t == Gst.MessageType.ERROR:
            err, dbg = msg.parse_error()
            log(f"pipeline error: {err} ({dbg})")
            self.close()
        elif t == Gst.MessageType.EOS:
            log("stream ended")
            self.close()
        elif t == Gst.MessageType.STATE_CHANGED and msg.src == self.pipeline:
            # Learn the real frame size from the negotiated caps rather than trusting the default, so the
            # coordinate mapping is right even if the phone's panel or orientation differs.
            pad = self.sink.get_static_pad("sink")
            caps = pad.get_current_caps() if pad else None
            if caps and caps.get_size() > 0:
                st = caps.get_structure(0)
                ok_w, w = st.get_int("width")
                ok_h, h = st.get_int("height")
                if ok_w and ok_h and (w, h) != (self.vid_w, self.vid_h):
                    self.vid_w, self.vid_h = w, h
                    log(f"stream is {w}x{h}; coordinates mapped against that")


class App(Gtk.Application):
    def __init__(self):
        super().__init__(application_id="dev.orbit.MirrorView")
        self.control = Control()

    def do_activate(self):
        Window(self, self.control).present()


if __name__ == "__main__":
    # Line-buffered stderr so the daemon's log interleaves sensibly with ours.
    os.environ.setdefault("GST_DEBUG", "1")
    sys.exit(App().run(None))
