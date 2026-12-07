#!/usr/bin/env python3
"""
hyperhdr.py — client for the HyperHDR JSON API, and the reference for how the
Rust daemon should drive ambient lighting.

Why this exists (PROJECT_PLAN §1.8): WLED's HTTP API is effectively unavailable while
HyperHDR streams to it — confirmed by A/B on the real device, 0/15 requests answered
while streaming vs 14/15 when stopped (RECON §6.3, and the
project's own WledApi.kt already documents the `lor` workaround). HyperHDR owns
the device. We go through HyperHDR, always.

Auth: none needed. HyperHDR has localApiAuth:false, so 127.0.0.1:19444 is open
to local clients (RECON §6.3).

Priority model (verified on this machine 2026-08-14):
  LOWER number = HIGHER precedence.
  The screen grabber sits at 245. Injecting at any number < 245 overrides it;
  the grabber goes visible:false but stays active:true, and clearing our
  priority restores it automatically. There is NO state to save or restore.

Usage:
  ./hyperhdr.py status
  ./hyperhdr.py color 255 0 0 [--priority 100] [--duration 3]
  ./hyperhdr.py effect "Rainbow swirl" [--priority 100]
  ./hyperhdr.py clear [--priority 100]
  ./hyperhdr.py flash 0 120 255 [--duration 1.5]   # notification-style blip
  ./hyperhdr.py effects                            # list available effects
  ./hyperhdr.py selftest                           # prove override + release
"""
import argparse, json, socket, sys, time

HOST, PORT = "127.0.0.1", 19444
GRABBER_PRIORITY = 245
DEFAULT_PRIORITY = 100          # comfortably above the grabber
ORIGIN = "PhoneIntegration"


class HyperHDRError(RuntimeError):
    pass


def call(cmd: dict, timeout: float = 6.0) -> dict:
    """One request/response over the line-delimited JSON socket."""
    try:
        s = socket.create_connection((HOST, PORT), timeout=timeout)
    except OSError as e:
        raise HyperHDRError(f"cannot reach HyperHDR at {HOST}:{PORT} ({e}). "
                            "Is the hyperhdr process running?") from e
    with s:
        s.sendall((json.dumps(cmd) + "\n").encode())
        s.settimeout(timeout)
        buf = b""
        try:
            while b"\n" not in buf:
                chunk = s.recv(65536)
                if not chunk:
                    break
                buf += chunk
        except socket.timeout:
            raise HyperHDRError(f"timed out waiting for reply to {cmd.get('command')!r}")
    line = buf.split(b"\n", 1)[0]
    if not line:
        raise HyperHDRError("empty reply")
    r = json.loads(line)
    if not r.get("success", False):
        raise HyperHDRError(f"{cmd.get('command')} failed: {r.get('error')}")
    return r


def serverinfo() -> dict:
    return call({"command": "serverinfo"})["info"]


def set_color(rgb, priority=DEFAULT_PRIORITY, origin=ORIGIN, duration=None):
    cmd = {"command": "color", "color": list(rgb),
           "priority": priority, "origin": origin}
    if duration:                       # milliseconds; HyperHDR auto-clears
        cmd["duration"] = int(duration * 1000)
    return call(cmd)


def set_effect(name, priority=DEFAULT_PRIORITY, origin=ORIGIN, duration=None):
    cmd = {"command": "effect", "effect": {"name": name},
           "priority": priority, "origin": origin}
    if duration:
        cmd["duration"] = int(duration * 1000)
    return call(cmd)


def clear(priority=DEFAULT_PRIORITY):
    return call({"command": "clear", "priority": priority})


def priorities():
    return serverinfo().get("priorities", [])


def visible_source():
    for p in priorities():
        if p.get("visible"):
            return p
    return None


# ------------------------------------------------------------------ commands
def cmd_status(a):
    info = serverinfo()
    print(f"instances : {[i['friendly_name'] for i in info.get('instance', [])]}")
    print(f"autoselect: {info.get('priorities_autoselect')}")
    print("components:")
    for c in info.get("components", []):
        print(f"    {'on ' if c['enabled'] else 'off'} {c['name']}")
    print("priorities (lower number wins):")
    for p in priorities():
        mark = "<-- VISIBLE" if p.get("visible") else ""
        print(f"    {p['priority']:<5} {p.get('componentId','?'):<15} "
              f"owner={str(p.get('owner'))[:30]:<30} {mark}")


def cmd_color(a):
    set_color((a.r, a.g, a.b), a.priority, duration=a.duration)
    print(f"set rgb({a.r},{a.g},{a.b}) at priority {a.priority}"
          + (f" for {a.duration}s" if a.duration else " (held until cleared)"))


def cmd_effect(a):
    set_effect(a.name, a.priority, duration=a.duration)
    print(f"started effect {a.name!r} at priority {a.priority}")


def cmd_clear(a):
    clear(a.priority)
    print(f"cleared priority {a.priority}")


def cmd_flash(a):
    """Notification-style blip: inject, hold, release. The pattern §1.8 wants."""
    set_color((a.r, a.g, a.b), a.priority)
    time.sleep(a.duration)
    clear(a.priority)
    print(f"flashed rgb({a.r},{a.g},{a.b}) for {a.duration}s at priority {a.priority}")


def cmd_effects(a):
    for e in serverinfo().get("effects", []):
        print(" ", e.get("name"))


def cmd_selftest(a):
    """Prove the override/release contract that §1.8 depends on."""
    print("1. baseline")
    v = visible_source()
    print(f"   visible: prio={v['priority']} comp={v.get('componentId')}")
    base_comp = v.get("componentId")

    print("2. inject red at priority 100")
    set_color((255, 0, 0), 100)
    time.sleep(1.2)
    v = visible_source()
    inj_ok = v and v["priority"] == 100
    grabber = [p for p in priorities() if p["priority"] == GRABBER_PRIORITY]
    demoted = bool(grabber and not grabber[0].get("visible")
                   and grabber[0].get("active"))
    print(f"   visible: prio={v['priority']} comp={v.get('componentId')}")
    print(f"   grabber demoted but still active: {demoted}")

    print("3. clear priority 100")
    clear(100)
    time.sleep(1.2)
    v = visible_source()
    restored = v and v.get("componentId") == base_comp
    print(f"   visible: prio={v['priority']} comp={v.get('componentId')}")

    ok = inj_ok and demoted and restored
    print(f"\nSELFTEST {'PASS' if ok else 'FAIL'} — "
          f"override={inj_ok} demote={demoted} auto-restore={restored}")
    return 0 if ok else 1


def main():
    p = argparse.ArgumentParser(description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)

    sub.add_parser("status").set_defaults(fn=cmd_status)
    sub.add_parser("effects").set_defaults(fn=cmd_effects)
    sub.add_parser("selftest").set_defaults(fn=cmd_selftest)

    c = sub.add_parser("color"); c.add_argument("r", type=int); c.add_argument("g", type=int)
    c.add_argument("b", type=int); c.add_argument("--priority", type=int, default=DEFAULT_PRIORITY)
    c.add_argument("--duration", type=float); c.set_defaults(fn=cmd_color)

    e = sub.add_parser("effect"); e.add_argument("name")
    e.add_argument("--priority", type=int, default=DEFAULT_PRIORITY)
    e.add_argument("--duration", type=float); e.set_defaults(fn=cmd_effect)

    f = sub.add_parser("flash"); f.add_argument("r", type=int); f.add_argument("g", type=int)
    f.add_argument("b", type=int); f.add_argument("--priority", type=int, default=DEFAULT_PRIORITY)
    f.add_argument("--duration", type=float, default=1.0); f.set_defaults(fn=cmd_flash)

    x = sub.add_parser("clear"); x.add_argument("--priority", type=int, default=DEFAULT_PRIORITY)
    x.set_defaults(fn=cmd_clear)

    a = p.parse_args()
    try:
        sys.exit(a.fn(a) or 0)
    except HyperHDRError as e:
        print(f"ERROR: {e}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
