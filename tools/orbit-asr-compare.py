#!/usr/bin/env python3
"""Run both of Orbit's recognisers over the same WAV files and print what each heard.

WHY THIS EXISTS
---------------
Adding streaming recognition (`orbit-stream.py`) made the voice pipeline feel immediate — a transcript
~34 ms after the last word, against Whisper's fixed ~1.9 s — and it cost accuracy, because Vosk small
is the less accurate of the two models. That trade is only arguable with numbers, and the numbers have
to come from *the same audio*: two recognisers compared on two different recordings tell you nothing.

So: one file, both engines, side by side, with the realtime factor for the streaming one. The realtime
factor is the figure that decides whether a bigger streaming model is admissible at all. Streaming is
only fast because the decoder keeps up with the speaker; at an RTF above 1.0 it falls behind and the
final result arrives *after* the speech ends by however far it fell behind, which is the entire
property the architecture was built for. A model that is more accurate and slower than realtime is
not a better streaming model, it is a worse Whisper.

USAGE
-----
    python3 tools/orbit-asr-compare.py file.wav [more.wav …]
    ORBIT_VOSK_MODEL=~/orbit-references/vosk-model-en-us-0.22-lgraph python3 … same.wav

Both sidecars honour the same environment variables as in production (`ORBIT_VOSK_MODEL`,
`ORBIT_WHISPER_MODEL`, `ORBIT_WHISPER_COMPUTE`), so what this measures is what the daemon would do.

Vosk is fed in 8000-byte chunks — 0.25 s of 16 kHz mono s16le — which is roughly what `wake.rs` hands
it off the UDP stream. Chunk size changes the decoder's work per call and therefore the RTF, so
matching production here matters more than it looks.
"""

import json
import os
import sys
import time
import wave

CHUNK = 8000  # bytes = 0.25 s at 16 kHz mono s16le, as the UDP pump delivers


def read_wav(path):
    with wave.open(path, "rb") as w:
        assert w.getframerate() == 16000, f"{path}: expected 16 kHz, got {w.getframerate()}"
        assert w.getnchannels() == 1, f"{path}: expected mono"
        return w.readframes(w.getnframes())


def vosk_pass(pcm):
    """Transcribe streaming-style, and report how far behind realtime the decoder ran."""
    from vosk import KaldiRecognizer, Model, SetLogLevel

    SetLogLevel(-1)
    path = os.path.expanduser(
        os.environ.get("ORBIT_VOSK_MODEL", "~/orbit-references/vosk-model-small-en-us-0.15")
    )
    t0 = time.time()
    model = Model(path)
    load_ms = int((time.time() - t0) * 1000)
    rec = KaldiRecognizer(model, 16000)

    # Decode time only — the model load is a startup cost the resident sidecar pays once, and folding
    # it into the RTF would make every model look unusable.
    committed, decode = "", 0.0
    for i in range(0, len(pcm), CHUNK):
        chunk = pcm[i : i + CHUNK]
        t = time.time()
        done = rec.AcceptWaveform(chunk)
        decode += time.time() - t
        if done:
            committed = (committed + " " + json.loads(rec.Result()).get("text", "")).strip()
    t = time.time()
    tail = json.loads(rec.FinalResult()).get("text", "")
    final_ms = int((time.time() - t) * 1000)
    decode += time.time() - t

    audio_s = len(pcm) / 32000.0
    return {
        "engine": "vosk:" + os.path.basename(path),
        "text": (committed + " " + tail).strip(),
        "load_ms": load_ms,
        "decode_ms": int(decode * 1000),
        # The number that decides admissibility. Below 1.0 the decoder finishes as the speaker stops.
        "rtf": decode / audio_s if audio_s else 0.0,
        "final_ms": final_ms,
        "audio_s": audio_s,
    }


def whisper_pass(path):
    from faster_whisper import WhisperModel

    name = os.environ.get("ORBIT_WHISPER_MODEL", "base")
    compute = os.environ.get("ORBIT_WHISPER_COMPUTE", "int8")
    t0 = time.time()
    model = WhisperModel(name, device="cpu", compute_type=compute)
    load_ms = int((time.time() - t0) * 1000)
    t = time.time()
    segs, _ = model.transcribe(path, language="en", beam_size=1)
    text = " ".join(s.text.strip() for s in segs).strip()
    return {
        "engine": f"whisper:{name}/{compute}",
        "text": text,
        "load_ms": load_ms,
        "decode_ms": int((time.time() - t) * 1000),
    }


def main(paths):
    if not paths:
        print(__doc__.split("USAGE")[1].strip(), file=sys.stderr)
        return 2
    for p in paths:
        pcm = read_wav(p)
        print(f"\n=== {p}  ({len(pcm)/32000.0:.2f}s) ===")
        for r in (vosk_pass(pcm), whisper_pass(p)):
            rtf = f"  rtf {r['rtf']:.2f}x" if "rtf" in r else ""
            print(f"  {r['engine']:<34} {r['decode_ms']:>6} ms{rtf}")
            print(f"    heard: {r['text']!r}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
