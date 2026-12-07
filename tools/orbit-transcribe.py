#!/usr/bin/env python3
"""
orbit-transcribe.py — a long-lived speech-to-text sidecar for orbitd.

Reads one request per line on stdin, writes one JSON result per line on stdout:

    {"wav": "/path/to/audio.wav"}          ->  {"text": "...", "ms": 1680, "ok": true}

WHY A RESIDENT PROCESS, AND NOT A COMMAND PER UTTERANCE
-------------------------------------------------------
Loading the model costs **2.16 s** (measured, `base` int8 on this CPU). Transcribing a short
command costs **1.5-2.1 s**. So invoking a fresh process per utterance would more than double the
latency of every single command, for no benefit. The model is loaded once, here, and stays.

WHY `base` AND NOT `small`
--------------------------
Measured on the same four phrases: `base` averaged 1.7 s, `small` averaged 4.3 s — 2.5x the cost
— and `small` still misheard "fan speed two" as "fun speed 2" and "desk light" as "best light".
Those errors come from the *test* audio being espeak-ng's formant synthesis, not from the model,
so paying 2.5x buys nothing. PROJECT_PLAN specified `base int8` and the measurement agrees.

The consequence is handled on the Rust side rather than here: transcription is expected to be
approximately right, so intent matching is fuzzy and refuses to act when unsure.

WHY A SUBPROCESS AT ALL
-----------------------
faster-whisper is a Python library with no Rust equivalent of comparable quality, and §1.2a's
position is that a dependency has to earn its place. This is the same shape as `gst-launch` for
video: a subprocess with a documented text protocol, which can also be run by hand to debug.
"""
import json
import os
import sys
import time

MODEL = os.environ.get("ORBIT_WHISPER_MODEL", "base")
COMPUTE = os.environ.get("ORBIT_WHISPER_COMPUTE", "int8")


# ── The command grammar ────────────────────────────────────────────────────────────────────────
#
# Kept in step with `daemon/src/voice/intent.rs` by hand. That is a real duplication and worth stating:
# the alternative is the daemon sending its vocabulary down this pipe on every request, which is more
# moving parts for a list that changes about once a month. If a command is added there and not here, it
# simply falls through to Whisper — degraded, not broken.
COMMAND_PHRASES = [
    "turn on the night light", "turn off the night light", "night light on", "night light off",
    "turn on the main light", "turn off the main light", "main light on", "main light off",
    "fan speed zero", "fan speed one", "fan speed two", "fan speed three", "fan speed four",
    "dim mode zero", "dim mode one", "dim mode two",
    "lights red", "lights green", "lights blue", "lights white", "lights warm", "lights cool",
    "lights off", "lights on",
    "pause", "play", "next", "stop", "skip",
    "battery", "battery level", "lock the laptop", "lock the screen",
    "movie mode", "work mode", "away mode", "guest mode",
]

# The biasing prompt Whisper is conditioned with. Kept well under Whisper's 223-token cap — see
# wyoming-faster-whisper's vocabulary.py, which notes quality degrades well before the cap because a
# long prompt makes the model echo words that were never spoken.
BIAS_PROMPT = "Commands: " + ". ".join(COMMAND_PHRASES[:20]) + "."

_grammar_model = None
_grammar_rec_args = None
_PHRASE_SET = frozenset(COMMAND_PHRASES)


def load_grammar():
    """Load Vosk, if it is present. Absence is not an error — Whisper alone still works."""
    global _grammar_model, _grammar_rec_args
    path = os.environ.get(
        "ORBIT_VOSK_MODEL",
        os.path.expanduser("~/orbit-references/vosk-model-small-en-us-0.15"),
    )
    if not os.path.isdir(path):
        return
    try:
        from vosk import Model, SetLogLevel
        SetLogLevel(-1)
        _grammar_model = Model(path)
        # `[unk]` must be in the grammar or Vosk cannot represent "none of these", and without it a
        # constrained decoder is forced to return its best in-grammar guess for any noise at all —
        # which is precisely the hallucination this is here to avoid.
        _grammar_rec_args = json.dumps(COMMAND_PHRASES + ["[unk]"])
    except Exception as e:                                     # noqa: BLE001
        print(json.dumps({"note": f"grammar decoding unavailable: {e}"}), flush=True)


def grammar_decode(wav_path):
    """Return (text, ms). Empty text means "not one of the known commands"."""
    if _grammar_model is None:
        return "", 0
    t = time.time()
    try:
        import wave
        from vosk import KaldiRecognizer
        with wave.open(wav_path, "rb") as w:
            if w.getnchannels() != 1 or w.getsampwidth() != 2:
                return "", 0
            data = w.readframes(w.getnframes())
        rec = KaldiRecognizer(_grammar_model, w.getframerate(), _grammar_rec_args)
        rec.AcceptWaveform(data)
        text = json.loads(rec.FinalResult()).get("text", "").strip()
        ms = int((time.time() - t) * 1000)
        # Vosk emits the literal token "[unk]" for out-of-grammar audio.
        if "[unk]" in text:
            return "", ms
        # **Only a complete phrase counts.** A constrained decoder handed audio that is not a command
        # still returns its best alignment, which comes out as a fragment — measured: the wake word
        # "hey jarvis" decoded to "turn". A fragment is not evidence of anything, and letting one reach
        # intent matching is how noise becomes an action. Anything short of an exact phrase is handed
        # to Whisper instead, which is allowed to guess because its output is then scored.
        if text not in _PHRASE_SET:
            return "", ms
        return text, ms
    except Exception:
        return "", int((time.time() - t) * 1000)


def main():
    try:
        from faster_whisper import WhisperModel
    except ImportError:
        # Reported as data, not as a crash: the daemon needs to say "speech recognition is not
        # installed" as a reason a user can act on, not fail with a traceback nobody sees.
        print(json.dumps({"ok": False, "fatal": True,
                          "error": "faster-whisper is not installed (pip install faster-whisper)"}),
              flush=True)
        return 1

    t0 = time.time()
    try:
        model = WhisperModel(MODEL, device="cpu", compute_type=COMPUTE)
    except Exception as e:
        print(json.dumps({"ok": False, "fatal": True,
                          "error": f"could not load the {MODEL} model: {e}"}), flush=True)
        return 1
    print(json.dumps({"ok": True, "ready": True, "model": MODEL,
                      "load_ms": int((time.time() - t0) * 1000)}), flush=True)

    load_grammar()
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except Exception:
            print(json.dumps({"ok": False, "error": "unparseable request"}), flush=True)
            continue
        wav = req.get("wav")
        if not wav or not os.path.exists(wav):
            print(json.dumps({"ok": False, "error": f"no such file: {wav}"}), flush=True)
            continue
        t = time.time()
        try:
            # ── Constrained decode first ────────────────────────────────────────────────
            #
            # Rhasspy's answer to this exact problem, and it is a better fit than open-vocabulary
            # recognition: the command set is fourteen phrases, so a decoder that can *only* emit
            # those cannot return "He is the alms" for "turn on the night light". It either hears a
            # command or it hears nothing, and nothing is a far more useful answer than nonsense.
            #
            # Roughly 0.35 s against Whisper's 1.8 s, so when it fires the whole round trip is
            # perceptibly immediate. Whisper still runs when this returns nothing, because a phrase
            # outside the grammar — "what is the battery level" said a new way — should still have a
            # chance rather than being refused by construction.
            grammar_text, grammar_ms = grammar_decode(wav)

            # A grammar hit is final: it is an exact known command, so there is nothing Whisper could
            # add and about 1.9 s it would cost to add it. This is what makes a recognised command feel
            # immediate — roughly 0.1-0.4 s end to end instead of 2.3 s.
            if grammar_text:
                print(json.dumps({
                    "ok": True,
                    "text": grammar_text,
                    "engine": "grammar",
                    "grammar_text": grammar_text,
                    "grammar_ms": grammar_ms,
                    "ms": int((time.time() - t) * 1000),
                    "avg_logprob": None,
                    "no_speech": False,
                }), flush=True)
                continue

            # beam_size=5 and an initial_prompt, both taken from wyoming-faster-whisper, whose own
            # note calls biasing "the cheapest accuracy win available: it takes proper nouns the
            # model has never heard from garbage to correct without changing model, audio, or decode
            # settings". Our proper nouns are the command vocabulary.
            segs, info = model.transcribe(
                wav,
                language=req.get("language", "en"),
                beam_size=5,
                initial_prompt=BIAS_PROMPT,
                vad_filter=True,
            )
            segs = list(segs)
            text = " ".join(s.text.strip() for s in segs).strip()
            # Mean segment probability, where available. The Rust side uses it as one input to
            # deciding whether to act at all.
            probs = [getattr(s, "avg_logprob", None) for s in segs]
            probs = [p for p in probs if p is not None]
            # The grammar wins when it produced anything: it is constrained to real commands, so a
            # non-empty result is by construction a command, where Whisper's is a guess.
            chose = "whisper"
            if grammar_text:
                chose, text = "grammar", grammar_text
            print(json.dumps({
                "ok": True,
                "text": text,
                "engine": chose,
                "whisper_text": " ".join(s.text.strip() for s in segs).strip(),
                "grammar_text": grammar_text,
                "grammar_ms": grammar_ms,
                "ms": int((time.time() - t) * 1000),
                "avg_logprob": (sum(probs) / len(probs)) if probs else None,
                "no_speech": all(getattr(s, "no_speech_prob", 0) > 0.6 for s in segs) if segs else True,
            }), flush=True)
        except Exception as e:
            print(json.dumps({"ok": False, "error": str(e)}), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
