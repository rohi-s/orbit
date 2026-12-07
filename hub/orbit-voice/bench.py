"""
Does `base` int8 beat realtime on the i5-8500T?

PROJECT_PLAN §9a.2 measured 0.80x on the laptop's i5-8350U (4 cores, 15 W). This box has 6 real
cores at 35 W with no thermal ceiling, so the expectation is roughly half that — but expectation is
not measurement, and the whole model choice rests on this number.
"""
import time, numpy as np, os
from faster_whisper import WhisperModel

SR = 16000
# A synthetic utterance of the right shape: 4.67 s, matching the length used in the original
# benchmark so the two numbers are comparable rather than merely similar.
DUR = 4.67
n = int(SR * DUR)
t = np.arange(n) / SR
# Formant-ish tone bed with an amplitude envelope; enough signal for the encoder to do real work.
audio = (0.3*np.sin(2*np.pi*140*t) + 0.2*np.sin(2*np.pi*430*t) + 0.1*np.sin(2*np.pi*1100*t))
audio *= (0.5 + 0.5*np.sin(2*np.pi*2.5*t))
audio = audio.astype(np.float32)

for size in ("base", "small"):
    print(f"--- {size} int8 ---", flush=True)
    t0 = time.time()
    m = WhisperModel(size, device="cpu", compute_type="int8", cpu_threads=6)
    load = time.time() - t0
    # Warm once: the first call pays for lazy allocation and would flatter nothing but itself.
    list(m.transcribe(audio, beam_size=1, language="en")[0])
    runs = []
    for _ in range(3):
        t1 = time.time()
        segs, _ = m.transcribe(audio, beam_size=1, language="en")
        list(segs)
        runs.append(time.time() - t1)
    best = min(runs)
    print(f"  load      {load:5.1f} s")
    print(f"  inference {best:5.2f} s  (best of 3)")
    print(f"  RTF       {best/DUR:5.2f}x  {'FASTER than realtime' if best < DUR else 'slower'}")
    del m
