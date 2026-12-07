"""
The same question, but with real words in the audio.

A pure tone makes Whisper emit almost no tokens, so it measures the encoder and skips most of the
decoder — which is exactly the half that grows with utterance length. espeak-ng speech is not a
human voice, but it has real phonemes and produces a real token stream, so the timing means
something and the transcript can be checked against what was said.
"""
import subprocess, time, numpy as np, wave, os
from faster_whisper import WhisperModel

PHRASE = "orbit turn on the room lights and set the ambient mode to movie"
WAV = "/tmp/bench_speech.wav"
subprocess.run(["espeak-ng", "-s", "150", "-w", WAV, PHRASE], check=True,
               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
subprocess.run(["ffmpeg", "-y", "-i", WAV, "-ar", "16000", "-ac", "1", "-f", "wav", "/tmp/b16.wav"],
               check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

with wave.open("/tmp/b16.wav") as w:
    dur = w.getnframes() / w.getframerate()
    audio = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).astype(np.float32) / 32768.0
print(f"spoken: {dur:.2f} s  |  {PHRASE!r}\n", flush=True)

for size in ("base", "small"):
    m = WhisperModel(size, device="cpu", compute_type="int8", cpu_threads=6)
    list(m.transcribe(audio, beam_size=1, language="en")[0])   # warm
    runs, text = [], ""
    for _ in range(3):
        t1 = time.time()
        segs, _ = m.transcribe(audio, beam_size=1, language="en")
        text = " ".join(s.text.strip() for s in segs)
        runs.append(time.time() - t1)
    best = min(runs)
    print(f"--- {size} int8 ---")
    print(f"  inference {best:5.2f} s   RTF {best/dur:5.2f}x")
    print(f"  heard: {text!r}")
    ok = sum(1 for w_ in PHRASE.split() if w_ in text.lower())
    print(f"  words recovered: {ok}/{len(PHRASE.split())}\n")
    del m
