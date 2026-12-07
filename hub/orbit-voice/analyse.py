import socket, struct, time, urllib.request, numpy as np, wave
NODE="192.168.1.30"; HUB="192.168.1.10"; PORT=5141
def tell(on, gain=None):
    q=f"http://{NODE}/api/mic?on={1 if on else 0}"
    if on:
        q+=f"&host={HUB}&port={PORT}"
        if gain: q+=f"&gain={gain}"
    try:
        return urllib.request.urlopen(q,timeout=20).read().decode()[:90]
    except Exception as e: return f"ERR {e}"
import sys
gain = sys.argv[1] if len(sys.argv)>1 else None
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,1<<20)
s.bind(("0.0.0.0",PORT)); s.settimeout(3)
print(" start:",tell(True,gain))
ch,t0=[],time.time()
while time.time()-t0<8:
    try: d,_=s.recvfrom(4096)
    except socket.timeout: break
    if len(d)>=6: ch.append(np.frombuffer(d[4:],dtype="<i2"))
print(" stop: ",tell(False)); s.close()
if not ch: print(" NO AUDIO"); raise SystemExit
p=np.concatenate(ch).astype(np.float64)
print(f"\n samples {len(p)}  ({len(p)/16000:.2f}s)")
print(f" peak      {int(np.abs(p).max())}/32767")
print(f" rms       {np.sqrt((p**2).mean()):.0f}")
print(f" clipped   {int((np.abs(p)>32000).sum())} samples")
print(f" dc offset {p.mean():.0f}")
# Is there speech-shaped energy, or just a hum?
f=np.fft.rfft(p*np.hanning(len(p))); mag=np.abs(f); fr=np.fft.rfftfreq(len(p),1/16000)
band=lambda lo,hi: mag[(fr>=lo)&(fr<hi)].sum()
tot=mag.sum()+1e-9
print(f" energy  <100Hz {band(0,100)/tot*100:5.1f}%   100-300 {band(100,300)/tot*100:5.1f}%"
      f"   300-3400(speech) {band(300,3400)/tot*100:5.1f}%   >3400 {band(3400,8000)/tot*100:5.1f}%")
top=fr[np.argsort(mag)[-5:]][::-1]
print(f" loudest tones: {', '.join(f'{x:.0f}Hz' for x in top)}")
with wave.open("/tmp/an.wav","wb") as w:
    w.setnchannels(1); w.setsampwidth(2); w.setframerate(16000)
    w.writeframes(p.astype("<i2").tobytes())
print(" wrote /tmp/an.wav")
