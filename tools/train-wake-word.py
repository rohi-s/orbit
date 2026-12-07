#!/usr/bin/env python3
"""Train a custom openWakeWord model, so the wake word can be "Hey Orbit" rather than "hey jarvis".

`hey_jarvis` is a pretrained model and it works well — 0.94 to 0.99 detection scores in this room. This
exists because the user asked for their own phrase, and because a wake word is the one piece of an
assistant that has to be *reliable* before anything else matters: it is the gate everything else sits
behind.

## What this does, and why it is not the upstream notebook

openWakeWord ships `notebooks/automatic_model_training.ipynb`, which is written for Google Colab: it
pins `tensorflow-cpu==2.8.1` (Python <= 3.10), installs `piper-sample-generator` for the positive
samples, and assumes a GPU. None of that survives contact with this machine — Python 3.14, no NVIDIA
GPU, and modern SciPy. Three substitutions make it work here, and each is a deliberate choice rather
than a workaround:

1. **TensorFlow is not installed at all.** It is only used by `convert_onnx_to_tflite`, and Orbit's wake
   sidecar loads **ONNX** (`Model(wakeword_model_paths=[...])` with onnxruntime). The tflite export is
   for microcontroller deployments we do not have.

2. **Positive samples come from the `piper` package, not `piper-sample-generator`.** That project needs
   `piper-phonemize`, which has no wheel for Python 3.14. But the thing it is actually *for* is
   generating the wake phrase in many voices at many speaking rates — and the installed `piper` exposes
   exactly those knobs (`speaker_id`, `length_scale`, `noise_scale`, `noise_w_scale`) against the same
   multi-speaker `libritts_r` voice with its 904 speakers. Same diversity, one less dependency that
   cannot be built. **Diversity is the whole game here**: a wake word trained on one voice learns that
   voice, not the phrase.

3. **`scipy.special.sph_harm` is shimmed.** `openwakeword.data` imports `acoustics` for its coloured
   noise generator; `acoustics.__init__` pulls in a spherical-harmonics module that uses a SciPy
   function removed in 1.15. One line restores it, in terms of its replacement. Nothing in the training
   path touches spherical harmonics.

## Cost, honestly

The negative training features are a 17.3 GB download (~36 minutes at the 8 MB/s measured here). The
training itself is CPU-only on a 4-core 15 W part — the upstream notebook's "~10 minutes on a T4 GPU"
does not translate; expect hours. Both are unattended, which is the point of a script rather than a
notebook.
"""

import argparse
import os
import sys
from pathlib import Path

import numpy as np

# ── The SciPy shim, applied before anything can import `acoustics` ──────────────────────────────────
import scipy.special as _sp

if not hasattr(_sp, "sph_harm"):
    # Renamed in SciPy 1.15 with its first two and last two arguments swapped:
    # old sph_harm(m, n, theta, phi) == new sph_harm_y(n, m, phi, theta).
    _sp.sph_harm = lambda m, n, theta, phi: _sp.sph_harm_y(n, m, phi, theta)

HERE = Path(__file__).resolve().parent
WORK = Path(os.path.expanduser("~/orbit-references/wakeword-training"))
OWW = Path(os.path.expanduser("~/orbit-references/openWakeWord"))

# How many ways to say the same two words. Each clip is one speaker at one rate with one noise seed.
DEFAULT_SAMPLES = 2000

# Speaking-rate spread. `length_scale` is inverse speed, so this is roughly 0.75x to 1.4x normal pace.
RATE_RANGE = (0.7, 1.35)


def fetch_room_impulses(out_dir):
    """Room impulse responses, which is what makes a wake word survive being across the room.

    Orbit's microphone is an INMP441 several metres from the speaker, so every real detection arrives
    with the room's reverberation on it. Training only on dry synthetic speech produces a model that
    works when you lean into the microphone and fails where it is actually mounted — which is the whole
    problem this is meant to solve. MIT's survey of 271 real environments is what the upstream notebook
    uses, and it is the most valuable augmentation available here: the file names alone say why —
    `Office_ConferenceRoom`, `Hallway_House`, `BasementOfSuburbanHome`.

    Fetched as plain files rather than through `datasets`, which the notebook uses. That library's
    current release cannot decode audio without `torchcodec`, and this dataset needs no decoding at
    all: it is already 271 16 kHz WAVs, which is exactly what the augmentation wants.
    """
    import json
    import urllib.request

    if out_dir.exists() and len(list(out_dir.glob("*.wav"))) > 200:
        print(f"room impulse responses already present ({len(list(out_dir.glob('*.wav')))} files)")
        return
    out_dir.mkdir(parents=True, exist_ok=True)
    api = "https://huggingface.co/api/datasets/davidscripka/MIT_environmental_impulse_responses"
    listing = json.load(urllib.request.urlopen(api))
    wavs = [f["rfilename"] for f in listing.get("siblings", []) if f["rfilename"].endswith(".wav")]
    print(f"downloading {len(wavs)} room impulse responses", flush=True)
    base = "https://huggingface.co/datasets/davidscripka/MIT_environmental_impulse_responses/resolve/main/"
    got = 0
    for name in wavs:
        dest = out_dir / Path(name).name
        if dest.exists() and dest.stat().st_size > 0:
            got += 1
            continue
        try:
            urllib.request.urlretrieve(base + name, dest)
            got += 1
        except Exception as e:
            print(f"  skipped {name}: {e}", flush=True)
    print(f"  {got} impulse responses in {out_dir}", flush=True)


def write_config(args, work):
    """Write the training config openWakeWord's `train.py` expects.

    Kept as a generated file rather than one checked in, because half of it is absolute paths into
    `~/orbit-references` and a stale copy pointing at a moved directory is a confusing failure.
    """
    import yaml

    cfg = {
        "model_name": args.name,
        "target_phrase": [args.phrase],
        "custom_negative_phrases": [],
        "n_samples": args.samples,
        "n_samples_val": max(200, args.samples // 5),
        # No GPU, so batching buys nothing; the generator ignores it beyond loading the voice once.
        "tts_batch_size": 1,
        "augmentation_batch_size": 16,
        # Our drop-in for the one function `train.py` imports. See that directory's docstring.
        "piper_sample_generator_path": str(work / "piper-sample-generator"),
        "output_dir": str(work / "models"),
        "rir_paths": [str(work / "mit_rirs")],
        "background_paths": [str(work / "background_16k")],
        "background_paths_duplication_rate": [1],
        "false_positive_validation_data_path": str(work / "validation_set_features.npy"),
        "augmentation_rounds": 1,
        "feature_data_files": {
            "ACAV100M_sample": str(work / "negatives_ACAV100M_2000hrs.npy")
        },
        "batch_n_per_class": {
            "ACAV100M_sample": 1024,
            "adversarial_negative": 50,
            "positive": 50,
        },
        "model_type": "dnn",
        "layer_size": 32,
        "steps": args.steps,
        "max_negative_weight": 1500,
        # 0.2 false activations per hour. The number that decides whether an always-on microphone is
        # tolerable to live with: at 1 per hour you notice it, at 0.2 you do not.
        "target_false_positives_per_hour": 0.2,
    }
    path = work / f"{args.name}.yml"
    path.write_text(yaml.safe_dump(cfg, sort_keys=False))
    print(f"wrote {path}")
    return path


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--phrase", default="hey orbit", help="the wake phrase to train")
    ap.add_argument("--name", default="hey_orbit", help="model name, used for the output file")
    ap.add_argument("--samples", type=int, default=DEFAULT_SAMPLES,
                    help="positive clips to synthesise (and the same number of adversarial negatives)")
    ap.add_argument("--steps", type=int, default=10000, help="training steps")
    ap.add_argument("--overwrite", action="store_true",
                    help="recompute features even if some already exist — see the note on partial runs")
    ap.add_argument("--stage", default="all",
                    choices=["data", "clips", "augment", "train", "all"],
                    help="run one stage only; the stages are resumable and each skips work already done")
    args = ap.parse_args()

    voice = WORK / "libritts_r.onnx"
    if not voice.exists():
        print(f"no multi-speaker voice at {voice}. Download en_US-libritts_r-medium.onnx (and its "
              f".json) from https://huggingface.co/rhasspy/piper-voices first.", file=sys.stderr)
        return 1

    if args.stage in ("data", "all"):
        fetch_room_impulses(WORK / "mit_rirs")

    negatives = WORK / "negatives_ACAV100M_2000hrs.npy"
    if args.stage in ("clips", "augment", "train", "all") and not negatives.exists():
        print(f"no negative features at {negatives} — see this file's docstring for the download.",
              file=sys.stderr)
        return 1

    cfg = write_config(args, WORK)

    # Each stage is a separate invocation of the upstream script rather than one call with every flag,
    # so a failure part-way through does not mean redoing the hours before it. `train.py` skips
    # generation when the clips already exist, which is what makes this resumable at all.
    # `--overwrite` matters more than it looks. `train.py` decides whether to skip augmentation from a
    # *single* existence check, but the stage writes **four** feature files — positive and negative,
    # train and validation. A crash after the first one therefore leaves a state where the stage is
    # skipped entirely and the model trains with no negative features at all. That happened here: the
    # first attempt died on a missing melspectrogram model having written only
    # `positive_features_train.npy`, and the retry cheerfully reported "already exist, skipping".
    stages = {
        "clips": ["--generate_clips"],
        "augment": ["--augment_clips"] + (["--overwrite"] if args.overwrite else []),
        "train": ["--train_model"],
    }
    todo = ["clips", "augment", "train"] if args.stage in ("all", "data") else [args.stage]
    todo = [t for t in todo if t in stages]

    import subprocess

    for stage in todo:
        print("\n" + "=" * 70 + f"\n{stage}\n" + "=" * 70, flush=True)
        # `-u` so progress reaches the log while it runs; these stages take hours.
        r = subprocess.run(
            [sys.executable, "-u", "-m", "openwakeword.train",
             "--training_config", str(cfg)] + stages[stage],
            cwd=str(OWW),
            # `shims` carries a `sitecustomize.py` that restores `scipy.special.sph_harm` — see that
            # file. It has to be on the *subprocess* path: a shim applied in this process does not
            # reach the training stages, which was the first version's mistake.
            env={**os.environ, "PYTHONPATH": f"{OWW}:{WORK / 'shims'}"},
        )
        if r.returncode != 0:
            print(f"stage {stage} failed with {r.returncode}", file=sys.stderr)
            return r.returncode

    out = WORK / "models" / args.name / f"{args.name}.onnx"
    print(f"\ndone. Model at {out}" if out.exists() else f"\nfinished, but no model at {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
