#!/usr/bin/env python3
"""
orbit-speak.py — Piper text-to-speech as a resident sidecar.

One JSON request per line on stdin, one JSON result per line on stdout, like the other sidecars:

    {"text": "Main light on.", "duck": true, "speakers": false}
        -> {"ok": true, "ms": 210, "secs": 1.1}

WHY PIPER AND NOT espeak-ng
---------------------------
`espeak-ng` was already wired in and is why replies were left switched off: a formant synthesiser
announcing "night light on" sounds like a fault report, not an assistant. Piper is the Rhasspy
project's TTS, runs locally on CPU, and is **about seven times faster than real time** here —
measured: 0.15 s to produce 1.1 s of speech, 0.32 s for 3.0 s. So the reply starts before the user has
finished wondering whether it heard them.

The model is loaded once (3.2 s) and kept, for the same reason the Whisper model is.

DUCKING THE RIGHT THING
-----------------------
The reply comes out of the same sink as whatever is playing, so lowering the **sink** would quieten
the reply along with the music — which is what the existing call-duck does, correctly, for a case
where the thing being made audible is on the *phone*.

So this ducks the individual **sink inputs** instead: every stream that is already playing is turned
down, the reply is played, and each one is put back to exactly where it was. Streams are read before
playback starts, so the reply's own stream cannot be in the list and cannot duck itself.

Volumes are restored per-stream from what they actually were, never to a remembered constant — the
lesson `plugin/call.rs` records at length about ducking: a user who had turned something down to 30
must not have it "restored" to 50.
"""
import json
import os
import subprocess
import sys
import tempfile
import time
import wave

MODEL = os.environ.get(
    "ORBIT_PIPER_MODEL",
    os.path.expanduser("~/orbit-references/piper/en_GB-alba-medium.onnx"),
)

# How far other audio is turned down while the assistant speaks, as a fraction of where it was.
# Not silence: the point is to be heard over music, not to interrupt it.
DUCK_TO = 0.30


# Rendered clips, keyed by text.
#
# The wake acknowledgement is the same word on every single activation, and synthesising it each time
# costs ~200 ms at exactly the moment the user is waiting to find out whether they were heard. Cached by
# text rather than by a special case, so any repeated phrase benefits — "Night light on." is said a lot
# too. Bounded, because an assistant that has been running for a week should not be holding every
# sentence it has ever produced.
_CACHE = {}
_CACHE_MAX = 24


def say(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def run(args, timeout=5):
    try:
        return subprocess.run(args, capture_output=True, text=True, timeout=timeout)
    except Exception:                                          # noqa: BLE001
        return None


def sink_inputs():
    """Currently playing streams as [(index, volume_percent)]."""
    p = run(["pactl", "list", "sink-inputs"])
    if p is None or p.returncode != 0:
        return []
    out, idx = [], None
    for line in p.stdout.splitlines():
        line = line.strip()
        if line.startswith("Sink Input #"):
            idx = line.split("#", 1)[1].strip()
        elif idx is not None and line.startswith("Volume:") and "%" in line:
            try:
                pct = int(line.split("/")[1].strip().rstrip("%"))
                out.append((idx, pct))
            except Exception:                                  # noqa: BLE001
                pass
            idx = None
    return out


def speakers_sink():
    """The built-in analogue output, for 'answer in the room, not into the headset'."""
    p = run(["pactl", "list", "sinks", "short"])
    if p is None or p.returncode != 0:
        return None
    for line in p.stdout.splitlines():
        name = line.split("\t")[1] if "\t" in line else ""
        # `alsa_output...analog` is the built-in card; a Bluetooth sink is `bluez_output...`.
        if name.startswith("alsa_output") and "analog" in name:
            return name
    return None


def chime_path():
    """A short two-note blip, generated once.

    Why a chime and not a word: the acknowledgement is said on every activation, and a *spoken* one cost
    about 900 ms of blocking before the capture could even start — making the assistant slower at exactly
    the moment it was trying to feel quicker. It also has to be heard by the same microphone that is
    about to listen for the command, and a word gets transcribed; a tone does not.

    Two rising notes rather than one, because a single beep is what an error sounds like on most
    machines. 120 ms total, which is under the endpointer's wake-tail skip, so it cannot be mistaken for
    the beginning of a command.
    """
    path = os.path.join(tempfile.gettempdir(), "orbit-ack.wav")
    if os.path.exists(path):
        return path
    import array
    import math

    rate = 22050
    frames = array.array("h")
    for freq, ms in ((660.0, 55.0), (880.0, 65.0)):
        n = int(rate * ms / 1000.0)
        for i in range(n):
            # A short fade at both ends; a square-edged tone clicks.
            env = min(1.0, min(i, n - i) / (rate * 0.008))
            frames.append(int(7000 * env * math.sin(2 * math.pi * freq * i / rate)))
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(frames.tobytes())
    return path


def main():
    if not os.path.exists(MODEL):
        say({"ok": False, "error": f"no Piper voice at {MODEL}. Set ORBIT_PIPER_MODEL."})
        return 1
    try:
        from piper import PiperVoice
    except Exception as e:                                     # noqa: BLE001
        say({"ok": False, "error": f"piper-tts is not importable: {e}"})
        return 1

    t = time.time()
    try:
        voice = PiperVoice.load(MODEL)
    except Exception as e:                                     # noqa: BLE001
        say({"ok": False, "error": f"could not load the voice: {e}"})
        return 1
    say({"ok": True, "ready": True, "load_ms": int((time.time() - t) * 1000)})

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except Exception:                                      # noqa: BLE001
            say({"ok": False, "error": "unparseable request"})
            continue
        # The acknowledgement is a tone, played **without waiting**: the point is that listening starts
        # immediately, so blocking on it would defeat the whole purpose.
        if req.get("chime"):
            try:
                p = chime_path()
                args = ["pw-play"]
                if req.get("speakers"):
                    sk = speakers_sink()
                    if sk:
                        args += ["--target", sk]
                args.append(p)
                subprocess.Popen(
                    args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
                )
                say({"ok": True, "ms": 0, "chime": True})
            except Exception as e:                             # noqa: BLE001
                say({"ok": False, "error": f"chime failed: {e}"})
            continue

        text = (req.get("text") or "").strip()
        if not text:
            say({"ok": False, "error": "nothing to say"})
            continue

        t = time.time()
        path = None
        ducked = []
        try:
            cached = _CACHE.get(text)
            if cached and os.path.exists(cached[0]):
                path, secs = cached
                keep = True
            else:
                keep = False
                fd, path = tempfile.mkstemp(prefix="orbit-say-", suffix=".wav")
                os.close(fd)
                with wave.open(path, "wb") as w:
                    voice.synthesize_wav(text, w)
                with wave.open(path, "rb") as w:
                    secs = w.getnframes() / float(w.getframerate() or 1)
                # Short clips only. A long answer is unlikely to repeat and would hold a big file for
                # nothing; a two-word reply is said constantly.
                if secs <= 2.5 and len(_CACHE) < _CACHE_MAX:
                    _CACHE[text] = (path, secs)
                    keep = True

            # Read the streams *before* playing, so the reply's own stream is never in the list.
            if req.get("duck", True):
                for idx, pct in sink_inputs():
                    target = max(1, int(pct * DUCK_TO))
                    if run(["pactl", "set-sink-input-volume", idx, f"{target}%"]):
                        ducked.append((idx, pct))

            args = ["pw-play"]
            if req.get("speakers"):
                s = speakers_sink()
                if s:
                    args += ["--target", s]
            args.append(path)
            # Bounded by the clip's own length plus slack: a wedged player must not hold the pipeline.
            run(args, timeout=secs + 10)
            say({"ok": True, "ms": int((time.time() - t) * 1000), "secs": round(secs, 2)})
        except Exception as e:                                 # noqa: BLE001
            say({"ok": False, "error": f"speaking failed: {e}"})
        finally:
            # Restored to what each stream actually was, never to a constant — see the module note.
            for idx, pct in ducked:
                run(["pactl", "set-sink-input-volume", idx, f"{pct}%"])
            # A cached clip is kept; anything else is removed. Leaving temp files around is untidy
            # and this path runs constantly.
            if path and not keep and os.path.exists(path):
                try:
                    os.unlink(path)
                except OSError:
                    pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
