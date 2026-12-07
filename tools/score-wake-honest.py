#!/usr/bin/env python3
"""Score a wake-word model the way it will actually be used.

    PYTHONPATH=~/orbit-references/wakeword-training/shims python3 score-wake-honest.py [dir ...]

Each argument is a DIRECTORY holding `hey_orbit.onnx` and `hey_orbit.onnx.data`. With none, every
`models/v*/` is scored. Directories, not filenames, because an ONNX graph records its weights path
internally: a model copied to `hey_orbit.onnx.30k` still loads `hey_orbit.onnx.data`, whatever that
file happens to be now. A comparison run that way silently scored one model twice and the numbers
looked entirely plausible.

WHY THIS EXISTS RATHER THAN score-wake.py

`score-wake.py` reports recall against held-out *feature windows*, and that number has been wrong in
both directions:

  * It understated a model threefold — 0.21 where streaming the same model over real audio gave 0.66
    — because most windows contain no wake word at all.
  * It overstates deployment, because every recording in the set was made *for* the recorder, spoken
    deliberately into the microphone. Degrading those same clips with reverb, attenuation and room
    noise takes recall from 82% to 59% and the median score from 0.995 to 0.751. The complaint that
    started this ("it only works when I say it right into the mic") is invisible to a dry test set.

So this streams whole clips exactly as `orbit-wake` does, reports recall at several thresholds
against false accepts per hour on the same 11.3 h negative set, and does it at three distances.

The far-field conditions are synthetic — convolution with one of the MIT impulse responses, plus
attenuation, plus background at a set SNR. That underestimates a real room, which also has microphone
directionality and speaking angle. Treat the far column as a floor on the damage, not a measurement
of it.
"""
import glob
import os
import random
import sys
import wave

import numpy as np
import onnxruntime as ort
import soundfile as sf

W = os.path.expanduser("~/orbit-references/wakeword-training")
sys.path.insert(0, os.path.expanduser("~/orbit-references/openWakeWord"))
from openwakeword.model import Model  # noqa: E402

HELD = f"{W}/hey_orbit_heldout"      # takes recorded AFTER training; never in any corpus
VAL_HOURS = 11.3
THRESHOLDS = (0.6, 0.8, 0.9, 0.95, 0.98, 0.99)

# recall, fp/hour. Both, always: either alone is won trivially by a model that always or never fires.
BAR_RECALL, BAR_FPH = 0.90, 0.75

RIRS = sorted(glob.glob(f"{W}/mit_rirs/*.wav"))
BGS = sorted(glob.glob(f"{W}/background_16k/*.wav"))


def load(path):
    with wave.open(path) as w:
        return np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).astype(np.float64)


def degrade(a, snr_db, atten, rng):
    """One clip as it would arrive from across a room: reverberated, quieter, in noise."""
    h, _ = sf.read(rng.choice(RIRS), always_2d=True)
    out = np.convolve(a, h[:, 0])[:len(a) + 2000]
    if out.std() > 0:
        out *= a.std() / out.std()      # normalise so this tests reverberation, not level
    out = out * atten
    b, _ = sf.read(rng.choice(BGS), always_2d=True)
    b = b[:, 0] * 32768.0
    if len(b) < len(out):
        b = np.tile(b, len(out) // len(b) + 1)
    b = b[:len(out)]
    if b.std() > 0:
        b *= (out.std() / b.std()) / (10 ** (snr_db / 20.0))
    return out + b


def stream(model_path, audio):
    """Exactly how orbit-wake sees it: 1280-sample frames, best score over the clip."""
    a = np.clip(audio, -32768, 32767).astype(np.int16)
    m = Model(wakeword_model_paths=[model_path])
    best = 0.0
    for i in range(0, len(a) - 1280, 1280):
        best = max(best, max(m.predict(a[i:i + 1280]).values()))
    return best


def false_accepts(model_path):
    neg = np.lib.stride_tricks.sliding_window_view(
        np.load(f"{W}/validation_set_features.npy"), 16, axis=0).transpose(0, 2, 1)
    s = ort.InferenceSession(model_path, providers=["CPUExecutionProvider"])
    name = s.get_inputs()[0].name
    sc = np.fromiter(
        (s.run(None, {name: np.ascontiguousarray(neg[i:i + 1], dtype=np.float32)})[0].reshape(-1)[0]
         for i in range(len(neg))), dtype=np.float32, count=len(neg))
    return {t: float((sc >= t).sum() / VAL_HOURS) for t in THRESHOLDS}


def evaluate(directory, clips):
    model = os.path.join(directory, "hey_orbit.onnx")
    if not os.path.exists(model):
        print(f"  {directory}: no hey_orbit.onnx")
        return
    # Same seed per condition for every model, so the degradations compared are identical.
    conditions = [("dry", None), ("desk", (12, 0.25)), ("far", (6, 0.12))]
    scores = {}
    for tag, cond in conditions:
        rng = random.Random(11)
        scores[tag] = np.array([
            stream(model, load(c) if cond is None else degrade(load(c), cond[0], cond[1], rng))
            for c in clips])
    fph = false_accepts(model)

    print(f"\n  === {os.path.basename(directory.rstrip('/'))} ===  "
          f"held-out n={len(clips)}, weights {os_md5(model + '.data')}")
    print(f"  {'thr':<6}{'dry':>7}{'desk':>8}{'far':>7}{'fp/hr':>9}")
    for t in THRESHOLDS:
        r = (scores['dry'] >= t).mean()
        flag = "   <-- clears recall >= %.0f%% and fp <= %.2f" % (BAR_RECALL * 100, BAR_FPH) \
            if r >= BAR_RECALL and fph[t] <= BAR_FPH else ""
        print(f"  {t:<6.2f}{r:>6.0%}{(scores['desk'] >= t).mean():>8.0%}"
              f"{(scores['far'] >= t).mean():>7.0%}{fph[t]:>9.2f}{flag}")
    print("  medians: " + "  ".join(f"{k} {np.median(v):.3f}" for k, v in scores.items()))


def os_md5(path):
    import hashlib
    try:
        return hashlib.md5(open(path, "rb").read()).hexdigest()[:10]
    except OSError:
        return "inline"


def main():
    dirs = sys.argv[1:] or sorted(glob.glob(f"{W}/models/v*"))
    clips = sorted(glob.glob(f"{HELD}/*.wav"))
    if not clips:
        sys.exit(f"no held-out clips in {HELD} — nothing honest to measure against")
    print(f"  {len(clips)} held-out takes, {len(RIRS)} impulse responses, {len(BGS)} backgrounds")
    for d in dirs:
        evaluate(d, clips)


if __name__ == "__main__":
    main()
