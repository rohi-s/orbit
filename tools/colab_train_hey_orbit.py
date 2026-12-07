"""Train "Hey Orbit" at upstream's scale, on a Colab GPU.

Paste each numbered block into its own Colab cell, in order. Runtime -> Change runtime type -> T4 GPU
first; without a GPU the generation step takes days rather than hours.

WHY THIS EXISTS
---------------
The model trained on this laptop recalls ~0.21 and wakes on 66% of real recordings, against a
`hey_jarvis` that wakes reliably. That gap is not the phrase and it is not the microphone — it is
corpus size. Upstream's own training notebook states that the released models were trained on
">100,000 positive examples, and over 30,000 hours of negative data". Ours had 12,340 positives, and
the synthetic generation had in fact stopped early at 707 of the 2,000 clips it was asked for.

Adding 47 real recordings of the user's voice moved recall 0.210 -> 0.215, and the misses showed no
correlation with recording quality (SNR +0.20, peak +0.13, span -0.15). That is what an
under-sized corpus looks like: more of the same data cannot fix it, so the fix is scale, and scale
needs a GPU.

WHAT IS DIFFERENT FROM THE LOCAL RUN
------------------------------------
  n_samples          2,000 (707 actually generated)  ->  30,000
  n_samples_val        400                           ->   3,000
  augmentation_rounds    1                           ->       3
  steps             10,000                           ->  50,000
  background audio  one local set                    ->  AudioSet + FMA, as upstream uses

The 47 real recordings are dropped in beside the synthetic clips **before** the augmentation step, so
they are augmented by the same pipeline rather than folded in as pre-computed features. That is both
simpler than the local `fold-and-train.py` and closer to how upstream builds a corpus.

Expect roughly 2.5-3 h for generation and 1-2 h for training on a free T4. Generation is resumable:
if the session drops, re-run the generation cell and it continues from the clips already on disk.
"""

# ══════════════════════════════════════════════════════════════════════════════════════ CELL 1
# Environment. Takes ~5 minutes.
CELL_1 = r"""
!nvidia-smi --query-gpu=name,memory.total --format=csv,noheader || print("NO GPU - stop and enable one")

!git clone https://github.com/dscripka/openwakeword
!pip install -q -e ./openwakeword
!git clone https://github.com/dscripka/piper-sample-generator
!wget -q -O piper-sample-generator/models/en_US-libritts_r-medium.pt \
  'https://github.com/dscripka/piper-sample-generator/releases/download/v1.0.0/en_US-libritts_r-medium.pt'
!pip install -q piper-phonemize webrtcvad mutagen torchinfo torchmetrics speechbrain audiomentations \
                 torch-audiomentations acoustics onnx_tf pronouncing datasets deep-phonemizer

import sys, os, yaml, numpy as np
sys.path.append('./openwakeword')
print("ready")
"""

# ══════════════════════════════════════════════════════════════════════════════════════ CELL 2
# The standard datasets. ~15 minutes, several GB.
CELL_2 = r"""
import os, scipy, numpy as np
from tqdm import tqdm

# Room impulse responses — what makes a clip sound like it was said in a room rather than into a file.
!wget -q https://www.openslr.org/resources/28/rirs_noises.zip
!unzip -q rirs_noises.zip
!mkdir -p mit_rirs
import glob, scipy.io.wavfile
for f in tqdm(glob.glob("RIRS_NOISES/real_rirs_isotropic_noises/*.wav")):
    sr, a = scipy.io.wavfile.read(f)
    if sr == 16000:
        scipy.io.wavfile.write(f"mit_rirs/{os.path.basename(f)}", 16000, a)
print("RIRs:", len(os.listdir("mit_rirs")))

# Background audio: speech, noise and music. Upstream uses both of these.
!mkdir -p audioset_16k fma
!wget -q https://huggingface.co/datasets/agkphysics/AudioSet/resolve/main/data/bal_train00.tar
!tar -xf bal_train00.tar -C audioset_16k --strip-components=2 2>/dev/null || tar -xf bal_train00.tar -C audioset_16k
!wget -q https://os.unil.cloud.switch.ch/fma/fma_small.zip
!unzip -q fma_small.zip -d fma_raw
!find fma_raw -name "*.mp3" | head -2000 | xargs -I{} -P8 ffmpeg -loglevel quiet -i {} -ar 16000 -ac 1 fma/$(basename {} .mp3).wav -y 2>/dev/null

# Pre-computed negative features and the false-positive validation set.
!wget -q https://huggingface.co/datasets/davidscripka/openwakeword_features/resolve/main/openwakeword_features_ACAV100M_2000_hrs_16bit.npy
!wget -q https://huggingface.co/datasets/davidscripka/openwakeword_features/resolve/main/validation_set_features.npy
print("datasets ready")
"""

# ══════════════════════════════════════════════════════════════════════════════════════ CELL 3
# Upload hey_orbit_real.zip (47 recordings) from the laptop: ~/hey_orbit_real.zip
CELL_3 = r"""
from google.colab import files
up = files.upload()                      # choose hey_orbit_real.zip
!mkdir -p real_wavs && unzip -oq hey_orbit_real.zip -d real_wavs
import glob
print("real recordings uploaded:", len(glob.glob("real_wavs/*.wav")))
"""

# ══════════════════════════════════════════════════════════════════════════════════════ CELL 4
# The configuration. This is the whole point of the exercise — every number here is larger.
CELL_4 = r"""
import yaml
config = yaml.load(open("openwakeword/examples/custom_model.yml").read(), yaml.Loader)

config["target_phrase"]       = ["hey orbit"]
config["model_name"]          = "hey_orbit"
config["n_samples"]           = 30000      # local run managed 707
config["n_samples_val"]       = 3000
config["augmentation_rounds"] = 3
config["steps"]               = 50000      # local run used 10000

# Held to the standard the working model actually meets, not a stricter one invented for this model.
# Measured on this same negative set: hey_jarvis itself produces 0.71 false accepts per hour. Forcing
# hey_orbit to 0.2 bought a quiet model that did not hear its user.
#
# Treat this as a request rather than a guarantee. Locally, a target of 0.6 produced a model measuring
# 1.06 — the trainer picks a threshold to hit the target on data it has, and on a small corpus that
# estimate is optimistic. Cell 9 measures what was actually achieved; if it overshoots, lower this and
# re-run cell 8 alone, since the clips will already be generated and augmented by then.
config["target_false_positives_per_hour"] = 0.6
config["layer_size"] = 64

config["background_paths"] = ["./audioset_16k", "./fma"]
config["rir_paths"] = ["./mit_rirs"]
config["false_positive_validation_data_path"] = "validation_set_features.npy"
config["feature_data_files"] = {
    "ACAV100M_sample": "openwakeword_features_ACAV100M_2000_hrs_16bit.npy"}
config["output_dir"] = "./models"

yaml.dump(config, open("hey_orbit.yaml", "w"))
print(yaml.dump({k: config[k] for k in
    ("target_phrase","n_samples","n_samples_val","augmentation_rounds","steps",
     "layer_size","target_false_positives_per_hour")}))
"""

# ══════════════════════════════════════════════════════════════════════════════════════ CELL 5
# Generate. ~2.5-3 h on a T4. RESUMABLE — if the session drops, just run this cell again.
CELL_5 = r"""
import sys
!{sys.executable} openwakeword/openwakeword/train.py --training_config hey_orbit.yaml --generate_clips
!ls models/hey_orbit/positive_train/ | wc -l
"""

# ══════════════════════════════════════════════════════════════════════════════════════ CELL 6
# Drop the real recordings in with the synthetic ones, BEFORE augmentation, so the same pipeline
# processes them. 47 recordings against 30,000 synthetic is a small fraction, so they are copied in
# several times — they are the only examples of the voice that matters, and augmentation makes each
# copy a different room and a different background rather than a duplicate.
CELL_6 = r"""
import glob, shutil, os, wave, numpy as np
POS = "models/hey_orbit/positive_train"
os.makedirs(POS, exist_ok=True)
real = sorted(glob.glob("real_wavs/*.wav"))
COPIES = 20
n = 0
for c in range(COPIES):
    for f in real:
        shutil.copy(f, os.path.join(POS, f"real_{c:02d}_{os.path.basename(f)}"))
        n += 1
print(f"added {n} copies of {len(real)} real recordings ({COPIES} each) -> {len(os.listdir(POS))} total clips")
"""

# ══════════════════════════════════════════════════════════════════════════════════════ CELL 7
CELL_7 = r"""
import sys
!{sys.executable} openwakeword/openwakeword/train.py --training_config hey_orbit.yaml --augment_clips
"""

# ══════════════════════════════════════════════════════════════════════════════════════ CELL 8
# Train. ~1-2 h.
CELL_8 = r"""
import sys
!{sys.executable} openwakeword/openwakeword/train.py --training_config hey_orbit.yaml --train_model
!ls -la models/
"""

# ══════════════════════════════════════════════════════════════════════════════════════ CELL 9
# Score before downloading — BOTH numbers, because either one alone is trivially won.
#
# This is not a hypothetical. Two models were trained on this corpus locally:
#
#   32 units, fp target 0.2   ->  wakes on 66% of real recordings, 0.18 false accepts/hour
#   64 units, fp target 0.6   ->  wakes on 77%,                     1.06 false accepts/hour
#
# The second is better at hearing its user and worse at ignoring everything else, and a recall-only
# check would have called it a clear win. 1.06/hour means the room waking itself while nobody is
# talking to it, roughly once an hour, all day. `hey_jarvis` — the model that actually works here —
# sits at 0.71, so that is the real-world budget, not a number invented for this test.
CELL_9 = r"""
import glob, wave, numpy as np, sys
sys.path.insert(0, "./openwakeword")
from openwakeword.model import Model
import onnxruntime as ort

M = "models/hey_orbit.onnx"
THR = 0.6

# ---- recall: streamed exactly as orbit-wake streams, which is the only faithful test -------------
best = []
for f in sorted(glob.glob("real_wavs/*.wav")):
    with wave.open(f) as w:
        a = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16)
    m = Model(wakeword_model_paths=[M]); b = 0.0
    for i in range(0, len(a) - 1280, 1280):
        b = max(b, max(m.predict(a[i:i+1280]).values()))
    best.append(b)
best = np.array(best)
recall = (best >= THR).mean()

# ---- false accepts: 11.3 h of speech, noise and music that contains no wake word -----------------
s = ort.InferenceSession(M, providers=["CPUExecutionProvider"])
nm = s.get_inputs()[0].name
neg = np.lib.stride_tricks.sliding_window_view(
    np.load("validation_set_features.npy"), 16, axis=0).transpose(0, 2, 1)
scores = np.fromiter(
    (s.run(None, {nm: np.ascontiguousarray(neg[i:i+1], dtype=np.float32)})[0].reshape(-1)[0]
     for i in range(len(neg))), dtype=np.float32, count=len(neg))
fph = (scores >= THR).sum() / 11.3

print(f"  wakes on your voice   {(best>=THR).sum()}/{len(best)}  ({recall:.0%})   median {np.median(best):.3f}")
print(f"  false accepts         {fph:.2f} per hour")
print()
print(f"  {'benchmark':<26}{'recall':>8}{'fp/hour':>10}")
print(f"  {'hey_jarvis (works today)':<26}{'reliable':>8}{0.71:>10.2f}")
print(f"  {'local 32 units':<26}{'66%':>8}{0.18:>10.2f}")
print(f"  {'local 64 units':<26}{'77%':>8}{1.06:>10.2f}")
print(f"  {'THIS MODEL':<26}{recall:>7.0%}{fph:>10.2f}")
print()
if recall >= 0.90 and fph <= 0.75:
    print("  DEPLOY. Hears you reliably and is no noisier than the model already in use.")
elif recall >= 0.90:
    print(f"  NOT YET: hears you well, but {fph:.2f} false accepts/hour means the room wakes itself")
    print("  unprompted. Lower target_false_positives_per_hour in cell 4 and retrain from cell 8 —")
    print("  the generated corpus is already on disk, so that is the ~1-2 h training step only.")
else:
    print(f"  NOT YET: misses {1-recall:.0%} of the time. A wake word you have to repeat is worse than")
    print("  one with the wrong name. Raise n_samples in cell 4 and re-run from cell 5.")
"""

# ══════════════════════════════════════════════════════════════════════════════════════ CELL 10
CELL_10 = r"""
from google.colab import files
files.download("models/hey_orbit.onnx")
try:
    files.download("models/hey_orbit.onnx.data")   # only exists for larger exports
except Exception:
    pass
"""

if __name__ == "__main__":
    for i, cell in enumerate(
            [CELL_1, CELL_2, CELL_3, CELL_4, CELL_5, CELL_6, CELL_7, CELL_8, CELL_9, CELL_10], 1):
        print(f"\n{'='*90}\n# ---- CELL {i} ----{'='*70}\n{cell.strip()}")
