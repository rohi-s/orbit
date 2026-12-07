#!/usr/bin/env python3
"""
orbit-room — the room's control plane, on a machine that never sleeps.

This is what `BACKLOG` #51 was actually for. Tailscale on the hub made the *network* reachable from
anywhere; this makes the *room* reachable, because until now nothing on the hub could switch
anything. A Samsung routine firing at sunset still died if the laptop lid was shut.

## Deliberate constraints, carried over rather than reinvented

* **Absolute commands only.** `/api/setRelay?on=0|1`, never a bare `/toggleRelay`, anywhere a caller
  believes it knows the state. A retried request must not invert the room. (`CLAUDE.md`, standing.)
* **One relay per request, and no batching.** The inrush stagger lives in the ESP8266's firmware and
  the standing rule is not to add a second one anywhere else. So this never fires two relays itself;
  a caller wanting two makes two calls and the node paces them.
* **Health-check over HTTP, not ping.** The ESP8266 answers `/api/state` reliably and ICMP only
  sometimes — measured 2026-09-19, 100% ping loss from one host and 0% from another while HTTP
  worked from both. Pinging it would report a fault that is not there.
* **No authentication, matching the rest of the estate.** The ESPs themselves have none and
  `daemon/src/integration/esp.rs` records the LAN as trusted-by-assumption; anyone who can reach this
  can already reach the nodes directly, so a token here would protect nothing. It listens on the LAN
  and the tailnet, both of which are the user's own.
* **The AC is not exposed.** IR, no state feedback: a misfire is invisible and slow to undo. Same
  reasoning as the voice path.
"""
import http.server, json, os, time, urllib.parse, urllib.request

RELAY = os.environ.get("ORBIT_RELAY_NODE", "192.168.1.20")
STRIP = os.environ.get("ORBIT_STRIP_NODE", "192.168.1.30")
PORT  = int(os.environ.get("ORBIT_ROOM_PORT", "8772"))

MAIN, NIGHT, FAN = 1, 2, 3
NAMES = {"main": MAIN, "night": NIGHT, "fan": FAN}

def get(url, timeout=12):
    """Fetch, keeping the FULL body for parsing and a trimmed copy for the reply.

    The first version truncated to 300 characters before returning, and callers then tried to parse
    that — which worked for the relay node's short reply and silently failed for the strip's longer
    one. Truncation is a presentation concern; it must not touch the data.
    """
    t0 = time.time()
    try:
        with urllib.request.urlopen(url, timeout=timeout) as r:
            full = r.read().decode()
            return {"ok": True, "body": full[:300], "full": full,
                    "ms": int((time.time() - t0) * 1000)}
    except Exception as e:
        return {"ok": False, "error": str(e), "ms": int((time.time() - t0) * 1000)}

def state():
    r = get(f"http://{RELAY}/api/state")
    out = {"relay_node": {k: v for k, v in r.items() if k != "full"}}
    if r["ok"]:
        try:
            d = json.loads(r["full"])
            rel = d.get("relays", [])
            out["room"] = {
                "main":  bool(rel[0]) if len(rel) > 0 else None,
                "night": bool(rel[1]) if len(rel) > 1 else None,
                "fan":   bool(rel[2]) if len(rel) > 2 else None,
                "fan_speed": d.get("fan"),
                "source": d.get("src"),       # "measured" means the optocouplers, not a guess
                "age_ms": d.get("age_ms"),
            }
        except Exception as e:
            out["parse_error"] = str(e)
    s = get(f"http://{STRIP}/api/status", timeout=20)
    if s["ok"]:
        try:
            d = json.loads(s["full"])
            out["strip"] = {"on": d["leds"]["on"], "brightness": d["leds"]["brightness"],
                            "effect": d["effect"]["name"], "rssi": d["wifi"]["rssi"]}
        except Exception:
            out["strip"] = {"error": "unparsed"}
    else:
        out["strip"] = {"error": s.get("error")}
    return out

class H(http.server.BaseHTTPRequestHandler):
    def _s(self, code, obj):
        # Strip the internal `full` body before replying — it is a parsing aid, not output.
        def clean(o):
            if isinstance(o, dict):
                return {k: clean(v) for k, v in o.items() if k != "full"}
            if isinstance(o, list):
                return [clean(v) for v in o]
            return o
        b = json.dumps(clean(obj), indent=1).encode()
        self.send_response(code); self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)

    def _do(self):
        u = urllib.parse.urlparse(self.path)
        q = urllib.parse.parse_qs(u.query)
        p = u.path.rstrip("/")

        if p in ("", "/", "/help"):
            return self._s(200, {
                "what": "orbit-room — room control from a machine that does not sleep",
                "routes": {
                    "GET /state": "measured relay state, fan speed, strip",
                    "POST /light?on=1|0": "main light (relay 1)",
                    "POST /night?on=1|0": "night light (relay 2)",
                    "POST /fan?on=1|0": "fan (relay 3)",
                    "POST /fan/speed?n=1..4": "fan speed, and switches the fan on",
                    "POST /strip?on=1|0": "LED strip",
                    "POST /strip/brightness?n=0..255": "strip brightness",
                    "POST /wake": "wake the laptop (the ESP8266's own WoL)",
                },
                "not_offered": {
                    "toggle": "absolute on/off only, so a retried request cannot invert the room",
                    "ac": "IR with no state feedback; a misfire is invisible and slow to undo",
                },
            })

        if p == "/state":
            return self._s(200, state())

        on = q.get("on", ["1"])[0] not in ("0", "false", "off")

        if p in ("/light", "/main"):
            return self._s(200, get(f"http://{RELAY}/api/setRelay?relay={MAIN}&on={int(on)}"))
        if p == "/night":
            return self._s(200, get(f"http://{RELAY}/api/setRelay?relay={NIGHT}&on={int(on)}"))
        if p == "/fan":
            return self._s(200, get(f"http://{RELAY}/api/setRelay?relay={FAN}&on={int(on)}"))
        if p == "/fan/speed":
            try:
                n = int(q.get("n", ["0"])[0])
            except ValueError:
                n = 0
            if not 1 <= n <= 4:
                return self._s(400, {"ok": False, "error": "n must be 1..4"})
            # Speed first, then power: "fan speed 2" plainly means run it at 2, not set a speed on a
            # fan that is off — and this ordering avoids it spinning up at the old speed first.
            a = get(f"http://{RELAY}/changeSpeed?speed={n}")
            b = get(f"http://{RELAY}/api/setRelay?relay={FAN}&on=1")
            return self._s(200, {"speed": a, "power": b})
        if p == "/strip":
            return self._s(200, get(f"http://{STRIP}/win&T={int(on)}", timeout=20))
        if p == "/strip/brightness":
            try:
                n = max(0, min(255, int(q.get("n", ["255"])[0])))
            except ValueError:
                n = 255
            return self._s(200, get(f"http://{STRIP}/win&A={n}", timeout=20))
        if p == "/wake":
            return self._s(200, get(f"http://{RELAY}/wakeSystem"))

        return self._s(404, {"ok": False, "error": "unknown route; GET / for the list"})

    do_GET = _do
    do_POST = _do
    def log_message(self, *a): pass

if __name__ == "__main__":
    http.server.ThreadingHTTPServer(("0.0.0.0", PORT), H).serve_forever()
