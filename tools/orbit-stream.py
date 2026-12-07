#!/usr/bin/env python3
"""Streaming speech recognition for Orbit, so a transcript exists the moment you stop speaking.

The point of this sidecar is *when* it answers, not how well. `orbit-transcribe.py` runs Whisper over
a finished recording and is the more accurate of the two, but it cannot start until the recording is
finished, and it then costs ~1.9 s on this machine — a fixed cost, because Whisper always processes a
30-second window regardless of how little audio is in it. Measured on an i5-8350U: 5.8 s of audio and
3.4 s of audio both took the same time.

Vosk is an *online* decoder, and that changes the arithmetic completely. It runs at about 0.45x
realtime here, so when it is fed audio as it arrives it is always caught up: by the last word there is
nothing left to decode and the final result costs ~50 ms. That is the whole difference between an
assistant that feels immediate and one that pauses for two seconds, and it is architecture rather than
model quality — a bigger model would only be slower.

The partial results matter as much as the final one. They let the caller notice that what has been
said *already is* a complete command, and stop listening then, instead of waiting out a fixed silence
timer. See `Endpoint` and `stream.rs` on the Rust side.

## Protocol

Binary in, JSON lines out, because PCM in a text protocol needs escaping and escaping needs a reason.

    daemon -> here:  [4-byte big-endian length][that many bytes of s16le 16 kHz mono PCM]
                     [4-byte zero]  = "the utterance is over: finalise and reset"

    here -> daemon:  {"ok": true, "ready": true, "load_ms": 1234, "langs": ["en", "hi"]}
                     {"partial": "turn off the main", "lang": "en"}
                     {"final": "turn off the main light", "lang": "en", "ms": 48}

One `final` per language, after every zero-length frame.

A zero-length frame rather than a separate control channel: the stream is already framed, so the one
length that cannot mean audio is free to mean something else.
"""

import json
import os
import struct
import sys
import time


def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def read_exactly(n):
    """Read exactly n bytes, or None at end of stream."""
    buf = b""
    while len(buf) < n:
        chunk = sys.stdin.buffer.read(n - len(buf))
        if not chunk:
            return None
        buf += chunk
    return buf


def model_paths():
    """Which recognisers to run, as `lang=path` pairs.

    **Several at once, rather than one and a language setting.** The user speaks English and Hindi, and
    often both in one sentence ("light on kar do"). Measured on this machine: the English model runs at
    0.159x realtime, the Hindi one at 0.227x, and **both fed the same chunks in one pass at 0.562x** —
    comfortably real time, for 300 MB of resident memory between them.

    That makes a language *setting* unnecessary, which is worth more than the CPU it costs. Whisper's
    own language auto-detection was measured and rejected: 14 of 20 correct, and it broke working
    English — "turn on the main light" was detected as Thai. Running both decoders and letting the
    intent matcher judge the results needs no detection at all, and it degrades in the right direction:
    the wrong-language model produces obvious nonsense that the matcher refuses, while the right one
    produces a command.
    """
    spec = os.environ.get("ORBIT_VOSK_MODELS")
    if spec:
        out = []
        for part in spec.split(","):
            part = part.strip()
            if not part:
                continue
            lang, _, path = part.partition("=")
            out.append((lang, os.path.expanduser(path or lang)))
        return out
    base = os.path.expanduser("~/orbit-references")
    candidates = [
        ("en", f"{base}/vosk-model-small-en-us-0.15"),
        ("hi", f"{base}/vosk-model-small-hi-0.22"),
    ]
    # Only what is actually installed. A missing Hindi model must degrade to English-only rather than
    # stopping the sidecar — the same posture as the sidecar itself being absent.
    return [(l, p) for l, p in candidates if os.path.isdir(p)]


def main():
    t0 = time.time()
    paths = model_paths()
    if not paths:
        emit({"ok": False, "fatal": True, "error": "no Vosk model directories found"})
        return 1
    try:
        from vosk import KaldiRecognizer, Model, SetLogLevel

        SetLogLevel(-1)
        # Free-form, deliberately *not* grammar-constrained. The grammar path in
        # `orbit-transcribe.py` only fires on an exact known phrase, and in practice it almost never
        # did — real sentences are "can you turn off the light please", not the canonical wording. A
        # free decoder plus the anchor matcher covers far more, and the anchor matcher is what decides
        # whether the result is trustworthy anyway.
        recs = []
        for lang, path in paths:
            recs.append((lang, KaldiRecognizer(Model(path), 16000)))
    except Exception as e:
        # Reported as data. The daemon has to be able to say "streaming recognition is unavailable"
        # and carry on with Whisper, rather than die because an optional accelerator is missing.
        emit({"ok": False, "fatal": True, "error": f"could not load the Vosk models: {e}"})
        return 1

    emit({"ok": True, "ready": True,
          "langs": [l for l, _ in paths],
          "models": [os.path.basename(p) for _, p in paths],
          "load_ms": int((time.time() - t0) * 1000)})

    # Text of segments Vosk has already closed. Vosk reports a long pause as an utterance boundary
    # even mid-command, and once it does, that text is gone from `PartialResult` and from
    # `FinalResult` — it is only ever returned once, by the `Result()` call at the boundary. Both bugs
    # this variable fixes were visible in one test: the reported partial doubled back on itself
    # ("...and here can you turn off the main light...") because the closed segment was appended to a
    # partial that already contained it, and the final result came back *empty* because everything had
    # been committed before it was asked.
    committed = {lang: "" for lang, _ in recs}
    last_partial = {lang: "" for lang, _ in recs}
    while True:
        header = read_exactly(4)
        if header is None:
            return 0
        (length,) = struct.unpack(">I", header)

        if length == 0:
            for lang, rec in recs:
                t = time.time()
                try:
                    tail = json.loads(rec.FinalResult()).get("text", "")
                except Exception as e:
                    tail = ""
                    emit({"note": f"final result failed for {lang}: {e}"})
                text = (committed[lang] + " " + tail).strip()
                emit({"final": text, "lang": lang, "ms": int((time.time() - t) * 1000)})
                # Reset rather than rebuild: constructing a recogniser costs ~150 ms here, which would
                # land squarely in the gap this sidecar exists to close.
                rec.Reset()
                committed[lang] = ""
                last_partial[lang] = ""
            continue

        pcm = read_exactly(length)
        if pcm is None:
            return 0
        for lang, rec in recs:
            try:
                if rec.AcceptWaveform(pcm):
                    # An utterance boundary *inside* the capture — a pause long enough that Vosk closed
                    # a segment. This is the only chance to read that text, so it is banked.
                    seg = json.loads(rec.Result()).get("text", "")
                    if seg:
                        committed[lang] = (committed[lang] + " " + seg).strip()
                else:
                    seg = json.loads(rec.PartialResult()).get("partial", "")
                    whole = (committed[lang] + " " + seg).strip() if seg else committed[lang]
                    if whole and whole != last_partial[lang]:
                        last_partial[lang] = whole
                        emit({"partial": whole, "lang": lang})
            except Exception as e:
                emit({"note": f"decode failed for {lang}: {e}"})

    return 0


if __name__ == "__main__":
    sys.exit(main())
