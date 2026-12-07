#!/usr/bin/env python3
"""
Transcribe from the hub's own microphone, through the filter chain that measurement chose.

The C3's INMP441 has been the only microphone in the system until now. This is the front-panel
headset mic instead, which matters because the C3 browns out under continuous streaming and this
does not — so if the transcription is good enough, always-listening becomes possible for the first
time.

Chain, and why each part is there (all measured on real speech, 2026-09-19):
  highpass 200   mains harmonics at 100/150/200 Hz; a 90 Hz cut left them behind
  lowpass  7000  preamp hiss. Speech intelligibility lives below 3.4 kHz, so nothing is lost
  afftdn         spectral subtraction: the between-words floor drops 336 -> 37
  dynaudnorm     lifts quiet speech toward a target rather than multiplying everything, so the
                 voice gets louder while the floor gets quieter. SNR 12.1 dB -> 27.8 dB.
                 A fixed boost or speechnorm can only raise both together, which is why they failed.
"""
import subprocess, sys, tempfile, time, os
import numpy as np
from faster_whisper import WhisperModel

SECS = float(sys.argv[1]) if len(sys.argv) > 1 else 6.0
RAW  = "/tmp/hear_raw.wav"
CLEAN= "/tmp/hear_clean.wav"
CHAIN = ("pan=mono|c0=c0,highpass=f=200:poles=2,lowpass=f=7000:poles=2,"
         "afftdn=nf=-30,dynaudnorm=f=150:g=15:p=0.9,alimiter=limit=0.95")

# Warm the capture path: the first arecord after an idle period carries a settling transient that
# looks like a loud burst and is not sound. Discarding two seconds removes it.
subprocess.run(["arecord","-D","hw:0,0","-f","S16_LE","-r","48000","-c","2","-d","2","/tmp/warm.wav"],
               capture_output=True)
print(f">>> SPEAK NOW — {SECS:.0f}s <<<", flush=True)
subprocess.run(["arecord","-D","hw:0,0","-f","S16_LE","-r","48000","-c","2","-d",str(int(SECS)),RAW],
               capture_output=True)

subprocess.run(["ffmpeg","-loglevel","error","-y","-i",RAW,"-af",CHAIN,
                "-ar","16000","-ac","1",CLEAN], capture_output=True)

import wave
def load(p):
    w=wave.open(p); a=np.frombuffer(w.readframes(w.getnframes()),dtype=np.int16)
    if w.getnchannels()==2: a=a[0::2]
    return a.astype(np.float32)/32768.0, w.getframerate()

m = WhisperModel("small", device="cpu", compute_type="int8", cpu_threads=6)
m.transcribe(np.zeros(16000,dtype=np.float32), beam_size=1, language="en")   # warm

for label, path in (("RAW     ", RAW), ("FILTERED", CLEAN)):
    a, sr = load(path)
    if sr != 16000:
        subprocess.run(["ffmpeg","-loglevel","error","-y","-i",path,"-ar","16000","-ac","1","/tmp/r16.wav"],
                       capture_output=True)
        a, sr = load("/tmp/r16.wav")
    t0=time.time()
    segs,_ = m.transcribe(a, beam_size=1, language="en", vad_filter=True,
                          condition_on_previous_text=False)
    txt=" ".join(s.text.strip() for s in segs).strip()
    print(f"  {label}  ({time.time()-t0:4.1f}s)  {txt!r}")
