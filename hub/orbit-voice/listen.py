#!/usr/bin/env python3
"""
orbit-listen — the hub's ear.

Holds a Whisper model resident and, on request, pulls audio from the ESP32-C3's INMP441 over UDP
and returns what it heard.

## Why a resident service and not a script

`small` takes ~48 s to load. Paying that per command would make every interaction useless, so the
model is loaded once at boot and the process simply stays up. Idle cost of doing so is 0.1-0.2 W of
CPU and about 600 MB of RAM, on a machine with 7.2 GB free.

## Why `small` and not `base`

Measured on this CPU, not assumed: against espeak speech, `base` ran 0.15x realtime and produced
"ambient mode to move it"; `small` ran 0.40x and produced "ambient mode to movie" — 13 words of 13.
`base` reproduced exactly the error PROJECT_PLAN §9a.2 recorded on the laptop. With 2.5x headroom at
`small`, there is no reason to accept the worse transcript.

## What this deliberately does not do yet

No wake word, and no acting on what it hears. Those are the parts that need a person in the room to
tune, and a service that fires relays off an untested transcript is a bad idea. This proves the ear;
the mouth and the hands come next.
"""
import http.server, json, os, socket, struct, threading, time, urllib.request, sys
import numpy as np
from faster_whisper import WhisperModel

NODE      = "192.168.1.30"
HUB       = "192.168.1.10"
UDP_PORT  = 5140
HTTP_PORT = 8770
MODEL     = "small"
# Below this RMS the room is not being spoken in. Measured: quiet room ~680, speech peaks far above.
SILENCE_RMS = float(os.environ.get("ORBIT_SILENCE_RMS", "900"))
# q8 fixed point: 512 = 2x. The INMP441 has no gain pin and this is the only place level is set.
DEFAULT_GAIN = int(os.environ.get("ORBIT_MIC_GAIN", "512"))

_model = None
_ready = threading.Event()
_lock  = threading.Lock()          # one capture at a time; the microphone is singular

def load():
    global _model
    t0 = time.time()
    _model = WhisperModel(MODEL, device="cpu", compute_type="int8", cpu_threads=6)
    # Warm it before declaring ready. Loading the weights is not the whole cost: the first real
    # inference pays for lazy allocation inside CTranslate2, measured here at **18.25 s against a
    # steady-state 1.4 s**. Without this the first command after any restart looks broken.
    _model.transcribe(np.zeros(16000, dtype=np.float32), beam_size=1, language="en")
    print(f"model {MODEL} resident and warm in {time.time()-t0:.1f}s", flush=True)
    _ready.set()

def node(on, gain=None):
    """Start or stop the node's stream, always stating the gain explicitly.

    `micSetStreamGain` **persists on the device** — it is not scoped to a stream. A one-off
    `?gain=16` experiment therefore stayed in effect afterwards and every later capture clipped at
    32767, which produced confident nonsense ("Girl I'm on the light!" for "turn on the light") and
    looked exactly like a bad microphone. Setting it on every start means the device cannot be left
    in a state some earlier call chose.
    """
    g = gain or DEFAULT_GAIN
    q = f"http://{NODE}/api/mic?on={1 if on else 0}&gain={g}"
    if on:
        q += f"&host={HUB}&port={UDP_PORT}"
    try:
        with urllib.request.urlopen(q, timeout=20) as r:
            return json.loads(r.read().decode())
    except Exception as e:
        return {"ok": False, "error": str(e)}

def capture(secs, gain=None):
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 20)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind(("0.0.0.0", UDP_PORT))
    sock.settimeout(3.0)
    started = node(True, gain)
    if not started.get("ok"):
        sock.close(); return None, started, 0, 0
    chunks, seqs, t0 = [], [], time.time()
    try:
        while time.time() - t0 < secs:
            try:
                data, _ = sock.recvfrom(4096)
            except socket.timeout:
                break
            if len(data) < 6: continue
            seqs.append(struct.unpack(">I", data[:4])[0])
            chunks.append(np.frombuffer(data[4:], dtype="<i2"))
    finally:
        node(False)
        sock.close()
    if not chunks: return None, started, 0, 0
    pcm = np.concatenate(chunks)
    # Sequence numbers are the only way to tell a quiet room from a dropped link.
    lost = (seqs[-1] - seqs[0] + 1 - len(seqs)) if len(seqs) > 1 else 0
    return pcm, started, lost, len(seqs)

class H(http.server.BaseHTTPRequestHandler):
    def _send(self, code, obj):
        b = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def do_GET(self):
        from urllib.parse import urlparse, parse_qs
        u = urlparse(self.path); q = parse_qs(u.query)

        if u.path == "/health":
            return self._send(200, {
                "ok": True, "model": MODEL, "ready": _ready.is_set(),
                "node": NODE, "udp_port": UDP_PORT,
            })

        if u.path == "/listen":
            if not _ready.is_set():
                return self._send(503, {"ok": False, "error": "model still loading"})
            secs = min(float(q.get("secs", ["6"])[0]), 30.0)
            gain = q.get("gain", [None])[0]
            if not _lock.acquire(blocking=False):
                return self._send(409, {"ok": False, "error": "already listening"})
            try:
                pcm, started, lost, got = capture(secs, gain)
                if pcm is None:
                    return self._send(502, {"ok": False, "error": "no audio", "node": started})
                dur = len(pcm) / 16000

                # Don't hand near-silence to Whisper at all.
                #
                # BACKLOG #64 recorded a **23,224 ms repetition loop** ("light red." x75) out of this
                # model; measured again here at **52.6 s for 6 s of quiet room audio**, RTF 10.2. The
                # decoder, given nothing to anchor on, generates until it hits a limit. An RMS gate
                # costs microseconds and removes the entire failure mode, because a room with nobody
                # talking in it is the overwhelmingly common case for an always-on microphone.
                rms = float(np.sqrt(np.mean(pcm.astype(np.float64) ** 2)))
                if rms < SILENCE_RMS:
                    return self._send(200, {
                        "ok": True, "text": "", "skipped": "below the speech floor",
                        "rms": round(rms, 1), "floor": SILENCE_RMS,
                        "audio_secs": round(dur, 2), "transcribe_secs": 0.0,
                        "datagrams": got, "lost": lost, "peak": int(np.abs(pcm).max()),
                    })

                t0 = time.time()
                segs, info = _model.transcribe(
                    pcm.astype(np.float32) / 32768.0,
                    beam_size=1,
                    vad_filter=True,
                    # The other half of #64's fix: without this the decoder feeds its own output back
                    # in and a stutter becomes a spiral.
                    condition_on_previous_text=False,
                    no_speech_threshold=0.5,
                )
                text = " ".join(s.text.strip() for s in segs).strip()
                el = time.time() - t0

                # A transcript far longer than the audio could hold is collapsed repetition, not
                # speech. Roughly 3 words per second is already fast talking.
                if text and len(text.split()) > max(6, dur * 4):
                    text = ""
                # Logged so a transcript can be compared against what was actually said — tuning
                # a recogniser blind is guesswork. This writes room speech to the journal on this
                # machine only; set ORBIT_LOG_TEXT=0 in the unit to record just the metrics instead.
                import os as _os
                if _os.environ.get("ORBIT_LOG_TEXT", "1") != "0":
                    print(f"heard {text!r} ({dur:.1f}s rtf {el/dur:.2f} lost {lost} peak {int(np.abs(pcm).max())})", flush=True)
                else:
                    print(f"heard {len(text)} chars ({dur:.1f}s rtf {el/dur:.2f} lost {lost})", flush=True)
                return self._send(200, {
                    "ok": True, "text": text, "language": info.language,
                    "audio_secs": round(dur, 2), "transcribe_secs": round(el, 2),
                    "rtf": round(el / dur, 3) if dur else None,
                    "datagrams": got, "lost": lost,
                    "peak": int(np.abs(pcm).max()),
                    "clipped": int((np.abs(pcm) >= 32700).sum()),
                    "gain": DEFAULT_GAIN,
                })
            finally:
                _lock.release()

        return self._send(404, {"ok": False, "error": "try /health or /listen?secs=6"})

    def log_message(self, *a):        # journald already timestamps; this would double it
        pass

if __name__ == "__main__":
    threading.Thread(target=load, daemon=True).start()
    srv = http.server.ThreadingHTTPServer(("0.0.0.0", HTTP_PORT), H)
    print(f"orbit-listen on :{HTTP_PORT}", flush=True)
    srv.serve_forever()
