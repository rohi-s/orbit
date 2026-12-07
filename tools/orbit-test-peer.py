#!/usr/bin/env python3
"""
orbit-test-peer.py — a synthetic Orbit peer, for testing the daemon without the phone.

WHY THIS EXISTS
---------------
The loopback self-test (`orbitctl selftest`) proves the TLS handshake and the framing, but
it connects the daemon to itself. That is exactly the blind spot that hid the asymmetric
handshake bug in Phase 1: the daemon read the peer's identity and never sent its own, and
because *both* ends of the loopback were the same broken implementation, the test passed
while the phone got an immediate EOF.

A second, independent implementation is the only thing that catches that class of bug. This
is that second implementation — deliberately in a different language, with no shared code.

It also makes the whole Phase 3 wire surface testable on the laptop alone: notifications,
media sessions, cost reports and file transfer in both directions.

USAGE
-----
    ./orbit-test-peer.py listen                 # wait for an announce, connect, stay open
    ./orbit-test-peer.py notify                 # connect and post a few notifications
    ./orbit-test-peer.py media                  # connect and report a playing track
    ./orbit-test-peer.py cost                   # send a plugin-cost report
    ./orbit-test-peer.py recv                   # accept a file the laptop offers
    ./orbit-test-peer.py send <path>            # offer a file to the laptop
    ./orbit-test-peer.py scan <photo>           # send a photo to be scanned as a document
    ./orbit-test-peer.py hostile                # adversarial offers; all must be refused
    ./orbit-test-peer.py input                  # drive remote input (harmless events only)
    ./orbit-test-peer.py unnotify                # withdraw them again, as clearing the phone shade does
    ./orbit-test-peer.py webcam [secs]          # stream H.264 into the laptop's /dev/video9
    ./orbit-test-peer.py mirror [secs]          # stream H.264 as phone->laptop mirroring
    ./orbit-test-peer.py recv-mirror [secs] [target] [out.png]
                                                # RECEIVE the laptop's screen; empty target
                                                # means a new virtual monitor
    ./orbit-test-peer.py all                    # notify + media + cost, then idle

The peer keeps its identity in tools/.testpeer/ so the laptop's TOFU pin stays valid across
runs. Delete that directory to look like a brand-new device.
"""
import base64
import hashlib
import json
import os
import socket
import ssl
import subprocess
import sys
import threading
import time

PORT = 5290
PROTOCOL_VERSION = 1
HERE = os.path.dirname(os.path.abspath(__file__))
STATE = os.path.join(HERE, ".testpeer")
CERT = os.path.join(STATE, "cert.pem")
KEY = os.path.join(STATE, "key.pem")
IDFILE = os.path.join(STATE, "device_id")
CHUNK = 64 * 1024


def log(*a):
    print(f"[{time.strftime('%H:%M:%S')}]", *a, flush=True)


def ensure_identity():
    """Self-signed EC cert, generated once and reused.

    Reused deliberately: the laptop pins the fingerprint on first pair (TOFU), so a
    freshly generated cert every run would look like a different device impersonating this
    one — which is the correct behaviour on the laptop's part and a nuisance for testing.
    """
    os.makedirs(STATE, exist_ok=True)
    if not (os.path.exists(CERT) and os.path.exists(KEY)):
        log("generating a test-peer certificate (once)")
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "ec",
             "-pkeyopt", "ec_paramgen_curve:prime256v1",
             "-keyout", KEY, "-out", CERT, "-days", "3650", "-nodes",
             "-subj", "/CN=orbit-test-peer"],
            check=True, capture_output=True)
    if not os.path.exists(IDFILE):
        with open(IDFILE, "w") as f:
            f.write(os.urandom(16).hex())
    with open(IDFILE) as f:
        return f.read().strip()


DEVICE_ID = ensure_identity()

PLUGINS = ["ping", "battery-phone", "clipboard", "notification",
           "media", "filetransfer", "plugin-cost"]


def local_addrs():
    out = []
    try:
        r = subprocess.run(["ip", "-4", "-o", "addr", "show"],
                           capture_output=True, text=True).stdout
        for line in r.splitlines():
            parts = line.split()
            if len(parts) > 3 and "/" in parts[3]:
                ip = parts[3].split("/")[0]
                if not ip.startswith("127."):
                    out.append(ip)
    except Exception:
        pass
    return out


def identity_packet():
    return {
        "type": "identity",
        "device_id": DEVICE_ID,
        "device_name": "TestPeer",
        "device_type": "phone",
        "protocol_version": PROTOCOL_VERSION,
        "tcp_port": PORT,
        # Free-form by design (§3.1). A shape the laptop will not choke on but that is
        # clearly not a real phone, so nothing mistakes this for one.
        "capabilities": {"synthetic": True, "note": "orbit-test-peer.py"},
        "plugins": PLUGINS,
        "addresses": local_addrs(),
    }


class Peer:
    """One connection to the laptop.

    Role inversion matters here and is easy to get backwards: the *announcer* is the TLS
    server. The laptop announces, so the laptop is the server and this is the client.
    """

    def __init__(self, host):
        self.host = host
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        # The daemon has no CA — it pins fingerprints (TOFU). Verifying a hostname or a
        # chain here would be verifying something that does not exist.
        ctx.check_hostname = False
        ctx.verify_mode = ssl.CERT_NONE
        ctx.load_cert_chain(CERT, KEY)
        raw = socket.create_connection((host, PORT), timeout=10)
        self.sock = ctx.wrap_socket(raw, server_hostname=None)
        self.f = self.sock.makefile("rwb")
        self.peer_name = "?"
        self.lock = threading.Lock()
        self.inbound = {}          # transfer id -> receive state
        self.awaiting_accept = {}  # transfer id -> offset, once accepted
        self.accept_names = {}     # transfer id -> the name the laptop actually used
        self.stop = False

    def send(self, pkt):
        line = (json.dumps(pkt) + "\n").encode()
        with self.lock:
            self.f.write(line)
            self.f.flush()

    def plugin(self, name, body):
        self.send({"type": "plugin", "plugin": name, "body": body})

    def handshake(self):
        # Send first, then read. Both directions send unconditionally — the asymmetric
        # version of this is precisely the Phase 1 bug this script exists to catch.
        self.send(identity_packet())
        line = self.f.readline()
        if not line:
            raise RuntimeError(
                "laptop closed the connection without sending its identity. "
                "That is the asymmetric-handshake bug; check discovery::handle_incoming.")
        pkt = json.loads(line)
        if pkt.get("type") != "identity":
            raise RuntimeError(f"expected identity, got {pkt.get('type')}")
        self.peer_name = pkt.get("device_name", "?")
        log(f"connected to {self.peer_name} "
            f"(protocol v{pkt.get('protocol_version')}, "
            f"{len(pkt.get('plugins', []))} plugins)")
        return pkt

    def reader(self):
        while not self.stop:
            try:
                line = self.f.readline()
            except Exception as e:
                log("read ended:", e)
                return
            if not line:
                log("laptop closed the connection")
                return
            try:
                pkt = json.loads(line)
            except Exception:
                continue
            t = pkt.get("type")
            if t == "ping":
                self.send({"type": "pong", "nonce": pkt["nonce"]})
            elif t == "plugin":
                self.on_plugin(pkt.get("plugin"), pkt.get("body") or {})

    def on_plugin(self, name, body):
        op = body.get("op", "")
        if name == "clipboard":
            log(f"clipboard <- {body.get('text','')[:60]!r}")
        elif name == "plugin-cost" and op == "request":
            log("cost report requested")
            self.send_cost()
        elif name == "notification":
            log(f"notification {op} {body.get('key','')} "
                f"{body.get('text', body.get('index',''))}")
        elif name == "media":
            log(f"media command {body.get('action')} value={body.get('value')}")
        elif name == "filetransfer":
            self.on_filetransfer(op, body)
        else:
            log(f"plugin {name}: {json.dumps(body)[:120]}")

    # ── file transfer ────────────────────────────────────────────────────────
    def on_filetransfer(self, op, body):
        tid = body.get("id", "")
        if op == "offer":
            name = os.path.basename(body.get("name", "unnamed"))
            size = body.get("size", 0)
            dest = os.path.join(STATE, "received")
            os.makedirs(dest, exist_ok=True)
            path = os.path.join(dest, name + ".part")
            log(f"offer: {name} ({size} bytes) -> {path}")
            self.inbound[tid] = {
                "f": open(path, "wb"), "h": hashlib.sha256(),
                "got": 0, "size": size, "path": path, "name": name,
            }
            self.plugin("filetransfer", {"op": "accept", "id": tid, "offset": 0})
        elif op == "chunk":
            t = self.inbound.get(tid)
            if not t:
                return
            data = base64.b64decode(body["data"])
            off = body.get("offset")
            if off is not None and off != t["got"]:
                log(f"OUT OF ORDER: expected {t['got']}, got {off} — "
                    f"this is the bug ordered dispatch was meant to fix")
            t["f"].write(data)
            t["h"].update(data)
            t["got"] += len(data)
        elif op == "done":
            t = self.inbound.pop(tid, None)
            if not t:
                return
            t["f"].close()
            actual = t["h"].hexdigest()
            claimed = (body.get("sha256") or "").lower()
            ok = actual == claimed
            final = t["path"][:-5]
            os.replace(t["path"], final)
            log(f"received {t['name']}: {t['got']}/{t['size']} bytes, "
                f"sha256 {'MATCH' if ok else 'MISMATCH'}")
            if not ok:
                log(f"  expected {claimed}\n  actual   {actual}")
        elif op == "accept":
            self.awaiting_accept[tid] = body.get("offset", 0)
            if "name" in body:
                self.accept_names[tid] = body["name"]
        elif op == "reject":
            log(f"laptop rejected the transfer: {body.get('reason')}")
            self.awaiting_accept[tid] = -1
        elif op == "error":
            log(f"transfer error: {body.get('reason')}")
            self.awaiting_accept[tid] = -1
        elif op == "progress":
            pass

    def send_file(self, path, purpose="", doc_id=""):
        tid = f"tp-{int(time.time()*1000)}"
        size = os.path.getsize(path)
        name = os.path.basename(path)
        log(f"offering {name} ({size} bytes)")
        offer = {
            "op": "offer", "id": tid, "name": name, "size": size,
            **({"doc_id": doc_id} if doc_id else {}),
            "mime": "application/octet-stream", "chunk_size": CHUNK,
        }
        if purpose:
            offer["purpose"] = purpose
        self.plugin("filetransfer", offer)
        for _ in range(200):  # 20s
            if tid in self.awaiting_accept:
                break
            time.sleep(0.1)
        off = self.awaiting_accept.pop(tid, -1)
        if off < 0:
            log("not accepted; giving up")
            return
        h = hashlib.sha256()
        sent = 0
        seq = 0
        with open(path, "rb") as f:
            if off:
                # Hash the prefix the receiver already has: the hash covers the whole
                # file, so a resume cannot skip it.
                left = off
                while left:
                    b = f.read(min(CHUNK, left))
                    if not b:
                        break
                    h.update(b)
                    left -= len(b)
                sent = off
            while True:
                b = f.read(CHUNK)
                if not b:
                    break
                h.update(b)
                self.plugin("filetransfer", {
                    "op": "chunk", "id": tid, "seq": seq, "offset": sent,
                    "data": base64.b64encode(b).decode(),
                })
                sent += len(b)
                seq += 1
        self.plugin("filetransfer", {"op": "done", "id": tid, "sha256": h.hexdigest()})
        log(f"sent {sent} bytes, sha256 {h.hexdigest()[:16]}…")

    # ── synthetic data ───────────────────────────────────────────────────────
    def send_notifications(self):
        now = int(time.time() * 1000)
        # Chosen to exercise every branch of the categoriser, including the two that must
        # be *demoted rather than dropped* — promo and other-low.
        samples = [
            ("call",  "com.samsung.android.dialer", "Phone",    "Ananya",
             "Incoming call", "call", 5, [{"index": 0, "title": "Answer"},
                                          {"index": 1, "title": "Decline"}]),
            ("msg",   "com.whatsapp",  "WhatsApp", "Rohit's team",
             "the build is green", "msg", 4, [{"index": 0, "title": "Reply",
                                              "is_reply": True}]),
            ("email", "com.google.android.gm", "Gmail", "Invoice #4412",
             "Payment received", "email", 3, []),
            ("promo", "com.shop.app", "ShopApp", "70% OFF EVERYTHING",
             "today only!!", "promo", 2, []),
            ("prog",  "com.android.providers.downloads", "Downloads",
             "movie.mkv", "43%", "progress", 2, []),
            ("plain", "com.some.app", "SomeApp", "No category set",
             "importance low", None, 1, []),
        ]
        for tag, pkg, app, title, text, cat, imp, actions in samples:
            body = {
                "op": "post",
                "key": f"0|{pkg}|1|null|10123-{tag}",
                "package": pkg, "app_name": app,
                "title": title, "text": text,
                "when": now, "ongoing": tag == "prog", "clearable": tag != "prog",
                "android_importance": imp,
                "actions": actions,
            }
            if cat:
                body["android_category"] = cat
            self.plugin("notification", body)
            time.sleep(0.05)
        log(f"posted {len(samples)} notifications")

    def send_media(self):
        self.plugin("media", {"op": "state", "sessions": [{
            "key": "com.spotify.music/0",
            "package": "com.spotify.music", "app_name": "Spotify",
            "title": "Test Track", "artist": "Test Artist", "album": "Test Album",
            "duration_ms": 215000, "position_ms": 61000,
            "position_at": int(time.time() * 1000),
            "playing": True, "can_seek": True, "volume": 9, "volume_max": 15,
        }]})
        log("reported a playing media session")

    def send_cost(self):
        # Deliberately WITHOUT the `current` block, to prove the daemon reports
        # `phone_ma: null` and says "calibrating" rather than inventing a figure. Run
        # `cost --calibrated` to see the other path.
        body = {
            "op": "report",
            "uptime_secs": 3600,
            "app": {"tx_bytes": 148231, "rx_bytes": 20114,
                    "tx_bytes_per_hour": 148231, "rx_bytes_per_hour": 20114,
                    "rss_bytes": 41295872, "cpu_secs": 12.4, "wakelock_secs": 0},
            "plugins": {
                "battery-phone": {"tx_bytes": 1800, "rx_bytes": 0, "packets": 12},
                "notification": {"tx_bytes": 64000, "rx_bytes": 400, "packets": 130},
                "media": {"tx_bytes": 48000, "rx_bytes": 200, "packets": 96},
                "clipboard": {"tx_bytes": 900, "rx_bytes": 900, "packets": 6},
            },
        }
        if "--calibrated" in sys.argv:
            body["current"] = {
                "connected_ma": -142.0, "connected_samples": 91,
                "idle_ma": -128.0, "idle_samples": 74,
                "attributable_ma": 14.0,
            }
            log("sending a CALIBRATED cost report")
        self.plugin("plugin-cost", body)
        log("sent a plugin-cost report")

    def hostile(self):
        """Adversarial offers. These must all be refused, with a reason.

        The path-traversal case is the one that matters: `name` comes straight off the wire
        and is used to build a destination path, so `sanitise_name` in the daemon is the
        only thing between a peer and an arbitrary file write. A test that only exercises
        well-behaved peers would never touch it.
        """
        cases = [
            ("traversal-up",    "../../../../tmp/orbit-escaped.txt"),
            ("traversal-home",  "../.bashrc"),
            ("absolute",        "/tmp/orbit-absolute.txt"),
            ("dotdot",          ".."),
            ("empty",           ""),
            ("huge",            "x" * 500),
        ]
        for tag, name in cases:
            tid = f"evil-{tag}"
            self.plugin("filetransfer", {
                "op": "offer", "id": tid, "name": name, "size": 10,
                "mime": "text/plain", "chunk_size": CHUNK,
            })
            time.sleep(0.4)
            verdict = self.awaiting_accept.pop(tid, None)
            effective = self.accept_names.pop(tid, None)
            if verdict is None:
                log(f"  {tag:<16} NO ANSWER  <- daemon must always answer an offer")
            elif verdict == -1:
                log(f"  {tag:<16} refused    (fine)")
            else:
                # The property that matters is containment, not refusal. Reducing
                # `../../etc/passwd` to `passwd` inside the destination directory is a
                # correct outcome; what would be a bug is the daemon keeping any part of
                # the path, so that is what this checks.
                bad = effective is None or "/" in effective or effective.startswith("..")
                log(f"  {tag:<16} accepted as {effective!r} "
                    f"{'<- BUG: path survived sanitising' if bad else '(contained)'}")
            # Withdraw so the daemon is not left holding an abandoned transfer; the
            # reaper would clean it up eventually, but a test should not rely on that.
            self.plugin("filetransfer", {"op": "cancel", "id": tid,
                                         "reason": "hostile-offer test finished"})

        # A transfer whose stated hash does not match the bytes. The daemon must delete the
        # partial rather than leave a corrupt file looking finished.
        tid = "evil-badhash"
        payload = b"A" * 1000
        self.plugin("filetransfer", {
            "op": "offer", "id": tid, "name": "corrupt-on-purpose.bin",
            "size": len(payload), "mime": "application/octet-stream",
            "chunk_size": CHUNK,
        })
        time.sleep(0.6)
        if self.awaiting_accept.pop(tid, -1) < 0:
            log("  badhash          offer refused; cannot test verification")
        else:
            self.plugin("filetransfer", {
                "op": "chunk", "id": tid, "seq": 0, "offset": 0,
                "data": base64.b64encode(payload).decode(),
            })
            self.plugin("filetransfer", {
                "op": "done", "id": tid, "sha256": "0" * 64,
            })
            log("  badhash          sent 1000 bytes with a deliberately wrong sha256")

        # Overrunning the offered size must be caught, not silently written.
        tid = "evil-overrun"
        self.plugin("filetransfer", {
            "op": "offer", "id": tid, "name": "overrun.bin", "size": 100,
            "mime": "application/octet-stream", "chunk_size": CHUNK,
        })
        time.sleep(0.6)
        if self.awaiting_accept.pop(tid, -1) >= 0:
            self.plugin("filetransfer", {
                "op": "chunk", "id": tid, "seq": 0, "offset": 0,
                "data": base64.b64encode(b"B" * 5000).decode(),
            })
            log("  overrun          sent 5000 bytes against a 100-byte offer")
        time.sleep(1.0)

    def remove_notifications(self):
        """Withdraw the notifications this peer posted, as a phone does when you clear its shade.

        Tests the half of two-way sync that does not need a mouse: the laptop's desktop bubble
        must disappear too. Otherwise clearing on the phone leaves it sitting in GNOME's tray and
        the two devices disagree about what is outstanding — which is the exact problem
        notification sync exists to solve.
        """
        keys = [
            "0|com.samsung.android.dialer|1|null|10123-call",
            "0|com.whatsapp|1|null|10123-msg",
            "0|com.google.android.gm|1|null|10123-email",
            "0|com.shop.app|1|null|10123-promo",
            "0|com.android.providers.downloads|1|null|10123-prog",
            "0|com.some.app|1|null|10123-plain",
        ]
        for k in keys:
            self.plugin("notification", {"op": "removed", "key": k})
            time.sleep(0.05)
        log(f"withdrew {len(keys)} notifications")

    def send_otp(self):
        """A real OTP plus the false positives a naive detector would trip on."""
        cases = [
            ("HDFC Bank", "HDFC Bank", "774411 is your OTP for a payment of Rs 5000. Do not share."),
            ("Amazon", "Amazon", "Your order 4821 has shipped and arrives tomorrow"),
            ("Samsung Health", "Samsung Health", "You walked 12345 steps today"),
        ]
        for i, (app, title, text) in enumerate(cases):
            self.plugin("notification", {
                "op": "post", "key": f"otp-test-{i}", "package": f"com.test.{i}",
                "app_name": app, "title": title, "text": text,
                "android_category": "msg", "android_importance": 4, "actions": [],
            })
            time.sleep(0.15)
        log(f"sent {len(cases)} notifications (1 real OTP, 2 decoys)")

    def send_input(self):
        """Drive remote input over the control plane.

        Deliberately harmless: zero-distance pointer motion and Shift press/release, which the
        compositor accepts and which change nothing on screen. Typing real text would land in
        whatever window happens to be focused, which is not something a test should do to
        someone's session.

        The point is to prove the *plugin dispatch* — that a peer can reach the input session and
        that the daemon refuses cleanly when it is disabled.
        """
        cases = [
            ("pointer relative", {"op": "pointer", "mode": "relative", "dx": 0.0, "dy": 0.0}),
            ("pointer absolute", {"op": "pointer", "mode": "absolute", "x": 960.0, "y": 540.0}),
            ("key shift down",   {"op": "key", "keysym": 0xffe1, "pressed": True}),
            ("key shift up",     {"op": "key", "keysym": 0xffe1, "pressed": False}),
            ("scroll 0 steps",   {"op": "scroll", "axis": 0, "steps": 0}),
            ("touch down",       {"op": "touch", "action": "down", "slot": 0,
                                  "x": 100.0, "y": 100.0}),
            ("touch up",         {"op": "touch", "action": "up", "slot": 0}),
            ("bogus op",         {"op": "teleport"}),
            ("text too long",    {"op": "text", "text": "x" * 5000}),
        ]
        for label, body in cases:
            self.plugin("input", body)
            time.sleep(0.08)
        log(f"sent {len(cases)} input events "
            f"(check `orbitctl snapshot` for applied vs refused counts)")

    def send_clipboard(self, text):
        self.plugin("clipboard", {"op": "text", "text": text,
                                  "at": int(time.time() * 1000)})


def bulk_stream(kind, secs=10, width=720, height=1600, fps=30):
    """Open the bulk plane and push real H.264 into it.

    This is the only way to test the streaming path without the phone, and it tests the part
    most likely to be wrong: the *framing*. The control plane is newline-JSON, the bulk plane
    is 4-byte-big-endian length prefixes, and the switch between them happens mid-connection
    after a single JSON line. An implementation that got that boundary wrong would still
    connect, still look healthy, and produce nothing.

    Frames are generated by gst-launch rather than replayed from a file so the stream carries
    real SPS/PPS and periodic IDRs, which is what the laptop's decoder actually needs.
    """
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    ctx.load_cert_chain(CERT, KEY)
    host = os.environ.get("ORBIT_HOST", "127.0.0.1")
    sock = ctx.wrap_socket(socket.create_connection((host, PORT), timeout=10),
                           server_hostname=None)
    f = sock.makefile("rwb")

    # One JSON line to choose the plane, then binary for the rest of the connection.
    f.write((json.dumps({
        "type": "bulk_open", "device_id": DEVICE_ID, "stream": kind,
        "width": width, "height": height, "fps": fps,
    }) + "\n").encode())
    f.flush()
    # The laptop writes its OWN identity immediately after the TLS handshake, before it has
    # read anything and therefore before it knows which plane this connection is. So the first
    # line here is always an identity packet, and the BulkAccept is the second. Skipping the
    # identity is not optional — reading the accept from the wrong line makes a working stream
    # look like a refusal with no reason attached, which is exactly how this was first seen.
    ack = None
    for _ in range(3):
        line = f.readline()
        if not line:
            log("laptop closed the connection during bulk negotiation")
            return
        pkt = json.loads(line)
        if pkt.get("type") == "identity":
            log(f"  (laptop identity: {pkt.get('device_name')})")
            continue
        ack = pkt
        break
    if not ack or not ack.get("ok", False):
        log(f"laptop refused the bulk stream: {(ack or {}).get('reason') or 'no accept'}")
        return
    log(f"bulk plane accepted for {kind} at {width}x{height}@{fps}")

    # Annex-B byte stream, whole access units, with SPS/PPS repeated so a late joiner can
    # decode without waiting for the next natural IDR.
    gst = subprocess.Popen([
        "gst-launch-1.0", "-q",
        "videotestsrc", "pattern=ball", "is-live=true",
        "!", f"video/x-raw,format=NV12,width={width},height={height},framerate={fps}/1",
        "!", "vapostproc", "!", "vah264lpenc", "bitrate=4000", "key-int-max=30",
        "!", "h264parse", "config-interval=-1",
        "!", "video/x-h264,stream-format=byte-stream,alignment=au",
        "!", "fdsink", "fd=1",
    ], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)

    frames = sent = 0
    acc = b""
    deadline = time.time() + secs
    try:
        while time.time() < deadline:
            # read1, NOT read: BufferedReader.read(n) blocks until it has all n bytes, and at
            # this bitrate 32 KiB takes about six seconds to accumulate. The first frame
            # therefore never left within the test window, which looked exactly like the
            # framing being broken. read1 returns whatever one syscall gives.
            chunk = gst.stdout.read1(32768)
            if not chunk:
                break
            acc += chunk
            # Split on start codes and send each complete access unit as one frame.
            while True:
                nxt = acc.find(b"\x00\x00\x00\x01", 4)
                if nxt < 0:
                    break
                unit, acc = acc[:nxt], acc[nxt:]
                if unit:
                    f.write(len(unit).to_bytes(4, "big"))
                    f.write(unit)
                    frames += 1
                    sent += len(unit)
            f.flush()
    except (BrokenPipeError, ConnectionResetError) as e:
        log(f"laptop closed the bulk stream: {e}")
    finally:
        gst.terminate()
        try:
            sock.close()
        except Exception:
            pass
    rate = sent * 8 / secs / 1e6 if secs else 0
    log(f"sent {frames} access units, {sent} bytes in ~{secs}s = {rate:.2f} Mbps")


def recv_mirror(secs=10, target="", out="mirror.png", width=720, height=1600, fps=30):
    """Receive laptop->phone video and decode a frame, proving the whole path.

    This is the direction where *we* are the consumer, which is the half that cannot be tested
    by inspection: `mirror-out` only works if the daemon opened a Mutter ScreenCast session,
    got a PipeWire node, encoded it, and split the result on access-unit boundaries correctly.
    Decoding a real PNG out the other end is the only thing that demonstrates all four.

    An empty `target` asks for a NEW virtual monitor (phone-as-second-monitor). A connector
    name such as eDP-1 mirrors that existing screen instead.
    """
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    ctx.load_cert_chain(CERT, KEY)
    host = os.environ.get("ORBIT_HOST", "127.0.0.1")
    sock = ctx.wrap_socket(socket.create_connection((host, PORT), timeout=10),
                           server_hostname=None)
    # The connect timeout must not become the read timeout. A receive loop legitimately waits
    # between frames — and a blank virtual monitor may send nothing at all for a while, because
    # Mutter only produces buffers when something on the monitor changes.
    sock.settimeout(max(secs + 5, 20))
    f = sock.makefile("rwb")
    f.write((json.dumps({
        "type": "bulk_open", "device_id": DEVICE_ID, "stream": "mirror-out",
        "width": width, "height": height, "fps": fps, "target": target,
    }) + "\n").encode())
    f.flush()

    ack = None
    for _ in range(3):
        line = f.readline()
        if not line:
            log("laptop closed during negotiation")
            return
        pkt = json.loads(line)
        if pkt.get("type") == "identity":
            continue
        ack = pkt
        break
    if not ack or not ack.get("ok", False):
        log(f"refused: {(ack or {}).get('reason') or 'no accept'}")
        return
    log(f"receiving mirror-out ({'virtual monitor' if not target else target}) "
        f"at {width}x{height}")

    # Decode whatever arrives into a single PNG. h264parse re-frames, so feeding it the
    # concatenated access units is exactly right.
    dec = subprocess.Popen([
        "gst-launch-1.0", "-q", "fdsrc", "fd=0",
        "!", "h264parse", "!", "vah264dec", "!", "videoconvert",
        "!", "pngenc", "snapshot=true", "!", "filesink", f"location={out}",
    ], stdin=subprocess.PIPE, stderr=subprocess.DEVNULL)

    frames = got = 0
    deadline = time.time() + secs
    try:
        while time.time() < deadline:
            try:
                hdr = f.read(4)
            except (TimeoutError, socket.timeout):
                log("no data within the read timeout")
                break
            if not hdr or len(hdr) < 4:
                break
            n = int.from_bytes(hdr, "big")
            if n == 0:
                continue    # keep-alive
            if n > 8 * 1024 * 1024:
                log(f"absurd frame length {n}; stream desynchronised")
                break
            payload = f.read(n)
            if not payload or len(payload) < n:
                break
            frames += 1
            got += n
            try:
                dec.stdin.write(payload)
                dec.stdin.flush()
            except BrokenPipeError:
                break   # the decoder already has its snapshot
    finally:
        try:
            dec.stdin.close()
        except Exception:
            pass
        dec.wait(timeout=10)
        try:
            sock.close()
        except Exception:
            pass
    rate = got * 8 / secs / 1e6 if secs else 0
    log(f"received {frames} frames, {got} bytes in ~{secs}s = {rate:.2f} Mbps")
    if os.path.exists(out) and os.path.getsize(out) > 0:
        log(f"decoded a frame to {out} ({os.path.getsize(out)} bytes)")
    else:
        log("NO frame decoded — the stream arrived but did not decode")


def await_announce(timeout=60):
    """Wait for the laptop's UDP broadcast and return its address."""
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("", PORT))
    s.settimeout(timeout)
    log(f"listening for an announce on UDP {PORT} (run `orbitctl announce`)")
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            data, addr = s.recvfrom(65535)
        except socket.timeout:
            break
        try:
            pkt = json.loads(data)
        except Exception:
            continue
        if pkt.get("type") != "identity":
            continue
        if pkt.get("device_id") == DEVICE_ID:
            continue   # our own broadcast, if we ever send one
        log(f"announce from {pkt.get('device_name')} at {addr[0]}")
        s.close()
        return addr[0]
    s.close()
    return None


def connect(host=None):
    if host is None:
        host = os.environ.get("ORBIT_HOST", "127.0.0.1")
    p = Peer(host)
    p.handshake()
    threading.Thread(target=p.reader, daemon=True).start()
    return p


def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else "all"

    if cmd == "listen":
        host = await_announce()
        if not host:
            log("no announce heard")
            return 1
        p = connect(host)
        log("connected; staying open. Ctrl-C to stop.")
        while True:
            time.sleep(1)

    if cmd == "recv-mirror":
        secs = int(sys.argv[2]) if len(sys.argv) > 2 else 10
        target = sys.argv[3] if len(sys.argv) > 3 else ""
        out = sys.argv[4] if len(sys.argv) > 4 else "mirror.png"
        recv_mirror(secs, target, out)
        return 0

    if cmd in ("webcam", "mirror"):
        secs = int(sys.argv[2]) if len(sys.argv) > 2 else 10
        bulk_stream("webcam" if cmd == "webcam" else "mirror-in", secs)
        return 0

    p = connect()
    if cmd == "notify":
        p.send_notifications()
    elif cmd == "media":
        p.send_media()
    elif cmd == "cost":
        p.send_cost()
    elif cmd == "clip":
        p.send_clipboard(" ".join(sys.argv[2:]) or "hello from the test peer")
    elif cmd == "send":
        p.send_file(sys.argv[2])
    elif cmd == "doc":
        # Stands in for the phone photographing several pages of one document: same doc_id, sent one
        # at a time as they are captured.
        doc = sys.argv[2]
        for path in sys.argv[3:]:
            p.send_file(path, purpose="scan", doc_id=doc)
            time.sleep(0.4)
    elif cmd == "link":
        p.plugin("links", {"op": "open", "url": sys.argv[2],
                           "title": " ".join(sys.argv[3:]) or "from the phone"})
        log(f"sent link {sys.argv[2]}")
        time.sleep(3)
    elif cmd == "note-put":
        # Stands in for the phone writing a note in the shade.
        now = int(time.time() * 1000)
        p.plugin("notes", {"op": "put", "note": {
            "id": sys.argv[2], "text": " ".join(sys.argv[3:]),
            "at": now, "updated_at": now, "source": "phone", "pinned": False}})
        log(f"sent note {sys.argv[2]}")
        time.sleep(3)
    elif cmd == "note-resync":
        # The peer re-offers a note it still holds — the case that used to resurrect deletions.
        old = int(sys.argv[3]) if len(sys.argv) > 3 else 1
        p.plugin("notes", {"op": "sync", "notes": [{
            "id": sys.argv[2], "text": "resurrection attempt",
            "at": old, "updated_at": old, "source": "phone", "pinned": False}],
            "tombstones": {}})
        log(f"re-offered {sys.argv[2]} as if never deleted")
        time.sleep(3)
    elif cmd == "run-command":
        # Stands in for the phone tapping a button on the command launcher.
        p.plugin("commands", {"op": "run", "id": sys.argv[2]})
        log(f"asked the laptop to run {sys.argv[2]}")
        time.sleep(4)
    elif cmd == "ring-laptop":
        # Stands in for the phone asking the laptop to ring.
        p.plugin("findme", {"op": "ring"})
        log("asked the laptop to ring")
        time.sleep(4)
        p.plugin("findme", {"op": "stop"})
        log("asked it to stop")
        time.sleep(1)
    elif cmd == "doc-finish":
        # Stands in for the phone's "Finish & save PDF" button.
        body = {"op": "doc_finish", "doc_id": sys.argv[2]}
        if len(sys.argv) > 3:
            body["name"] = sys.argv[3]
        p.plugin("filetransfer", body)
        log(f"asked the laptop to finish {sys.argv[2]}")
        time.sleep(8)
    elif cmd == "clip-rich":
        # Stands in for the phone copying formatted text.
        p.plugin("clipboard", {
            "op": "text",
            "text": "bold and italic from the phone",
            "html": "<b>bold</b> and <i>italic</i> from the phone",
        })
        log("sent rich clipboard content")
        time.sleep(5)
    elif cmd == "clip-image":
        # Stands in for the phone copying an image and pushing it across.
        p.send_file(sys.argv[2], purpose="clipboard")
    elif cmd == "scan":
        # A photo of a document, flagged so the laptop runs it through the scanner.
        p.send_file(sys.argv[2], purpose="scan")
    elif cmd == "hostile":
        p.hostile()
    elif cmd == "input":
        p.send_input()
    elif cmd == "otp":
        p.send_otp()
    elif cmd == "unnotify":
        p.remove_notifications()
    elif cmd == "recv":
        log("waiting for an offer — run `orbitctl send <path>` now. Ctrl-C to stop.")
        while True:
            time.sleep(1)
    elif cmd == "all":
        p.send_notifications()
        p.send_media()
        p.send_cost()
        p.send_clipboard("clipboard from the test peer")
    else:
        print(__doc__)
        return 2

    # Give the daemon a moment to process before the socket closes; a session that ends
    # mid-packet is a legitimate case but makes test output confusing.
    time.sleep(1.5)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main() or 0)
    except KeyboardInterrupt:
        print()
