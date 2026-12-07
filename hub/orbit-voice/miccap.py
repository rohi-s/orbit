#!/usr/bin/env python3
"""
Capture the C3's INMP441 stream and transcribe it. The end-to-end proof.

Wire format, read out of ORBITNODE's audio.h rather than guessed:
  bytes 0..3   sequence number, big-endian uint32
  bytes 4..    512 samples, int16 little-endian, 16 kHz mono  -> 32 ms per datagram

The sequence number is the reason this reports loss. The C3 sits at -86 dBm and a continuous
256 kbit/s stream over a marginal link is exactly where UDP starts dropping; a transcript that is
quietly missing a third of its audio would otherwise look like a bad microphone.
"""
import socket, struct, sys, time, wave, urllib.request, numpy as np

NODE = "192.168.1.30"
HUB  = "192.168.1.10"
PORT = 5140
SECS = float(sys.argv[1]) if len(sys.argv) > 1 else 8.0
GAIN = sys.argv[2] if len(sys.argv) > 2 else None

def tell(on):
    q = f"http://{NODE}/api/mic?on={1 if on else 0}"
    if on:
        q += f"&host={HUB}&port={PORT}"
        if GAIN: q += f"&gain={GAIN}"
    try:
        with urllib.request.urlopen(q, timeout=20) as r:
            return r.read().decode()[:120]
    except Exception as e:
        return f"ERROR {e}"

sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 20)
sock.bind(("0.0.0.0", PORT))
sock.settimeout(3.0)

print("  start:", tell(True), flush=True)
samples, seqs, t0 = [], [], time.time()
while time.time() - t0 < SECS:
    try:
        data, _ = sock.recvfrom(4096)
    except socket.timeout:
        print("  !! 3s with no datagram", flush=True); break
    if len(data) < 6: continue
    seqs.append(struct.unpack(">I", data[:4])[0])
    samples.append(np.frombuffer(data[4:], dtype="<i2"))
print("  stop: ", tell(False), flush=True)

if not samples:
    print("  NO AUDIO RECEIVED"); sys.exit(1)

pcm = np.concatenate(samples)
dur = len(pcm) / 16000
lost = (seqs[-1] - seqs[0] + 1 - len(seqs)) if len(seqs) > 1 else 0
peak = int(np.abs(pcm).max()); rms = float(np.sqrt(np.mean(pcm.astype(np.float64) ** 2)))
print(f"\n  datagrams {len(seqs)}   audio {dur:5.2f}s")
print(f"  lost      {lost} ({lost / max(1, seqs[-1] - seqs[0] + 1) * 100:.1f}%)   <- link quality, not mic quality")
print(f"  peak      {peak}/32767   rms {rms:.0f}")

with wave.open("/tmp/mic.wav", "wb") as w:
    w.setnchannels(1); w.setsampwidth(2); w.setframerate(16000); w.writeframes(pcm.tobytes())
print("  wrote /tmp/mic.wav")

if peak < 200:
    print("\n  effectively silent - raise gain, e.g. ?gain=16"); sys.exit(0)

from faster_whisper import WhisperModel
m = WhisperModel("small", device="cpu", compute_type="int8", cpu_threads=6)
t1 = time.time()
segs, info = m.transcribe(pcm.astype(np.float32) / 32768.0, beam_size=1, vad_filter=True)
text = " ".join(s.text.strip() for s in segs)
el = time.time() - t1
print(f"\n  transcribed in {el:.2f}s (RTF {el/dur:.2f}x), language={info.language}")
print(f"  HEARD: {text!r}")
