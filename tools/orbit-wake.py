#!/usr/bin/env python3
"""
orbit-wake.py — a long-lived wake-word sidecar for orbitd.

Reads raw audio on **stdin** and writes one JSON object per line on **stdout**:

    (16 kHz, mono, signed 16-bit little-endian PCM)  ->  {"wake": "hey_jarvis", "score": 0.71}
                                                     ->  {"ready": true, "models": [...]}
                                                     ->  {"error": "..."}

Same shape as `orbit-transcribe.py`: a resident process, one JSON line per event, runnable by hand
when something looks wrong. Model names to load come from argv; reconfiguring means restarting the
process, which is cheap (measured below) and much simpler than a second control channel multiplexed
onto a pipe that is already carrying audio.

WHY A WAKE WORD ON THE LAPTOP AND NOT ON THE NODE
-------------------------------------------------
`docs/PROJECT_PLAN.md` 9a.1 judged FFT *and* wake-word detection together to be beyond the
ESP32-C3's single 160 MHz core, which is also driving 99 LEDs over RMT, Wi-Fi and I2S capture — and
it pre-authorised this exact retreat: "move the wake word to the laptop and have the node stream on
a transient/threshold trigger instead."

So the node contributes the one thing that is genuinely free there: it already computes an envelope
and a noise gate every frame (`firmware/.../audio.h`, `floor = agcPeak / 12 + 4`), so "sound rose
above the room's floor" costs nothing new. Everything that needs a model happens here.

WHY VAD MATTERS MORE THAN A LEVEL GATE
-------------------------------------
Asked for directly: *"can we also ignore the sounds of phone playing or laptop playing media ... but
yes even if they are playiung, my own voice shoul dbe audible to it."*

A level gate cannot tell music from speech — it only knows loud from quiet, so a film keeps the gate
open permanently. openWakeWord ships Silero VAD and takes it as a constructor threshold, so the
wake-word models are only consulted when the frame actually contains *speech*. That is what makes
"ignore the media but still hear me over it" possible at all: music raises the level and does not
raise the VAD, while a voice over music raises both.

This is not echo cancellation. Reference subtraction against what the laptop is playing is a
genuinely harder, separate piece of work (the mic is in the room, across a network, so the reference
has to be time-aligned). VAD plus a wake-word model trained on noisy speech is the cheap 90%.

FRAME SIZE
----------
openWakeWord wants 1280 samples (80 ms at 16 kHz) per `predict`. Anything else still works — it
buffers internally — but feeding it exactly 80 ms keeps the reported scores aligned with the frames
this reads, which matters when a score has to be attributed to a moment.
"""
import json
import os
import sys

FRAME_SAMPLES = 1280          # 80 ms at 16 kHz
BYTES_PER_SAMPLE = 2
FRAME_BYTES = FRAME_SAMPLES * BYTES_PER_SAMPLE

# Above this a detection is reported. openWakeWord's own suggested operating point is 0.5; this is
# deliberately higher because a false wake costs a Whisper run and, with escalation wired up, a
# model call. A missed wake costs one repeat of two words.
DEFAULT_THRESHOLD = 0.6

# Silero VAD confidence below which the wake-word models are not consulted at all. This is the knob
# that makes music cheap to ignore.
DEFAULT_VAD = 0.5

# After a detection, ignore everything for this long. Without it one spoken wake word produces a
# burst of detections across consecutive overlapping frames, and each one would start a capture.
REFRACTORY_FRAMES = 25        # 2 s


def say(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def main():
    names = [a for a in sys.argv[1:] if not a.startswith("--")]
    threshold = DEFAULT_THRESHOLD
    vad = DEFAULT_VAD
    for a in sys.argv[1:]:
        if a.startswith("--threshold="):
            threshold = float(a.split("=", 1)[1])
        elif a.startswith("--vad="):
            vad = float(a.split("=", 1)[1])

    try:
        # Imported inside main so an import failure is reported as JSON on stdout rather than as a
        # traceback the Rust side has to parse out of stderr.
        import numpy as np
        import openwakeword
        from openwakeword.model import Model
    except Exception as e:                                  # noqa: BLE001
        say({"error": f"openwakeword is not importable: {e}. pip install --user openwakeword"})
        return 1

    root = os.path.join(os.path.dirname(openwakeword.__file__), "resources", "models")
    paths, loaded = [], []
    for n in names or ["hey_jarvis"]:
        # Accept a bare name, a versioned name, or an absolute path — a custom-trained model will
        # arrive as a path, and that must not need a code change here.
        if os.path.isabs(n) and os.path.exists(n):
            paths.append(n)
            loaded.append(os.path.basename(n).replace(".onnx", ""))
            continue
        hit = None
        for cand in (f"{n}.onnx", f"{n}_v0.1.onnx"):
            if os.path.exists(os.path.join(root, cand)):
                hit = os.path.join(root, cand)
                break
        if hit is None:
            say({"error": f"no wake-word model called {n!r}. Available: "
                          f"{sorted(f[:-5] for f in os.listdir(root) if f.endswith('.onnx'))}"})
            return 1
        paths.append(hit)
        loaded.append(os.path.basename(hit).replace(".onnx", ""))

    try:
        model = Model(wakeword_model_paths=paths, vad_threshold=vad)
    except Exception as e:                                  # noqa: BLE001
        say({"error": f"could not load the wake-word models: {e}"})
        return 1

    say({"ready": True, "models": loaded, "threshold": threshold, "vad": vad})

    cooldown = 0
    buf = b""
    stdin = sys.stdin.buffer
    while True:
        chunk = stdin.read(FRAME_BYTES - len(buf))
        if not chunk:
            break                                            # the daemon closed the pipe
        buf += chunk
        if len(buf) < FRAME_BYTES:
            continue                                         # a short read is normal on a pipe
        frame = np.frombuffer(buf, dtype="<i2")
        buf = b""

        if cooldown > 0:
            cooldown -= 1
            continue
        try:
            scores = model.predict(frame)
        except Exception as e:                               # noqa: BLE001
            say({"error": f"prediction failed: {e}"})
            continue
        # Reported as the single best, not every model over threshold: two wake words firing on one
        # utterance is one wake, and the daemon should not start two captures.
        best, score = None, 0.0
        for name, v in scores.items():
            if v > score:
                best, score = name, float(v)
        if best is not None and score >= threshold:
            say({"wake": best, "score": round(score, 4)})
            cooldown = REFRACTORY_FRAMES
    return 0


if __name__ == "__main__":
    sys.exit(main())
