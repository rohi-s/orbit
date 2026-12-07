#!/usr/bin/env python3
"""Score wake-word models against each other on the same held-out features.

Reports two numbers that pull in opposite directions, because either alone is easy to win:

  recall     fraction of held-out positives scoring above the threshold. A model that always fires
             scores 1.00 here.
  fp/hour    false accepts on openWakeWord's own validation set of speech that is NOT the wake word
             (~11.3 hours). A model that never fires scores 0.00 here.

A model is better only if it improves one without giving the other away.

`hey_jarvis` is listed for orientation and **is not a bar this test set can measure it against**: the
positives here are "hey orbit", so a "hey jarvis" detector scoring ~0.003 on them is correct
behaviour, not a failure. Comparing the two needs recordings of both phrases, which is one more
reason the real-voice corpus matters. Compare custom models against each other.
"""
import os, sys, glob, numpy as np, onnxruntime as ort

W    = os.path.expanduser("~/orbit-references/wakeword-training")
M    = f"{W}/models/hey_orbit"
THR  = float(os.environ.get("THRESHOLD", "0.6"))
VAL_HOURS = 11.3


def score(path, X):
    """One example per call, because these models are exported with a FIXED batch dimension of 1.

    Feeding a batch fails with `Got invalid dimensions for input: x … Got: 1024 Expected: 1`, which
    reads like a shape bug in the caller and is really the model's own signature. At ~480k negatives
    the per-call overhead dominates, and it is still only tens of seconds for a network this small.
    """
    sess = ort.InferenceSession(path, providers=["CPUExecutionProvider"])
    name = sess.get_inputs()[0].name
    run = sess.run
    return np.fromiter(
        (run(None, {name: np.ascontiguousarray(X[i:i + 1], dtype=np.float32)})[0].reshape(-1)[0]
         for i in range(len(X))),
        dtype=np.float32, count=len(X))


def windows(path, n=16):
    """`validation_set_features.npy` is a continuous stream of 96-dim frames, not pre-windowed clips.

    train.py turns it into examples with `X[i:i+16] for i in range(0, N-16, 1)` — stride 1, which is
    481,329 windows and 2.9 GB if you actually build that array. A stride view costs nothing and
    gives the identical examples, so fp/hour here is comparable with what training reported.
    """
    a = np.load(path)
    return np.lib.stride_tricks.sliding_window_view(a, n, axis=0).transpose(0, 2, 1)


def main():
    pos = np.load(f"{M}/positive_features_test.npy")
    neg = windows(f"{W}/validation_set_features.npy")
    print(f"  positives {pos.shape[0]}   negatives {neg.shape[0]} windows (~{VAL_HOURS} h)\n")

    candidates = [p for p in [
        f"{W}/models/hey_orbit.onnx",
        f"{W}/backup-2026-09-20/hey_orbit.onnx.pre-accent",
        os.path.expanduser("~/.local/lib/python3.14/site-packages/openwakeword/resources/models/hey_jarvis_v0.1.onnx"),
    ] if os.path.exists(p)]
    candidates += [p for p in glob.glob(os.path.expanduser("~/orbit-references/wakeword-training/models/*.onnx"))
                   if p not in candidates]

    print(f"  {'model':<44} {'recall':>8} {'fp/hour':>9}")
    for p in candidates:
        try:
            r = (score(p, pos) >= THR).mean()
            f = (score(p, neg) >= THR).sum() / VAL_HOURS
        except Exception as e:
            print(f"  {os.path.basename(p):<44} {'—':>8} {'—':>9}  ({type(e).__name__}: {e})")
            continue
        print(f"  {os.path.basename(p):<44} {r:>8.3f} {f:>9.2f}")


if __name__ == "__main__":
    main()
