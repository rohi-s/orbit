#!/usr/bin/env python3
"""
Speak the hub's voice output, on this laptop.

The hub deliberately has no sound device — it sits where a speaker must not be heard — so the voice
has to come from somewhere else. This polls the hub and speaks.

## Why polling rather than the hub pushing

Nothing has to listen on this laptop, no port opens, no key is shared, and no firewall rule is
needed. It also fails in the right direction: when the laptop sleeps the room keeps working and
simply stops talking, which is exactly the behaviour you want from a nicety.

## Why the model is loaded in-process, and the WAV cache is gone

`piper` as a subprocess costs **5 seconds for two words**, because it reloads its ONNX model on every
invocation. That is the entire reason the old version pre-rendered a fixed set of 13 phrases to disk
and could only ever say those — a closed phrase list is a command acknowledger, not a voice.

Loaded as a library the model is paid for **once**, at startup, and then:

    model load (once)                    4.16 s
    "Yeah?"                first chunk    114 ms   full 0.11 s
    "Light on"             first chunk    136 ms   full 0.14 s
    a full sentence        first chunk    436 ms   full 0.59 s

Measured on this laptop. Synthesis is faster than realtime — 2.73 s of audio in 0.45 s — so chunks
are written to `aplay` as they arrive: speech starts at the first chunk and the pipe never underruns.

The disk cache went with it. It existed solely to dodge the 5 s reload; against 114 ms it buys
nothing and costs staleness, since changing the voice would leave the old one on disk saying the
common phrases in a different accent.
"""
import json, os, shutil, subprocess, sys, time, urllib.request

HUB   = os.environ.get("ORBIT_HUB", "192.168.1.10")
PORT  = int(os.environ.get("ORBIT_WAKE_PORT", "8771"))
VOICE = os.path.expanduser(os.environ.get(
    "ORBIT_PIPER_VOICE", "~/orbit-references/piper/en_GB-alba-medium.onnx"))
STATE = os.path.expanduser("~/.cache/orbit-speaker.id")
# Halved from 1 s. The delay is dead time between the hub deciding to speak and this hearing about
# it, and it lands on top of everything else — a cheap LAN GET is not worth a second of silence.
POLL  = float(os.environ.get("ORBIT_SPEAKER_POLL", "0.4"))

_voice = None


def load_voice():
    """Load once. Returns None if piper is unavailable, and the caller falls back to espeak-ng."""
    global _voice
    if _voice is not None:
        return _voice
    try:
        from piper import PiperVoice
        t0 = time.time()
        _voice = PiperVoice.load(VOICE)
        print(f"  piper loaded in {time.time()-t0:.1f}s ({os.path.basename(VOICE)})", flush=True)
    except Exception as e:
        print(f"  piper unavailable ({e}); falling back to espeak-ng", flush=True)
        _voice = False
    return _voice


def _tell_hub_speaking(on):
    """Bracket playback so the hub can shut its microphone.

    The hub's mic and this laptop's speaker are in the same room. Without this the hub hears Orbit
    answering, transcribes it and answers *that* — observed live: a wake word, "Yeah?" spoken, and
    three seconds later an utterance whose transcript was "Yeah", sent to the language model.

    Best-effort and never fatal: a hub that cannot be told is a hub that hears an echo, which is
    worse than silence but much better than this laptop refusing to speak.
    """
    try:
        urllib.request.urlopen(
            f"http://{HUB}:{PORT}/speaking?on={1 if on else 0}", timeout=2).read()
    except Exception:
        pass


def speak(line):
    """Synthesise and play, streaming.

    `aplay` is started before synthesis and fed chunk by chunk, so the first audio leaves the speaker
    while the rest of the sentence is still being generated. Raw rather than WAV because there is no
    header to write for a stream whose length is not known in advance.
    """
    v = load_voice()
    _tell_hub_speaking(True)
    try:
        return _speak(v, line)
    finally:
        # Released in a `finally` so a synthesis that raises does not leave the hub permanently deaf.
        _tell_hub_speaking(False)


def _speak(v, line):
    if v:
        try:
            p = subprocess.Popen(
                ["aplay", "-q", "-f", "S16_LE", "-r", "22050", "-c", "1", "-t", "raw", "-"],
                stdin=subprocess.PIPE)
            for chunk in v.synthesize(line):
                p.stdin.write(chunk.audio_int16_bytes)
            p.stdin.close()
            p.wait(timeout=30)
            return "piper"
        except Exception as e:
            print(f"  piper failed on {line!r}: {e}", flush=True)

    # Instantly available, and robotic enough that you will know the good voice failed.
    if shutil.which("espeak-ng"):
        subprocess.run(["espeak-ng", line], capture_output=True, timeout=30)
        return "espeak-ng"
    return "nothing"


def last_id():
    try:
        return int(open(STATE).read().strip())
    except Exception:
        return None


def save_id(n):
    os.makedirs(os.path.dirname(STATE), exist_ok=True)
    open(STATE, "w").write(str(n))


# ── Telling the phone the room changed ──────────────────────────────────────────────────────────
#
# This loop is the one place on the laptop that learns, within 0.4 s, that a voice command on the hub
# just changed the room: every hub event carries its intent. The daemon cannot see those changes -- the
# hub drives the relays directly -- so without this the phone found out only on its next room poll,
# measured at 2 to 3.5 s. `orbitctl esp announce` makes the daemon read the room and push it now.
#
# Intents that change nothing the phone's room screen draws. "confirmed" is here because the yes to a
# proposal is also logged as its own `confirmed` event, which is what triggers the announce; counting
# both would push twice for one change.
_NOT_ROOM = {"wake laptop", "dismissed", "confirmed"}


def changes_room(e):
    ev = e.get("event")
    if ev == "confirmed":
        return True
    if ev == "utterance":
        intent = e.get("intent")
        return bool(intent) and intent not in _NOT_ROOM
    return False


def announce_room():
    """Fire and forget. Speech must never wait on this, and a failed announce costs only the old lag."""
    try:
        subprocess.Popen(["orbitctl", "esp", "announce"],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except Exception:
        pass


def main():
    seen = last_id()
    print(f"orbit-speaker: polling {HUB}:{PORT} every {POLL}s", flush=True)
    load_voice()          # pay the 4 s here, not on the first thing worth saying
    while True:
        try:
            with urllib.request.urlopen(
                    f"http://{HUB}:{PORT}/recent?since={seen or 0}", timeout=5) as r:
                d = json.loads(r.read().decode())
        except Exception:
            time.sleep(5)              # hub asleep or unreachable; say nothing, keep trying
            continue

        hub_last = d.get("last_id", 0)
        if seen is None:
            # First run: adopt the hub's position rather than narrating its backlog.
            seen = hub_last; save_id(seen); time.sleep(POLL); continue

        # The hub's ids restart from 0 whenever `orbit-wake` restarts — they are an in-memory
        # counter, not a durable sequence. This watermark is monotonic, so without this check a hub
        # restart makes every new event *lower* than `seen` and the laptop goes permanently silent
        # while the hub happily reports it is speaking. Observed exactly that: the hub emitting
        # `say: "Mm?"` on ids 6-11 while this sat on seen=51.
        #
        # Resync rather than replay: the backlog is confirmations of things that already happened.
        if hub_last < seen:
            print(f"  hub sequence restarted ({seen} -> {hub_last}); resyncing", flush=True)
            seen = hub_last; save_id(seen); time.sleep(POLL); continue

        for e in d.get("events", []):
            # Before speaking, not after: synthesis can take a second, and the push should race it.
            if changes_room(e):
                announce_room()
            line = e.get("say")
            if line:
                t0 = time.time()
                how = speak(line)
                print(f"  [{e['id']}] {line!r} via {how} in {time.time()-t0:.2f}s", flush=True)
            seen = max(seen, e.get("id", seen))
        save_id(seen)
        time.sleep(POLL)


if __name__ == "__main__":
    main()
