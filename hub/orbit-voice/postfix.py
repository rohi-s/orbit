import socket, struct, time, urllib.request, json, numpy as np
NODE, HUB, PORT = "192.168.1.30", "192.168.1.10", 5171
def get(u, t=25):
    try: return urllib.request.urlopen(u, timeout=t).read().decode()
    except Exception as e: return f"ERR {e}"
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 20)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("0.0.0.0", PORT)); s.settimeout(4)
get(f"http://{NODE}/api/mic?on=1&host={HUB}&port={PORT}")
seqs, ch, t0 = [], [], time.time()
while time.time() - t0 < 20:
    try: d, _ = s.recvfrom(4096)
    except socket.timeout: continue
    if len(d) >= 6:
        seqs.append(struct.unpack(">I", d[:4])[0])
        ch.append(np.frombuffer(d[4:], dtype="<i2"))
raw = get(f"http://{NODE}/api/status"); get(f"http://{NODE}/api/mic?on=0"); s.close()
try: dropped = json.loads(raw)["audio"]["dropped_samples"]
except Exception: dropped = -1
got = len(seqs); span = seqs[-1] - seqs[0] + 1 if got > 1 else got
p = np.concatenate(ch).astype(np.float64)
delivered = len(p) / 16000
print("  WITH THE MIC BOARD CONNECTED")
print(f"  audio delivered {delivered:5.2f}s of 20.0s   shortfall {(20-delivered)/20*100:4.1f}%   (pre-fix: 6.9%)")
print(f"  datagrams {got}   lost in flight {span-got}   dropped_samples {dropped}")
print(f"  peak {int(np.abs(p).max())}/32767   rms {np.sqrt((p**2).mean()):.0f}")
f = np.fft.rfft(p * np.hanning(len(p))); mag = np.abs(f); fr = np.fft.rfftfreq(len(p), 1/16000)
tot = mag.sum() + 1e-9
band = lambda a, b: mag[(fr >= a) & (fr < b)].sum() / tot * 100
print(f"  energy: <100Hz {band(0,100):4.1f}%   speech 300-3400Hz {band(300,3400):4.1f}%   >3400Hz {band(3400,8000):4.1f}%")
