#!/usr/bin/env python3
"""
orbit-understand.py — natural language to one Orbit intent, as a resident sidecar.

Same protocol as `orbit-transcribe.py`: one JSON request per line on stdin, one JSON result per line
on stdout, runnable by hand when something looks wrong.

    {"text": "it's too dark here, can you turn on the lights?"}
        -> {"ok": true, "intent": "relay.main.on", "arg": null, "ms": 1900}

WHY THIS EXISTS
---------------
Asked for directly: *"the fun part of having an voice assitant runnign on high end machine like laptop
is that i can talk to it in proper english and it should execute. so instead of saying exactly turn in
the main light. if i say its too dark here, can you turn on the lights? it should listen and turn on
the main light."*

`voice/intent.rs` matches anchor words. That is fast, predictable and testable, and it cannot do this —
"it's too dark here" contains none of its anchors. So this runs **only when the anchor matcher has
already refused**, which is the tiering the user described: the common phrasings stay on the ~0 ms path
and cost nothing, and the two or three seconds here are only ever paid for a sentence that would
otherwise have failed outright.

WHY A GRAMMAR, AND WHY IT IS NOT OPTIONAL
-----------------------------------------
Output is constrained by a GBNF grammar to exactly the set of valid intent ids and arguments. Measured
without one, on the same model and prompt: `relay.main.off (none)` and `lights.colour(0)` — plausible
looking text that no parser should have to guess at. With it, malformed output is not merely unlikely,
it is unrepresentable. Same principle as the Vosk phrase grammar one tier up.

WHY THE INTENT LIST IS IN THE PROMPT AS WELL AS THE GRAMMAR
----------------------------------------------------------
The grammar says what may be *emitted*; it tells the model nothing about what the options *mean*. With
only the grammar and a few examples, "i want some music, carry on playing" and "secure the machine"
both came back `none` — the model could not have known `media.play` and `lock` existed. Listing them
with a one-line gloss each took the same twelve test sentences from 8/12 to **12/12**.
"""
import json
import os
import sys
import time

def physical_cores():
    """Cores, not hyperthreads — see `n_threads` below for why the difference matters here."""
    try:
        seen = set()
        for cpu in os.listdir("/sys/devices/system/cpu"):
            if not cpu.startswith("cpu") or not cpu[3:].isdigit():
                continue
            p = f"/sys/devices/system/cpu/{cpu}/topology/thread_siblings_list"
            with open(p) as f:
                seen.add(f.read().strip())
        if seen:
            return len(seen)
    except OSError:
        pass
    return max(1, (os.cpu_count() or 4) // 2)


PHYSICAL_CORES = physical_cores()


def available_bytes():
    """`MemAvailable` — the kernel's own estimate of what can be had without swapping."""
    try:
        with open("/proc/meminfo") as f:
            for line in f:
                if line.startswith("MemAvailable:"):
                    return int(line.split()[1]) * 1024
    except OSError:
        pass
    return 0


# Headroom to leave free *after* locking the model. Sized as "enough for a browser, an editor and a
# build" rather than from any formula — the point is that the machine must still be able to absorb a
# large allocation from something else without the kernel having to kill anything.
MLOCK_HEADROOM = 3 * 1024**3

# Set by `should_mlock`, reported in the ready line rather than printed when decided — see there.
MLOCK_NOTE = ""


def should_mlock(model_path):
    """Whether locking the weights in RAM is affordable right now.

    Deliberately decided at load time from the live figure rather than configured. Whether it is safe
    depends entirely on what else the user happens to be running, which no config file can know.
    """
    try:
        need = os.path.getsize(model_path)
    except OSError:
        return False
    avail = available_bytes()
    ok = avail > need + MLOCK_HEADROOM
    # Recorded, **not printed**. The first line this sidecar writes is its readiness handshake, and the
    # daemon reads exactly one line and expects that. Emitting a note here shadowed it: every load was
    # reported as "the model did not load" while the model was in fact loading perfectly. The decision
    # travels in the ready line instead.
    global MLOCK_NOTE
    MLOCK_NOTE = (
        f"{'locking' if ok else 'not locking'} {need // 1024**2} MB of weights in RAM; "
        f"{avail // 1024**2} MB available, {MLOCK_HEADROOM // 1024**2} MB headroom required"
    )
    return ok

MODEL = os.environ.get(
    "ORBIT_LLM_MODEL",
    os.path.expanduser("~/orbit-references/models/qwen2.5-3b-instruct-q4_k_m.gguf"),
)

# Every id here must exist in `voice/intent.rs`'s executor, and every id there that is worth reaching
# by natural language should be here. A mismatch is not dangerous — the Rust side refuses an id it does
# not know — but it is a silently missing feature, so the two lists are worth diffing when either moves.
GRAMMAR = r'''
root ::= plain | witharg
plain ::= "relay.main.on" | "relay.main.off" | "relay.night.on" | "relay.night.off" | "lights.off" | "media.pause" | "media.play" | "media.next" | "query.battery" | "query.light" | "query.fan" | "query.media" | "query.strip" | "query.time" | "lock" | "none"
witharg ::= fan | dim | col | prof
fan ::= "fan.speed(" [0-4] ")"
dim ::= "dimmer.mode(" [0-2] ")"
col ::= "lights.colour(" ("red"|"green"|"blue"|"white"|"warm"|"cool"|"orange"|"purple") ")"
prof ::= "profile(" ("work"|"movie"|"away"|"guest"|"presentation") ")"
'''

SYSTEM = """Map the request to one intent id. Reply with the id only.

relay.main.on / relay.main.off   the ceiling, room or overhead light
relay.night.on / relay.night.off the bedside or night lamp
fan.speed(0-4)                   the fan
dimmer.mode(0-2)                 the dimmer
lights.colour(colour)            the LED strip's colour (NOT the room lights)
lights.off                       release the LED strip
media.pause / media.play / media.next   music and video playback
query.battery                    the phone's battery level
query.light                      which lights are on
query.fan                        what speed the fan is on
query.media                      what is currently playing
query.strip                      what the LED strip is doing
query.time                       the time
lock                             lock the laptop screen
profile(work|movie|away|guest|presentation)  a room scene
none                             anything not in this list

Examples:
"it's dark in here, put the light on" -> relay.main.on
"kill the overhead" -> relay.main.off
"bedside lamp off please" -> relay.night.off
"how much charge has my phone got" -> query.battery
"is the big light on" -> query.light
"what's the fan doing" -> query.fan
"what song is this" -> query.media
"what time is it" -> query.time
"i'm stepping away, secure this" -> lock
"bump the fan to 3" -> fan.speed(3)
"turn the strip blue" -> lights.colour(blue)
"carry on with the music" -> media.play
"that's enough music" -> media.pause
"skip this one" -> media.next
"what's on tv tonight" -> none"""


def say(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def main():
    if not os.path.exists(MODEL):
        say({"ok": False, "error": f"no model at {MODEL}. Set ORBIT_LLM_MODEL."})
        return 1
    try:
        from llama_cpp import Llama, LlamaGrammar
    except Exception as e:                                     # noqa: BLE001
        say({"ok": False, "error": f"llama-cpp-python is not importable: {e}"})
        return 1

    t = time.time()
    try:
        llm = Llama(
            model_path=MODEL,
            n_ctx=2048,
            # Physical cores, not threads. `os.cpu_count()` reports 8 on this i5-8350U, which is 4
            # cores with hyperthreading — and measured on the Whisper sidecar, asking for all 8 made
            # decoding *50% slower* (1789 ms -> 2672 ms) because the two threads on a core fight over
            # one set of execution units. A 15 W part has nothing spare to win back.
            n_threads=PHYSICAL_CORES,
            # The output buffer is `n_batch x vocab x 4` bytes, and Qwen's vocabulary is ~151k tokens —
            # so the default 512 reserves over 300 MB for a prompt that is never longer than a
            # sentence plus a fixed preamble. This is where a 2.0 GB model became 3.5 GB resident.
            n_batch=128,
            # Locking the weights in RAM is the fix for the 25-second stalls — between commands the
            # kernel would page the model out to make room for whatever else was running, and the next
            # question had to fault 2 GB back in before it could start.
            #
            # **Conditional, because the unconditional version cost the user their editor.** `mlock`
            # tells the kernel it may never reclaim these pages. On an idle machine that is a good
            # trade; on this one — 15 GB total, already several GB into zram with a browser and VS Code
            # up — it removed the last slack in the system, and the next process to ask for a large
            # allocation got the OOM killer instead. It was VS Code.
            #
            # So: lock only when the machine can genuinely spare it. A stall is a slow answer; an OOM
            # kill is somebody's unsaved work. Those are not the same cost and should not be traded at
            # the same rate.
            use_mlock=should_mlock(MODEL),
            verbose=False,
        )
        grammar = LlamaGrammar.from_string(GRAMMAR, verbose=False)
    except Exception as e:                                     # noqa: BLE001
        say({"ok": False, "error": f"could not load the model: {e}"})
        return 1
    say({"ok": True, "ready": True, "load_ms": int((time.time() - t) * 1000),
         "mlock": MLOCK_NOTE})

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        rid = None
        try:
            req = json.loads(line)
            text, rid = req.get("text", ""), req.get("id")
        except Exception:                                      # noqa: BLE001
            say({"ok": False, "error": "unparseable request"})
            continue
        if not text:
            say({"ok": False, "id": rid, "error": "no text"})
            continue
        t = time.time()
        try:
            r = llm.create_chat_completion(
                messages=[
                    {"role": "system", "content": SYSTEM},
                    {"role": "user", "content": text},
                ],
                # Twelve is more than any valid answer needs; the grammar stops it earlier anyway.
                max_tokens=12,
                # Zero, because this is classification. The same sentence must map to the same intent
                # every time, or the assistant is a coin flip with a vocabulary.
                temperature=0.0,
                grammar=grammar,
            )
            out = r["choices"][0]["message"]["content"].strip()
        except Exception as e:                                 # noqa: BLE001
            say({"ok": False, "id": rid, "error": f"inference failed: {e}"})
            continue

        intent, arg = out, None
        if "(" in out and out.endswith(")"):
            intent, arg = out[: out.index("(")], out[out.index("(") + 1 : -1]
        say({
            "ok": True,
            # Echoed so the caller can discard an answer to a request it gave up on. Without it a
            # client timeout desynchronises the pipe permanently and every later answer is off by one.
            "id": rid,
            "intent": None if intent == "none" else intent,
            "arg": arg,
            "raw": out,
            "ms": int((time.time() - t) * 1000),
        })
    return 0


if __name__ == "__main__":
    sys.exit(main())
