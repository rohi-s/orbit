#!/usr/bin/env python3
"""A stand-in for HyperHDR's JSON server, so lighting work is testable away from the strip.

    tools/hyperhdr-stub.py [--port 19444] [--verbose]

WHY THIS EXISTS
---------------
Every lighting behaviour worth trusting was established by *reading the LEDs back* rather than by
believing a `success: true` — which is how we found that HyperHDR accepts a 2x1 image, reports
success, and silently changes nothing. That verification loop needs a server on 19444, so away from
home there is nothing to verify against.

This speaks enough of the protocol to keep that loop intact: `serverinfo` (from a real capture of
the actual 99-LED perimeter layout), `color`, `image`, `effect`, `clear`, and the `ledcolors`
ledstream. It computes LED values from whatever is currently set, using the real geometry, so a
left/right split reads back as a left/right split exactly as it does on hardware.

WHAT IT DELIBERATELY COPIES
---------------------------
* **Lower priority number wins.** Orbit at 100 beats the grabber at 245.
* **`duration` expiry.** A source with a duration disappears when it lapses, which is what makes a
  crashed streamer self-heal instead of freezing the strip.
* **The image is scaled to the LED layout by area**, as HyperHDR does, and an image below the size
  HyperHDR silently ignores is silently ignored here too. Not identically: hardware *smears* the
  halves together between about 4 and 7 px wide and only fully ignores a 2x1, whereas this ignores
  anything under 8 px. That is the safe direction — code that renders correctly here renders
  correctly there.

WHAT IT DOES NOT DO
-------------------
No screen capture, no smoothing/gamma, no LED device output, no effects engine — `effect` is recorded
as an active source and rendered as a flat colour. It is a protocol stand-in, not a reimplementation,
and a behaviour verified only against this stub should be re-checked on hardware before being
believed.
"""
import argparse
import base64
import io
import json
import socket
import socketserver
import struct
import threading
import time
from pathlib import Path

FIXTURES = Path(__file__).resolve().parent.parent / "tests" / "fixtures"

GRABBER_PRIORITY = 245


def load_layout():
    """The real LED geometry, so LED indices map to screen areas the way they do at home."""
    p = FIXTURES / "hyperhdr-serverinfo.json"
    info = json.loads(p.read_text())["info"]
    return info, info["leds"]


def decode_image(data_b64):
    """Return (width, height, [(r,g,b), ...]) for a BMP or PNG, without an image library.

    BMP is parsed directly. PNG goes through zlib, which is in the standard library, so this stays
    dependency-free — the point is to be runnable anywhere, including CI.
    """
    raw = base64.b64decode(data_b64)
    if raw[:2] == b"BM":
        off = struct.unpack_from("<I", raw, 10)[0]
        w, h = struct.unpack_from("<ii", raw, 18)
        bpp = struct.unpack_from("<H", raw, 28)[0]
        if bpp != 24:
            return None
        flip = h > 0
        h = abs(h)
        stride = (w * 3 + 3) & ~3
        px = []
        for row in range(h):
            src = (h - 1 - row) if flip else row
            base = off + src * stride
            for x in range(w):
                b, g, r = raw[base + x * 3: base + x * 3 + 3]
                px.append((r, g, b))
        return w, h, px
    if raw[:8] == b"\x89PNG\r\n\x1a\n":
        import zlib
        pos, w, h, bitdepth, colour = 8, 0, 0, 8, 2
        idat = b""
        while pos + 8 <= len(raw):
            ln = struct.unpack_from(">I", raw, pos)[0]
            typ = raw[pos + 4:pos + 8]
            body = raw[pos + 8:pos + 8 + ln]
            if typ == b"IHDR":
                w, h, bitdepth, colour = struct.unpack_from(">IIBB", body, 0)
            elif typ == b"IDAT":
                idat += body
            elif typ == b"IEND":
                break
            pos += 12 + ln
        if colour != 2 or bitdepth != 8:
            return None          # only truecolour 8-bit, which is all this needs to read
        data = zlib.decompress(idat)
        px = []
        stride = w * 3
        prev = bytearray(stride)
        i = 0
        for _ in range(h):
            ft = data[i]; i += 1
            line = bytearray(data[i:i + stride]); i += stride
            if ft == 1:
                for x in range(3, stride):
                    line[x] = (line[x] + line[x - 3]) & 0xFF
            elif ft == 2:
                for x in range(stride):
                    line[x] = (line[x] + prev[x]) & 0xFF
            elif ft == 3:
                for x in range(stride):
                    left = line[x - 3] if x >= 3 else 0
                    line[x] = (line[x] + ((left + prev[x]) >> 1)) & 0xFF
            elif ft == 4:
                for x in range(stride):
                    a = line[x - 3] if x >= 3 else 0
                    b = prev[x]
                    c = prev[x - 3] if x >= 3 else 0
                    p = a + b - c
                    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                    pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                    line[x] = (line[x] + pr) & 0xFF
            for x in range(w):
                px.append((line[x * 3], line[x * 3 + 1], line[x * 3 + 2]))
            prev = line
        return w, h, px
    return None


class Strip:
    """The current state of the virtual strip: which sources are active and what they render to."""

    def __init__(self, info, leds, verbose=False):
        self.info = info
        self.leds = leds
        self.verbose = verbose
        self.lock = threading.Lock()
        # priority -> dict(kind, until, colour|image)
        self.sources = {
            GRABBER_PRIORITY: {"kind": "grabber", "until": None, "component": "SYSTEMGRABBER",
                               "origin": "System"},
        }
        self.grabber_frames = []
        p = FIXTURES / "hyperhdr-ledstream.json"
        if p.exists():
            self.grabber_frames = json.loads(p.read_text())["frames"]

    def set(self, priority, entry):
        with self.lock:
            self.sources[priority] = entry

    def clear(self, priority):
        with self.lock:
            if priority == -1:
                for k in list(self.sources):
                    if k != GRABBER_PRIORITY:
                        del self.sources[k]
            else:
                self.sources.pop(priority, None)

    def _live(self):
        now = time.monotonic()
        out = {}
        for pri, e in self.sources.items():
            if e.get("until") is not None and e["until"] < now:
                continue
            out[pri] = e
        return out

    def active(self):
        """Sources still live, expired ones dropped, best (lowest number) first."""
        with self.lock:
            live = self._live()
            for pri in list(self.sources):
                if pri not in live:
                    del self.sources[pri]
        return sorted(live.items())

    def render(self):
        """The per-LED colours the winning source produces, as a flat [r,g,b,...] list."""
        act = self.active()
        if not act:
            return [0] * (len(self.leds) * 3)
        _pri, e = act[0]
        if e["kind"] == "colour":
            return list(e["colour"]) * len(self.leds)
        if e["kind"] == "effect":
            return [40, 40, 40] * len(self.leds)
        if e["kind"] == "image":
            w, h, px = e["image"]
            out = []
            for led in self.leds:
                # Average the image over the LED's own area, which is what makes a too-small image
                # bleed its halves together here just as it does on the real thing.
                x0 = min(int(led.get("hmin", 0) * w), w - 1)
                x1 = max(min(int(led.get("hmax", 1) * w), w), x0 + 1)
                y0 = min(int(led.get("vmin", 0) * h), h - 1)
                y1 = max(min(int(led.get("vmax", 1) * h), h), y0 + 1)
                acc = [0, 0, 0]
                n = 0
                for y in range(y0, y1):
                    for x in range(x0, x1):
                        p = px[y * w + x]
                        acc[0] += p[0]; acc[1] += p[1]; acc[2] += p[2]
                        n += 1
                out.extend([acc[0] // n, acc[1] // n, acc[2] // n] if n else [0, 0, 0])
            return out
        # grabber: replay a real captured frame so the fallback looks like the real fallback
        if self.grabber_frames:
            idx = int(time.monotonic() * 5) % len(self.grabber_frames)
            return list(self.grabber_frames[idx])
        return [20, 18, 16] * len(self.leds)


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        streaming = False
        stop = threading.Event()

        def pump():
            while not stop.wait(0.04):        # 25 Hz, as HyperHDR streams
                try:
                    msg = {"command": "ledcolors-ledstream-update",
                           "success": True,
                           "result": {"leds": self.server.strip.render()}}
                    self.wfile.write((json.dumps(msg) + "\n").encode())
                    self.wfile.flush()
                except OSError:
                    return

        pumper = None
        try:
            for line in self.rfile:
                line = line.strip()
                if not line:
                    continue
                try:
                    req = json.loads(line)
                except ValueError:
                    self.reply({"success": False, "error": "not JSON"})
                    continue
                cmd = req.get("command")
                pri = int(req.get("priority", 100))
                dur = req.get("duration")
                until = (time.monotonic() + dur / 1000.0) if dur else None

                if self.server.verbose:
                    print(f"  <- {cmd} priority={pri} duration={dur}", flush=True)

                if cmd == "serverinfo":
                    self.reply(self.serverinfo())
                elif cmd == "color":
                    c = req.get("color") or [0, 0, 0]
                    self.server.strip.set(pri, {"kind": "colour", "colour": tuple(c[:3]),
                                                "until": until, "component": "COLOR",
                                                "origin": req.get("origin", "?")})
                    self.reply({"success": True})
                elif cmd == "image":
                    img = decode_image(req.get("imagedata", ""))
                    if img is None:
                        self.reply({"success": False, "error": "Unsupported image"})
                        continue
                    w, h, _ = img
                    # HyperHDR accepts a degenerate image and then does nothing with it. Copied
                    # deliberately: code that works here must also work there.
                    if w < 8 or h < 2:
                        self.reply({"success": True})
                        continue
                    self.server.strip.set(pri, {"kind": "image", "image": img, "until": until,
                                                "component": "IMAGE",
                                                "origin": req.get("origin", "?")})
                    self.reply({"success": True})
                elif cmd == "effect":
                    self.server.strip.set(pri, {"kind": "effect", "until": until,
                                                "component": "EFFECT",
                                                "origin": req.get("origin", "?"),
                                                "name": (req.get("effect") or {}).get("name")})
                    self.reply({"success": True})
                elif cmd == "clear":
                    self.server.strip.clear(pri)
                    self.reply({"success": True})
                elif cmd == "clearall":
                    self.server.strip.clear(-1)
                    self.reply({"success": True})
                elif cmd == "ledcolors":
                    sub = req.get("subcommand")
                    if sub == "ledstream-start" and not streaming:
                        streaming = True
                        pumper = threading.Thread(target=pump, daemon=True)
                        pumper.start()
                        self.reply({"success": True})
                    elif sub == "ledstream-stop":
                        stop.set(); streaming = False
                        self.reply({"success": True})
                    else:
                        self.reply({"success": True})
                else:
                    self.reply({"success": True})
        except OSError:
            pass
        finally:
            stop.set()

    def reply(self, obj):
        self.wfile.write((json.dumps(obj) + "\n").encode())
        self.wfile.flush()

    def serverinfo(self):
        info = dict(self.server.strip.info)
        pri = []
        for p, e in self.server.strip.active():
            pri.append({"priority": p, "componentId": e.get("component", "COLOR"),
                        "origin": e.get("origin", "System"), "active": True,
                        "visible": p == self.server.strip.active()[0][0]})
        info["priorities"] = pri
        return {"success": True, "info": info}


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=19444)
    ap.add_argument("--verbose", action="store_true")
    a = ap.parse_args()
    info, leds = load_layout()
    srv = Server(("127.0.0.1", a.port), Handler)
    srv.strip = Strip(info, leds, a.verbose)
    srv.verbose = a.verbose
    print(f"hyperhdr-stub on 127.0.0.1:{a.port} — {len(leds)} LEDs from the captured layout",
          flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
