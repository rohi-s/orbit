"""
Is the C3's audio loss caused by LED rendering (CPU) or by the radio (Wi-Fi)?

The fix depends entirely on the answer and the two are not distinguishable from the symptom:
`dropped_samples` rises both when the render loop is too busy to drain the ring AND when a send
fails on a weak link, because a failed send leaves the samples to age out.

Two conditions, same capture, strip the only variable.
"""
import socket, struct, time, urllib.request, numpy as np, sys
NODE, HUB, PORT = "192.168.1.30", "192.168.1.10", 5142

def get(url, t=25):
    try: return urllib.request.urlopen(url, timeout=t).read().decode()[:200]
    except Exception as e: return f"ERR {e}"

def capture(secs=8):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 20)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("0.0.0.0", PORT)); s.settimeout(3)
    get(f"http://{NODE}/api/mic?on=1&host={HUB}&port={PORT}")
    ch, seqs, t0 = [], [], time.time()
    while time.time() - t0 < secs:
        try: d, _ = s.recvfrom(4096)
        except socket.timeout: break
        if len(d) >= 6:
            seqs.append(struct.unpack(">I", d[:4])[0])
            ch.append(np.frombuffer(d[4:], dtype="<i2"))
    get(f"http://{NODE}/api/mic?on=0"); s.close()
    if not ch: return 0.0, 0, 0
    got = len(seqs); span = (seqs[-1] - seqs[0] + 1) if got > 1 else got
    return len(np.concatenate(ch)) / 16000, got, span - got

def stat(field):
    import json
    try:
        d = json.loads(urllib.request.urlopen(f"http://{NODE}/api/status", timeout=25).read())
        return d
    except Exception: return {}

for label, setup in [("strip ON  (57fps, bri 255)", None),
                     ("strip OFF (idle render)   ", "off")]:
    if setup == "off": get(f"http://{NODE}/win&T=0"); time.sleep(3)
    d0 = stat("x"); drop0 = d0.get("audio", {}).get("dropped_samples", 0)
    rssi = d0.get("wifi", {}).get("rssi", "?"); fps = d0.get("leds", {}).get("fps", "?")
    runs = []
    for _ in range(2):
        runs.append(capture(8)); time.sleep(2)
    d1 = stat("x"); drop1 = d1.get("audio", {}).get("dropped_samples", 0)
    print(f"{label}  rssi {rssi}  fps {fps}")
    for sec, got, lost in runs:
        pct = lost / max(1, got + lost) * 100
        print(f"    captured {sec:5.2f}s of 8.00s   datagrams {got:4d}   lost {lost:4d} ({pct:4.1f}%)")
    print(f"    node dropped_samples during test: {drop1 - drop0:,}\n")

# restore
get(f"http://{NODE}/win&T=1"); time.sleep(1); get(f"http://{NODE}/win&A=255")
print("strip restored: on, brightness 255")
