#!/usr/bin/env python3
"""Own the desktop clipboard on Orbit's behalf, offering HTML *and* plain text, without flickering.

    orbit-clip-rich.py --serve                        # long-lived holder, driven over stdin
    orbit-clip-rich.py --html FILE --text FILE        # one-shot: claim once, then stay alive

In `--serve` mode this reads one JSON object per line on stdin and writes one JSON object per line
on stdout. It is the mode the daemon uses.

    {"op":"offer","text":"/path/plain.txt","html":"/path/rich.html"}   text+html on the clipboard
    {"op":"offer","text":"/path/plain.txt"}                            plain text only
    {"op":"read"}                                     -> {"text":..., "html":...} for what is
                                                         currently on the clipboard
    {"op":"ping"}                                     -> liveness, plus whether we still own it
    {"op":"quit"}                                     -> exit

End of stdin is also "exit", which is what makes this safe to keep alive: the holder cannot outlive
the daemon that spawned it, so there is no way to accumulate a pile of them.

WHY THIS EXISTS INSTEAD OF wl-copy
----------------------------------
`wl-copy` offers exactly one MIME type per invocation — `--type` *overrides* the type rather than
adding one — and running it twice does not combine them, the second call simply replaces the first.
So there is no way to offer `text/html` and `text/plain` together with it, and offering only one is
a bad trade in both directions: HTML-only means a plain-text editor pastes raw tags, and plain-only
throws away the formatting that made the content worth copying.

A clipboard owner has to be a live client, because the compositor asks the owner for the data at
paste time rather than storing it. That is why this process stays running, and why `wl-copy` also
forks into the background.

WHY THE X11 BACKEND, ON A WAYLAND SESSION
-----------------------------------------
This is the whole point of the file, and it is not an accident or a fallback: `GDK_BACKEND=x11` is
forced below, so this runs as an XWayland client even though the session is Wayland.

Measured on this machine (GNOME 4x on Fedora, Mutter), with a GTK window watching its own
`is-active` as the flicker detector:

* A **Wayland** client may only take the selection right after an input event, because Mutter
  compares the serial in `wl_data_device.set_selection` against the serial of the *current* owner
  and ignores anything not newer. A background client has no fresh serial, so it has to map a
  window and be given focus to get one — which is exactly the flicker: the previously focused
  application repaints as unfocused, then repaints again when focus returns. Worse, it is
  unreliable: the claim has to land inside the window's brief moment of focus, and measured over
  several attempts it usually did not, so `set_content` returned true, `is_local` read true, and
  the clipboard was never actually taken.
* A Wayland client also **cannot re-offer**. Calling `set_content` again from a client that is not
  currently focused is ignored for the same reason, so "one long-lived holder that updates its
  offer" is not possible this way, however tempting it sounds.
* An **X11** selection owner needs only a window to exist, not to be mapped, and certainly not to
  be focused — and Mutter's XWayland selection bridge republishes the X11 CLIPBOARD selection to
  Wayland clients, `text/html` included. Measured: three successive offers from one X11 holder,
  including taking the selection *back* after `wl-copy` had stolen it, produced **zero** focus
  transitions, and `wl-paste` served both flavours correctly each time.

So the X11 backend is what makes a silent, long-lived, re-offerable holder possible at all. If
XWayland is not running the code falls back to the old Wayland behaviour — map a 1x1 window, claim
from `map`, hide it again — which flickers and is flaky, but is better than no clipboard at all.

WHY GTK
-------
`Gdk.ContentProvider.new_union` is the only readily available way to say "here is the same content
in several formats" without implementing selection ownership by hand. GTK is already installed on
any GNOME machine, so this adds no dependency in practice.
"""
import argparse
import json
import os
import sys
import time

# Before importing Gtk: the backend is chosen at import/init time, and the session sets
# GDK_BACKEND=wayland, so a `setdefault` here silently does nothing. See the header for why X11 is
# not merely preferred but load-bearing.
#
# `x11,wayland` and not plain `x11`: GDK tries the list in order, so a session with no XWayland still
# gets a display and the flickering-but-working Wayland path, instead of no clipboard at all.
# ORBIT_CLIP_BACKEND is an escape hatch for exercising that path deliberately.
BACKEND = os.environ.get("ORBIT_CLIP_BACKEND", "x11,wayland")
os.environ["GDK_BACKEND"] = BACKEND

import gi  # noqa: E402

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk  # noqa: E402

# `Gio.UnixInputStream` still works but warns on newer PyGObject; `GioUnix` is where it moved to and
# does not exist on older ones. Either is fine, a warning on stderr every start is not.
try:
    gi.require_version("GioUnix", "2.0")
    from gi.repository import GioUnix  # noqa: E402

    def _stdin_stream(fd):
        return GioUnix.InputStream.new(fd, False)
except (ValueError, ImportError):

    def _stdin_stream(fd):
        return Gio.UnixInputStream.new(fd, False)

HTML_MIME = "text/html"
# Order matters: the first provider is the preferred flavour, so an application that understands
# HTML gets HTML, and a plain-text editor asks for text/plain and gets the fallback.
TEXT_MIMES = ("text/plain;charset=utf-8", "text/plain")
# Ceiling on an HTML read, so a clipboard holding a whole page cannot grow this process without
# bound. The daemon applies its own, smaller limit to what it keeps.
MAX_READ_BYTES = 4 * 1024 * 1024


def emit(obj):
    """One JSON object per line on stdout — the entire reply channel."""
    obj.setdefault("at", round(time.time(), 3))
    try:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()
    except OSError:
        # The reader is gone, which means the daemon is gone, which means there is nobody left to
        # serve a clipboard to. Leaving quietly beats a traceback out of a GLib callback and beats
        # lingering as an owner nothing can update.
        os._exit(0)


def provider(text: bytes, html: bytes | None):
    providers = []
    if html:
        providers.append(Gdk.ContentProvider.new_for_bytes(HTML_MIME, GLib.Bytes.new(html)))
    for mime in TEXT_MIMES:
        providers.append(Gdk.ContentProvider.new_for_bytes(mime, GLib.Bytes.new(text)))
    return Gdk.ContentProvider.new_union(providers)


def read_paths(msg):
    """Load the payload named by an `offer` message.

    `text` is required and `html` optional, so the same op serves the rich write and the plain one
    — which is what lets the plain path stop shelling out to `wl-copy`, and `wl-copy` costs two
    focus transitions per call.
    """
    text_path = msg.get("text")
    if not text_path:
        raise ValueError("offer needs a text path")
    with open(text_path, "rb") as f:
        text = f.read()
    html = None
    if msg.get("html"):
        with open(msg["html"], "rb") as f:
            html = f.read() or None
    return text, html


class Holder:
    """The clipboard owner. One instance, for the life of the process."""

    def __init__(self):
        self.display = Gdk.Display.get_default()
        self.clipboard = self.display.get_clipboard() if self.display else None
        # Only used on the Wayland fallback path, where a surface is the price of a claim.
        self.window = None
        # What we last put on the clipboard, so a `read` while we are still the owner is answered
        # from memory. Not an optimisation: asking GTK to read a selection this very process owns
        # feeds a stream from the main loop back into the main loop, and reading it synchronously
        # from inside the callback deadlocks — measured, it hung for ever. Memory is also simply
        # the truth in that case.
        self.mine = None
        # By GType name, not the Python class name: PyGObject calls it `X11Display` while the
        # GType is `GdkX11Display`, and guessing wrong here silently downgrades every offer to the
        # flickering Wayland path.
        self.x11 = bool(self.display) and "X11" in self.display.__gtype__.name

    def backend(self):
        return "x11" if self.x11 else "wayland"

    # -- offering -------------------------------------------------------------------------------

    def offer(self, msg, reply):
        try:
            text, html = read_paths(msg)
        except (OSError, ValueError) as e:
            reply.update(ok=False, error=str(e))
            emit(reply)
            return
        reply.update(text_bytes=len(text), html_bytes=len(html) if html else 0)
        reply["types"] = ([HTML_MIME] if html else []) + list(TEXT_MIMES)
        if self.x11:
            self._offer_now(text, html, reply)
        else:
            self._offer_via_surface(text, html, reply)

    def _offer_now(self, text, html, reply):
        """The X11 path: no window, no focus, no flicker, and it may be repeated at will."""
        ok = bool(self.clipboard.set_content(provider(text, html)))
        if ok:
            self.mine = (text, html)
        reply.update(ok=ok, is_local=bool(self.clipboard.is_local()), backend="x11")
        if not ok:
            reply["error"] = "the X server refused the selection offer"
        emit(reply)

    def _offer_via_surface(self, text, html, reply):
        """The Wayland fallback: claim from `map`, because the surface has to exist first.

        Kept only for a session with no XWayland. It flickers — that is the bug this file's header
        is about — and Mutter may refuse the claim outright, which is why the daemon verifies by
        reading the clipboard back rather than trusting the answer.
        """
        if self.window is None:
            self.window = Gtk.Window(title="orbit-clipboard")
            self.window.set_default_size(1, 1)
            self.window.set_decorated(False)

        def take(*_a):
            ok = bool(self.clipboard.set_content(provider(text, html)))
            # Hidden only now. Hiding before the offer is made loses the surface that made it
            # possible.
            self.window.set_visible(False)
            if ok:
                self.mine = (text, html)
            reply.update(
                ok=ok and bool(self.clipboard.is_local()),
                is_local=bool(self.clipboard.is_local()),
                backend="wayland",
            )
            if not reply["ok"]:
                reply["error"] = "the compositor refused the clipboard offer"
            emit(reply)
            return False

        handler = {}

        def on_map(_w):
            self.window.disconnect(handler["id"])
            GLib.timeout_add(120, take)

        handler["id"] = self.window.connect("map", on_map)
        # A timer as well, because a compositor that never maps a 1x1 hidden window would otherwise
        # leave this waiting for ever and the daemon waiting on a reply that never comes.
        GLib.timeout_add_seconds(3, lambda: (take() if not reply.get("ok") else False))
        self.window.present()

    # -- reading --------------------------------------------------------------------------------

    def read(self, _msg, reply):
        """What is on the clipboard now, both flavours.

        Here for the same reason as `offer`: `wl-paste` costs one focus transition per invocation
        — measured — and the daemon reads the clipboard on *every* local copy to find out whether
        there is an HTML flavour worth forwarding. Two `wl-paste` calls per copy was the flicker
        the user was actually seeing. Reading through this holder costs none, because an X11 client
        may read the selection without focus.

        Every step is asynchronous, including draining the HTML stream. Blocking the main loop here
        is not merely slow: while this process is the selection owner it is also the *server* of the
        data, so a blocking read waits on an answer only this loop can give.
        """
        if self.clipboard.is_local() and self.mine is not None:
            text, html = self.mine
            reply.update(
                ok=True,
                text=text.decode("utf-8", "replace"),
                html=html.decode("utf-8", "replace") if html else None,
                source="own offer",
            )
            emit(reply)
            return

        def finish(err=None):
            if err:
                reply["html_unavailable"] = err
            reply["ok"] = True
            emit(reply)

        def pump(stream, chunks):
            def on_chunk(_s, res):
                try:
                    data = stream.read_bytes_finish(res).get_data()
                except GLib.Error as e:
                    stream.close_async(GLib.PRIORITY_DEFAULT, None, None)
                    reply["html"] = None
                    finish(e.message)
                    return
                if data:
                    chunks.append(data)
                    if sum(len(c) for c in chunks) <= MAX_READ_BYTES:
                        stream.read_bytes_async(64 * 1024, GLib.PRIORITY_DEFAULT, None, on_chunk)
                        return
                    # A clipboard big enough to be a whole web page is not something to carry over
                    # a phone link; the daemon has its own ceiling and would drop it anyway.
                    reply["html_truncated"] = True
                stream.close_async(GLib.PRIORITY_DEFAULT, None, None)
                blob = b"".join(chunks)
                reply["html"] = blob.decode("utf-8", "replace") if blob else None
                finish()

            stream.read_bytes_async(64 * 1024, GLib.PRIORITY_DEFAULT, None, on_chunk)

        def finish_html(_cb, res):
            try:
                stream, mime = self.clipboard.read_finish(res)
            except GLib.Error as e:
                # Not an error: most clipboard content has no HTML flavour at all.
                reply["html"] = None
                finish(e.message)
                return
            reply["html_mime"] = mime
            if stream is None:
                reply["html"] = None
                finish("no stream")
                return
            pump(stream, [])

        def finish_text(_cb, res):
            try:
                reply["text"] = self.clipboard.read_text_finish(res)
            except GLib.Error as e:
                reply["text"] = None
                reply["text_unavailable"] = e.message
            self.clipboard.read_async([HTML_MIME], GLib.PRIORITY_DEFAULT, None, finish_html)

        self.clipboard.read_text_async(None, finish_text)


def dispatch(holder, msg):
    """Route one command. Returns False when the caller should stop reading stdin."""
    op = msg.get("op")
    reply = {"op": op}
    if op == "offer":
        holder.offer(msg, reply)
    elif op == "read":
        holder.read(msg, reply)
    elif op == "ping":
        reply.update(ok=True, is_local=bool(holder.clipboard.is_local()), backend=holder.backend())
        emit(reply)
    elif op == "quit":
        return False
    else:
        reply.update(ok=False, error=f"unknown op {op!r}")
        emit(reply)
    return True


def serve(holder, loop):
    """Read commands off stdin for as long as the daemon holds the other end open."""
    stdin = Gio.DataInputStream.new(_stdin_stream(sys.stdin.fileno()))

    def on_line(stream, res):
        try:
            line, _n = stream.read_line_finish_utf8(res)
        except GLib.Error as e:
            emit({"op": "bye", "reason": f"stdin: {e.message}"})
            loop.quit()
            return
        if line is None:
            # End of stdin: the daemon is gone, so this holder has no reason to exist. This is what
            # keeps a persistent holder from becoming a leak.
            emit({"op": "bye", "reason": "stdin closed"})
            loop.quit()
            return
        line = line.strip()
        if line:
            try:
                msg = json.loads(line)
            except ValueError as e:
                emit({"op": "error", "ok": False, "error": f"bad json: {e}"})
                msg = None
            if isinstance(msg, dict) and not dispatch(holder, msg):
                emit({"op": "bye", "reason": "asked to quit"})
                loop.quit()
                return
        stream.read_line_async(GLib.PRIORITY_DEFAULT, None, on_line)

    stdin.read_line_async(GLib.PRIORITY_DEFAULT, None, on_line)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--serve", action="store_true", help="read commands as JSON lines on stdin")
    ap.add_argument("--html", help="file holding the text/html flavour (one-shot mode)")
    ap.add_argument("--text", help="file holding the text/plain fallback (one-shot mode)")
    ap.add_argument(
        "--timeout",
        type=float,
        default=0.0,
        help="give the clipboard up after this many seconds; 0 means never",
    )
    a = ap.parse_args()
    if not a.serve and not a.text:
        ap.error("either --serve, or --text (with an optional --html)")

    # `Gtk.init` and a plain main loop, deliberately NOT `Gtk.Application`.
    #
    # A `Gtk.Application` with a fixed application id is single-instance by way of D-Bus: if any
    # earlier holder is still alive it owns the name, and every later invocation hands its arguments
    # to that one and exits immediately — printing failure while doing nothing. That is a real bug
    # this file used to have, and it made every rich clipboard write fail for as long as one stale
    # holder lingered. Nothing here wants application semantics: no menus, no window state, no
    # single-instance behaviour. A display and a main loop are the whole requirement.
    if not Gtk.init_check():
        emit({"op": "hello", "ok": False, "error": "cannot open a display; is this in the user's session?"})
        return 1
    if Gdk.Display.get_default() is None:
        emit({"op": "hello", "ok": False, "error": "no display; is this in the user's session?"})
        return 1

    loop = GLib.MainLoop()
    holder = Holder()
    state = {"ok": False}
    emit({"op": "hello", "ok": True, "backend": holder.backend(), "x11": holder.x11})

    # Losing the selection is normal and not fatal: something else copied. In serve mode the holder
    # stays alive so the next `offer` can take it back — which an X11 owner may do without a surface
    # and without stealing focus. In one-shot mode there is nothing left to do, so it exits, exactly
    # as `wl-copy` does.
    def on_changed(_cb):
        local = bool(holder.clipboard.is_local())
        emit({"op": "changed", "is_local": local})
        if not a.serve and state["ok"] and not local:
            loop.quit()

    holder.clipboard.connect("changed", on_changed)

    if a.serve:
        serve(holder, loop)
    else:
        reply = {"op": "offer"}
        holder.offer({"text": a.text, "html": a.html}, reply)
        state["ok"] = bool(reply.get("ok"))
        # One-shot mode's contract is one line of JSON carrying `ok`, which a hand-run invocation
        # and the older daemon build both read.
        emit({"op": "result", "ok": state["ok"], "error": reply.get("error")})
        if not state["ok"]:
            return 1

    if a.timeout > 0:
        GLib.timeout_add_seconds(int(a.timeout), lambda: (loop.quit(), False)[1])

    loop.run()
    return 0 if (a.serve or state["ok"]) else 1


if __name__ == "__main__":
    sys.exit(main())
