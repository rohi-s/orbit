"""A drop-in replacement for piper-sample-generator's `generate_samples`, using the `piper` package.

Written for Orbit. `openwakeword/train.py` does `from generate_samples import generate_samples` at the
top of its `__main__`, so the upstream training script cannot start without this module existing — and
the real piper-sample-generator depends on `piper-phonemize`, which has no wheel for Python 3.14.

Rather than fork `train.py`, this satisfies the one function it imports. Everything else upstream —
adversarial negative generation, augmentation, feature computation, the training loop itself — then runs
exactly as its author intended, which is worth far more than a patched copy of a 700-line script.

The substitution is honest because the original's job is narrow: say a phrase many times, varying
speaker, speaking rate and prosody. The installed `piper` exposes all of those against the same
multi-speaker `libritts_r` voice (904 speakers) that piper-sample-generator uses. What is lost is GPU
batching, which is irrelevant on a machine with no usable GPU.
"""

import os
import wave

import numpy as np

_VOICE = None


def _voice():
    """Loaded once. The model is ~110 MB and reloading it per batch would dominate the runtime."""
    global _VOICE
    if _VOICE is None:
        from piper import PiperVoice

        path = os.path.expanduser("~/orbit-references/wakeword-training/libritts_r.onnx")
        _VOICE = PiperVoice.load(path)
    return _VOICE


def _to_16k(audio, sr):
    if sr == 16000:
        return audio.astype(np.int16)
    n = int(len(audio) * 16000 / sr)
    return np.interp(
        np.linspace(0, len(audio), n), np.arange(len(audio)), audio.astype(np.float32)
    ).astype(np.int16)


def generate_samples(
    text,
    max_samples,
    output_dir,
    batch_size=1,
    noise_scales=(0.98,),
    noise_scale_ws=(0.98,),
    length_scales=(0.75, 1.0, 1.25),
    auto_reduce_batch_size=False,
    file_names=None,
    **kwargs,
):
    """Synthesise `max_samples` clips of `text` into `output_dir` as 16 kHz mono WAVs.

    `text` may be a single string or a list. A list is how the caller asks for *variety of phrase*
    rather than variety of voice — it is used for the adversarial negatives, which are near-misses of
    the wake word ("hey orbi", "a orbit") and are what stop the model firing on everything.
    """
    import random

    from piper import SynthesisConfig

    voice = _voice()
    speakers = getattr(voice.config, "num_speakers", 1) or 1
    sr = voice.config.sample_rate
    os.makedirs(output_dir, exist_ok=True)

    texts = [text] if isinstance(text, str) else list(text)
    if not texts:
        return
    written = 0
    i = 0
    while written < max_samples:
        phrase = texts[i % len(texts)]
        i += 1
        cfg = SynthesisConfig(
            speaker_id=random.randrange(speakers) if speakers > 1 else None,
            length_scale=random.choice(list(length_scales)),
            noise_scale=random.choice(list(noise_scales)),
            noise_w_scale=random.choice(list(noise_scale_ws)),
        )
        try:
            chunks = [
                np.frombuffer(c.audio_int16_bytes, dtype=np.int16)
                for c in voice.synthesize(str(phrase), syn_config=cfg)
            ]
        except Exception:
            # One unsynthesisable phrase must not end a run of thousands. The adversarial texts are
            # generated from pronunciations and some of them are not pronounceable.
            continue
        if not chunks:
            continue
        audio = _to_16k(np.concatenate(chunks), sr)

        if file_names is not None and written < len(file_names):
            name = file_names[written]
        else:
            name = f"{written:06d}.wav"
        with wave.open(os.path.join(output_dir, name), "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(16000)
            w.writeframes(audio.tobytes())
        written += 1
        if written % 250 == 0:
            print(f"  generated {written}/{max_samples} into {os.path.basename(output_dir)}", flush=True)
