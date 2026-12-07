#!/usr/bin/env python3
"""Orbit's browser bridge: the only thing that carries the API token.

The browser spawns this over native messaging and speaks to it on stdin/stdout. It is the answer to the
one genuinely security-sensitive question in the browser-extension task, so the reasoning is here rather
than in a commit message.

## Why the extension does not hold the token

Orbit's automation API on 127.0.0.1:1799 needs an `X-Orbit-Token` header, and the manifest's own
limitations say it "binds to loopback only and must never be exposed without something authenticating in
front of it". That token is equivalent to mains-relay control: `POST /esp/relay?relay=1` switches a real
relay in the room.

The obvious implementation is to paste the token into the extension's storage and `fetch()` the API. That
was rejected. It puts a credential with that much authority inside the browser — the one process on this
laptop that runs untrusted code from the internet all day — where every future extension bug, and any
compromise of this extension's own storage, reaches the relays. "Loopback is not protection because the
browser is already on loopback" is exactly the threat the token was introduced to stop; handing the token
*to the browser* re-opens it.

## What this does instead

The extension declares no host permission for 127.0.0.1 at all, so it cannot reach the API. This process
can, and it is a deliberately narrow deputy:

  * The host, the port and the two request paths are constants in this file. Nothing in a message from
    the extension can change any of them.
  * The outbound payload is **rebuilt** field by field from an allowlist (`sanitize` below), not
    forwarded. A message that names extra keys loses them.
  * The token is read from ~/.local/state/orbit/api_token (mode 0600) and is never written to stdout,
    never logged, and never sent back to the extension.

So a fully compromised extension gains exactly two abilities: lie about what is playing in a browser tab,
and collect media commands meant for that browser. It cannot call the automation API. That is the point of
the extra process, and it is why this is a bridge rather than a token-delivery service.

## Protocol

Native messaging framing both ways: a 4-byte native-endian length followed by that many bytes of UTF-8
JSON. Firefox caps a message from the host at 1 MB.

From the extension:  {"type": "media", "browser": "firefox", "tabs": [...]}
To the extension:    {"type": "commands", "commands": [...]}
                     {"type": "status", "daemon": false, "error": "..."}
                     {"type": "ping"}                     keeps a Chromium service worker alive

Two threads, because the two directions are independent: the main thread reads stdin and POSTs reports,
and a poll thread holds a long-poll open against the daemon and writes commands out. stdout is shared,
so it is behind a lock.
"""

import http.client
import json
import os
import struct
import sys
import threading
import time

# ── the parts a message from the extension may not influence ────────────────────────────────────────

DAEMON_HOST = "127.0.0.1"
DAEMON_PORT = 1799
PATH_REPORT = "/browser/media"
PATH_COMMANDS = "/browser/commands"

# Matches `BROWSER_KINDS`, `MAX_BROWSER_TABS`, `MAX_TEXT_BYTES` and `MAX_MEDIA_US` in
# daemon/src/plugin/deskmedia.rs. Duplicated on purpose: the daemon validates because it must never
# trust a client, and this validates so a bad message is refused before it becomes a request at all.
BROWSER_KINDS = ("firefox", "chromium")
MAX_TABS = 32
MAX_TEXT = 512
MAX_MEDIA_US = 24 * 3600 * 1_000_000
STATUSES = ("Playing", "Paused", "Stopped")

# Never larger than this from the extension. Native messaging allows 4 GB; a media report is a few
# hundred bytes.
MAX_IN = 1 << 20

# The long poll's own wait. The daemon accepts up to 30s and its HTTP server allows a handler 45s.
POLL_WAIT = 20
# After a failed poll, before trying again. Long enough not to spin against a stopped daemon.
POLL_BACKOFF = 5
HTTP_TIMEOUT = POLL_WAIT + 15

out_lock = threading.Lock()


def log(*parts):
    """stderr only. The browser collects it; stdout is the protocol and must carry nothing else."""
    print("orbit-host:", *parts, file=sys.stderr, flush=True)


def state_dir():
    base = os.environ.get("XDG_STATE_HOME") or os.path.join(
        os.path.expanduser("~"), ".local", "state"
    )
    return os.path.join(base, "orbit")


def read_token():
    """The token, or None.

    Re-read on every use rather than cached: the daemon regenerates it if the file is lost, and a helper
    that cached a stale value would 403 for ever with no clue why. One small read per request on loopback
    is not worth optimising away.
    """
    try:
        with open(os.path.join(state_dir(), "api_token"), "r") as f:
            token = f.read().strip()
        return token if len(token) >= 32 else None
    except OSError:
        return None


# ── framing ─────────────────────────────────────────────────────────────────────────────────────────


def read_message():
    """One message from the browser, or None at EOF."""
    raw = sys.stdin.buffer.read(4)
    if len(raw) != 4:
        return None
    (length,) = struct.unpack("@I", raw)
    if length > MAX_IN:
        raise ValueError(f"the browser sent {length} bytes, over the {MAX_IN} cap")
    body = sys.stdin.buffer.read(length)
    if len(body) != length:
        return None
    return json.loads(body.decode("utf-8"))


def send_message(obj):
    data = json.dumps(obj, separators=(",", ":")).encode("utf-8")
    with out_lock:
        try:
            sys.stdout.buffer.write(struct.pack("@I", len(data)))
            sys.stdout.buffer.write(data)
            sys.stdout.buffer.flush()
        except (BrokenPipeError, ValueError):
            # The browser closed the pipe: it is shutting down, or the extension was disabled. Nothing
            # to recover; exiting is the correct end of this process's life.
            os._exit(0)


# ── the allowlist ───────────────────────────────────────────────────────────────────────────────────


def text(value):
    if not isinstance(value, str):
        return None
    value = value.strip()
    if not value:
        return None
    # Cut on a character boundary, not a byte one, so a clipped title is still valid UTF-8.
    encoded = value.encode("utf-8")[:MAX_TEXT]
    return encoded.decode("utf-8", "ignore") or None


def web_url(value):
    value = text(value)
    if value is None:
        return None
    return value if value.startswith(("https://", "http://")) else None


def micros(value):
    if not isinstance(value, (int, float)) or isinstance(value, bool):
        return 0
    if value != value or value in (float("inf"), float("-inf")):  # NaN, ±Infinity
        return 0
    return max(0, min(MAX_MEDIA_US, int(value)))


def sanitize(msg):
    """Rebuild a report from an allowlist, or raise ValueError.

    Rebuilt rather than filtered: an unknown key cannot survive a construction that never reads it.
    """
    browser = msg.get("browser")
    if browser not in BROWSER_KINDS:
        raise ValueError(f"browser must be one of {BROWSER_KINDS}, got {browser!r}")
    tabs_in = msg.get("tabs")
    if not isinstance(tabs_in, list):
        raise ValueError("tabs must be a list")
    if len(tabs_in) > MAX_TABS:
        raise ValueError(f"{len(tabs_in)} tabs is over the {MAX_TABS} cap")

    tabs = []
    seen = set()
    for t in tabs_in:
        if not isinstance(t, dict):
            raise ValueError("each tab must be an object")
        tab_id = t.get("tab_id")
        if not isinstance(tab_id, int) or isinstance(tab_id, bool):
            raise ValueError(f"tab_id must be an integer, got {tab_id!r}")
        if tab_id in seen:
            raise ValueError(f"tab_id {tab_id} appears twice")
        seen.add(tab_id)
        status = t.get("status")
        if status not in STATUSES:
            raise ValueError(f"status must be one of {STATUSES}, got {status!r}")
        volume = t.get("volume")
        if isinstance(volume, bool) or not isinstance(volume, (int, float)) or volume != volume:
            volume = None
        else:
            volume = max(0.0, min(1.0, float(volume)))
        tabs.append(
            {
                "tab_id": tab_id,
                "url": web_url(t.get("url")),
                "site": text(t.get("site")),
                "title": text(t.get("title")),
                "artist": text(t.get("artist")),
                "album": text(t.get("album")),
                "art": web_url(t.get("art")),
                "status": status,
                "position_us": micros(t.get("position_us")),
                "length_us": micros(t.get("length_us")),
                "volume": volume,
                "muted": bool(t.get("muted")),
                "can_seek": bool(t.get("can_seek")),
            }
        )
    # The focused tab, if the extension reported one. Rebuilt field by field like everything else —
    # this is the payload that will become a link on the user's phone, so it gets the same treatment as
    # a media report and not a shortcut.
    active_in = msg.get("active")
    active = None
    if isinstance(active_in, dict):
        u = web_url(active_in.get("url"))
        if u:
            active = {"url": u, "title": text(active_in.get("title"))}

    return {"browser": browser, "tabs": tabs, "active": active}


# ── talking to the daemon ───────────────────────────────────────────────────────────────────────────


def post(path, body, timeout):
    """POST to the automation API. `path` is one of the two constants above and never comes from input."""
    token = read_token()
    if token is None:
        raise RuntimeError(
            f"no API token in {state_dir()}/api_token — is orbitd running? "
            "The daemon writes it at startup, mode 0600."
        )
    conn = http.client.HTTPConnection(DAEMON_HOST, DAEMON_PORT, timeout=timeout)
    try:
        conn.request(
            "POST",
            path,
            body=body.encode("utf-8"),
            headers={
                "Host": f"{DAEMON_HOST}:{DAEMON_PORT}",
                "Content-Type": "application/json",
                "X-Orbit-Token": token,
                "Connection": "close",
            },
        )
        response = conn.getresponse()
        return response.status, response.read().decode("utf-8", "replace")
    finally:
        conn.close()


class DaemonHealth:
    """Reports a lost daemon to the extension once per transition, not once per attempt."""

    def __init__(self):
        self.up = None

    def note(self, up, error=""):
        if up == self.up:
            return
        self.up = up
        if up:
            log("the daemon is answering")
        else:
            log("the daemon is not answering:", error)
        send_message({"type": "status", "daemon": bool(up), "error": error})


health = DaemonHealth()


def poll_loop():
    """Hold a long poll open for per-tab commands and write them out as they arrive.

    A long poll and not an interval poll: a pause pressed on the phone returns this request in
    milliseconds, while an idle laptop costs one request every POLL_WAIT seconds.

    `after` starts as None, which tells the daemon "I have just connected - give me the current sequence
    number and no commands". Replaying whatever queued up while the browser was closed would pause a
    video the moment it was opened.

    The query string is built here from a constant and an `int()`, so the request target stays one of the
    two paths at the top of this file with nothing from the extension anywhere in it.
    """
    after = None
    while True:
        path = PATH_COMMANDS + f"?wait={POLL_WAIT}" + ("" if after is None else f"&after={int(after)}")
        try:
            status, body = post(path, "", HTTP_TIMEOUT)
        except Exception as e:  # noqa: BLE001
            health.note(False, f"{type(e).__name__}: {e}")
            time.sleep(POLL_BACKOFF)
            continue
        if status != 200:
            health.note(False, f"HTTP {status}: {body[:200]}")
            time.sleep(POLL_BACKOFF)
            continue
        health.note(True)
        try:
            answer = json.loads(body)
        except ValueError:
            time.sleep(POLL_BACKOFF)
            continue
        after = answer.get("seq", after)
        commands = answer.get("commands") or []
        send_message({"type": "commands", "commands": commands} if commands else {"type": "ping"})


def main():
    threading.Thread(target=poll_loop, daemon=True).start()
    log("started; bridging to", f"{DAEMON_HOST}:{DAEMON_PORT}")
    while True:
        try:
            msg = read_message()
        except (ValueError, struct.error) as e:
            log("unreadable message from the browser:", e)
            return
        if msg is None:
            log("the browser closed the pipe; exiting")
            return
        if not isinstance(msg, dict) or msg.get("type") != "media":
            continue
        try:
            payload = sanitize(msg)
        except ValueError as e:
            # Refused here rather than passed to the daemon to refuse. Same answer, but the log line
            # names the extension as the source, which is where the bug would be.
            log("refusing a malformed report:", e)
            continue
        try:
            status, body = post(PATH_REPORT, json.dumps(payload, separators=(",", ":")), 10)
        except Exception as e:  # noqa: BLE001
            health.note(False, f"{type(e).__name__}: {e}")
            continue
        if status != 200:
            health.note(False, f"HTTP {status}: {body[:200]}")
        else:
            health.note(True)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
