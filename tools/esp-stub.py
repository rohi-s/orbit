#!/usr/bin/env python3
"""
esp-stub.py — a fake ESP8266 bridge, for testing Orbit's home-automation path.

WHY: the real device is at a static 192.168.1.20 and is only reachable from the home LAN,
so on any other network the entire automation path is untestable. Worse, the interesting
behaviour that used to exist only here — `/api/state` — is now live on the device: with the Arduino's
TX wired to the NodeMCU's D1, a real capture reads
`{"src":"measured","relays":[1,0,1],"fan":2,"fan_src":"intended","age_ms":3739}`. This stub still
matters, because the strip and the boards are not always reachable, and because
there would be nothing to test against.

This also lets the *dangerous* path be exercised safely. The firmware documents a real
inrush/brownout risk from relays latching together, so the daemon's stagger must never be
tested by hammering actual relays. Here it can be.

    ORBIT_ESP_HOST=127.0.0.1:8111 ./tools/esp-stub.py [--no-state] [--intended]

  --no-state   omit /api/state, i.e. behave like the current real firmware
  --intended   serve state but label it "intended" rather than "measured"

Endpoints mirror RECON §6.2. Every actuation is logged with a timestamp so the daemon's
1.5 s inrush stagger is directly visible in the output.
"""
import json
import sys
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import urlparse, parse_qs

START = time.time()
NO_STATE = "--no-state" in sys.argv
INTENDED = "--intended" in sys.argv

# The two-way switch is why this stub tracks the *load* separately from the relay.
# Flipping the relay flips the load, but so does the wall switch — and the optocoupler
# reports the load, not the relay. A stub that conflated them would let a bug through.
relays = {1: False, 2: False, 3: False}   # load state, as an optocoupler would see it
# When the Arduino last reported. Real firmware reports every few seconds, so age_ms stays small.
last_report = time.time()
fan_speed = 0
dim_mode = 0
last_action = [0.0]


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass   # we do our own, with the timing that matters

    def reply(self, code, body, ctype="application/json"):
        raw = body.encode()
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def note(self, what):
        now = time.time()
        gap = now - last_action[0] if last_action[0] else 0.0
        last_action[0] = now
        print(f"[{time.strftime('%H:%M:%S')}] {what:<28} "
              f"(+{gap:5.2f}s since last actuation)", flush=True)

    def do_GET(self):
        global fan_speed, dim_mode
        u = urlparse(self.path)
        q = {k: v[0] for k, v in parse_qs(u.query).items()}

        # The real firmware checks the Host header as a DNS-rebinding guard and refuses
        # without one. Enforced here so the daemon cannot regress on sending it.
        if not self.headers.get("Host"):
            return self.reply(400, json.dumps({"error": "missing Host header"}))

        def need(name, lo, hi):
            try:
                v = int(q[name])
            except (KeyError, ValueError):
                return None
            return v if lo <= v <= hi else None

        if u.path == "/api/status":
            return self.reply(200, json.dumps({
                "t": time.strftime("%H:%M"), "sync": 1,
                "min": int((time.time() % 86400) // 60), "dow": 2,
                "up": int(time.time() - START), "heap": 37512, "rssi": -64,
                "ip": "192.168.1.20", "stag": 15, "boots": 17,
                "rst": "Power On", "q": 0, "log": [],
            }))

        if u.path == "/api/state":
            if NO_STATE:
                # 404 is what the current real firmware would do for an unknown route.
                return self.reply(404, json.dumps({"error": "unknown route"}))
            # Shape checked against a live capture from the device
            # (tests/fixtures/esp-state.json):
            #   {"src":"measured","relays":[1,0,1],"fan":2,"fan_src":"intended","age_ms":3739}
            # `fan_src` and `age_ms` were missing here, so anything reading them worked against the
            # device and quietly saw nothing against the stub.
            return self.reply(200, json.dumps({
                "src": "intended" if INTENDED else "measured",
                "relays": [int(relays[1]), int(relays[2]), int(relays[3])],
                "fan": fan_speed,
                # The fan has no optocoupler, so even on a "measured" report its speed is only what
                # the Arduino last intended. The device is honest about this and so is the stub.
                "fan_src": "intended",
                "dim": dim_mode,
                # How stale the Arduino's last serial report is. The device sends this so a consumer
                # can tell a live reading from one left over after the link went quiet.
                "age_ms": int((time.time() - last_report) * 1000),
            }))

        if u.path == "/api/getAlarms":
            return self.reply(200, json.dumps([]))

        if u.path == "/toggleRelay":
            r = need("relay", 1, 3)
            if r is None:
                return self.reply(400, json.dumps({"error": "relay must be 1-3"}))
            relays[r] = not relays[r]
            self.note(f"relay {r} -> {'ON' if relays[r] else 'off'}")
            return self.reply(200, "ok", "text/plain")

        if u.path == "/api/setRelay":
            r = need("relay", 1, 3)
            on = need("on", 0, 1)
            if r is None or on is None:
                return self.reply(400, json.dumps({"error": "need relay=1-3 & on=0|1"}))
            relays[r] = bool(on)
            self.note(f"relay {r} := {'ON' if relays[r] else 'off'}")
            return self.reply(200, "ok", "text/plain")

        if u.path == "/changeSpeed":
            v = need("speed", 0, 4)
            if v is None:
                return self.reply(400, json.dumps({"error": "speed must be 0-4"}))
            fan_speed = v
            self.note(f"fan -> {v}")
            return self.reply(200, "ok", "text/plain")

        if u.path == "/dim":
            v = need("mode", 0, 2)
            if v is None:
                return self.reply(400, json.dumps({"error": "mode must be 0-2"}))
            dim_mode = v
            self.note(f"dimmer -> {v}")
            return self.reply(200, "ok", "text/plain")

        if u.path == "/ACcontrol":
            v = need("button", 0, 11)
            if v is None:
                return self.reply(400, json.dumps({"error": "button must be 0-11"}))
            print(f"[{time.strftime('%H:%M:%S')}] AC button {v} (infrared, not staggered)",
                  flush=True)
            return self.reply(200, "ok", "text/plain")

        if u.path == "/wakeSystem":
            print(f"[{time.strftime('%H:%M:%S')}] wake-on-LAN", flush=True)
            return self.reply(200, "ok", "text/plain")

        return self.reply(404, json.dumps({"error": "unknown route"}))


if __name__ == "__main__":
    mode = ("no /api/state (mimics current firmware)" if NO_STATE
            else "intended state" if INTENDED else "measured state (optocouplers)")
    print(f"esp-stub on 127.0.0.1:8111 — {mode}")
    print("point the daemon at it with:  ORBIT_ESP_HOST=127.0.0.1:8111")
    HTTPServer(("127.0.0.1", 8111), Handler).serve_forever()
