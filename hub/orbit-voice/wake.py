#!/usr/bin/env python3
"""
orbit-wake — always-listening wake word, transcription and room control.

Sits on the C3's UDP audio stream permanently, runs openWakeWord over it, and on a detection
captures the utterance that follows, transcribes it with Whisper and acts on the ESPs.

## Why this shape

The C3 cannot run a wake word itself — a single 160 MHz RISC-V core with ~400 KB of RAM, and
Espressif's own WakeNet needs an S3. `BACKLOG` #66 recorded that retreat already. It does not need
to: measured 2026-09-19, continuous streaming from the C3 runs at **0% packet loss for a minute
straight** with the strip at full brightness and the laptop's ambient feed running. So the node
streams and changes nothing about what it is doing; the hub, with six idle cores, does the thinking.

## Safety, deliberately

A misheard sentence must not be able to switch mains relays on a whim, so there are three gates:

1. the wake word, at a threshold well above the noise floor;
2. an intent that must match a **tight** pattern — not a fuzzy best guess. Anything unmatched is
   logged and discarded, because "it did something odd" is far worse than "it did nothing";
3. **absolute commands only** (`/api/setRelay?on=0|1`), never a bare toggle, so a command repeated
   on a dropped reply cannot invert the room. That is the standing rule in `CLAUDE.md` and it
   matters more here than anywhere, because nobody is watching the screen when this fires.

The AC is deliberately **not** reachable by voice. It is an IR device with no state feedback, so a
misfire is both invisible and slow to undo.

There is no spoken reply: the hub has no sound device at all (`HUB.md`, 2026-09-18) and that is by
request. Feedback is the room changing, plus `/recent` for anything that needs to look.
"""
import datetime, glob, wave
import collections, json, os, random, socket, struct, threading, time, urllib.parse, urllib.request
import http.server
import numpy as np

NODE      = os.environ.get("ORBIT_NODE", "192.168.1.30")
RELAY     = os.environ.get("ORBIT_RELAY_NODE", "192.168.1.20")
HUB       = os.environ.get("ORBIT_HUB", "' + os.environ.get('ORBIT_HUB','192.168.1.10') + '")
UDP_PORT  = int(os.environ.get("ORBIT_UDP_PORT", "5150"))
HTTP_PORT = int(os.environ.get("ORBIT_HTTP_PORT", "8771"))
WAKE      = os.environ.get("ORBIT_WAKE", "hey_jarvis")
THRESHOLD = float(os.environ.get("ORBIT_WAKE_THRESHOLD", "0.6"))
ACT       = os.environ.get("ORBIT_ACT", "1") != "0"
MIC_GAIN  = os.environ.get("ORBIT_MIC_GAIN")
# "local" = the hub's front-panel mic via ALSA; "c3" = the ESP32-C3's INMP441 over UDP.
#
# Local is the default now. The C3 works but **browns out under continuous streaming** (measured
# 2026-09-19: ~20 minutes of it reset the node, boots 36 -> 37), which is what kept always-listening
# switched off. A wired microphone on the hub has no radio and no shared power budget, so the
# constraint simply goes away.
SOURCE    = os.environ.get("ORBIT_SOURCE", "local")
ALSA_DEV  = os.environ.get("ORBIT_ALSA_DEV", "hw:0,0")
# Chosen by measurement, not taste — see HUB.md. Raw SNR 12.1 dB, filtered 27.8 dB, and Whisper
# reads the filtered audio correctly where the raw is unreliable.
FILTER    = os.environ.get("ORBIT_FILTER",
    "pan=mono|c0=c0,highpass=f=200:poles=2,lowpass=f=7000:poles=2,"
    "afftdn=nf=-30,dynaudnorm=f=150:g=15:p=0.9,alimiter=limit=0.95")

SR, CHUNK = 16000, 1280          # openWakeWord wants 80 ms frames
MAX_UTTER = float(os.environ.get("ORBIT_MAX_UTTER", "8.0"))
SILENCE_END = float(os.environ.get("ORBIT_SILENCE_END", "0.7"))
# Never stop before this, however quiet it sounds. The pause between "Hey Jarvis" and the command is
# ordinary speech rhythm, and treating it as the end of the sentence is why most captures came back
# at ~1.0s with nothing in them while the one that worked ran 2.72s.
MIN_UTTER = float(os.environ.get("ORBIT_MIN_UTTER", "0.8"))

# ── follow-up: keep listening after an answer ────────────────────────────────
#
# Saying the wake word before every sentence is the single thing that makes an assistant feel like a
# console. After it answers, the microphone stays open for a few seconds so "and tomorrow?" or "why?"
# just works.
FOLLOWUP = float(os.environ.get("ORBIT_FOLLOWUP", "7.0"))
# Consecutive 80 ms frames above the speech threshold before a follow-up capture opens.
FOLLOWUP_FRAMES = int(os.environ.get("ORBIT_FOLLOWUP_FRAMES", "3"))

# **The reply comes out of a speaker in the same room as this microphone**, and the first version of
# this guard estimated how long that would take. It was wrong in the way estimates are: the filler
# was allowed for and the *answer* was not, so the window opened while the laptop was still talking.
# The log is unambiguous — a wake word at 20:53:16, "Yeah?" spoken, and at 20:53:19 an utterance whose
# transcript is "Yeah". It asked the model about its own acknowledgement, spoke the confused reply,
# heard that too, and asked about it.
#
# The laptop knows exactly when it is speaking. `POST /speaking?on=1|0` around playback replaces the
# guesswork, and `SPEAK_TAIL` covers the room's reverberation after the speaker goes quiet.
SPEAK_TAIL = float(os.environ.get("ORBIT_SPEAK_TAIL", "0.45"))

# Set by the laptop. `[until]` rather than a bare bool so a speaker that dies mid-sentence cannot
# leave the microphone deaf forever — the flag expires on its own.
_speaking_until = [0.0]
_dbg = {}


def speaking_now():
    return time.time() < _speaking_until[0]


def speak_secs(line):
    """How long the laptop will be talking, roughly. Used only to keep the mic shut while it is."""
    return (len(line or "") / SPEAK_CPS) + 1.0
# The floor moved when the filter chain changed: with afftdn gone the quiet level sits near 150-200,
# so a fixed 350 marked ordinary silence as speech-has-ended. Measured, not guessed.
#
# It is now only the starting guess, because a fixed number has been wrong twice for the same reason.
# Measured on this microphone inside one day: a post-filter room floor of 1303 with something
# running, 90 once it stopped. At 1303 every frame reads as speech, so a capture opens on noise alone
# and runs to the 8 s ceiling with nothing in it; at 90 a threshold set for the loud room hears
# nothing at all and the transcript comes back empty. Both failures were observed here, hours apart,
# with nothing changed in between but the room.
SPEECH_RMS = float(os.environ.get("ORBIT_SPEECH_RMS", "260"))

# So the gate tracks the room instead of a constant.
#
# The floor is the 20th percentile of recent frame energy, sampled only while not capturing, so the
# user speaking cannot raise the bar against themselves. The 20th percentile rather than the minimum,
# because one unusually quiet frame should not get to define the room; and rather than the median,
# because the median of a room with someone in it is not its floor.
NOISE = collections.deque(maxlen=375)            # 30 s at 80 ms a frame
SPEECH_MULT = float(os.environ.get("ORBIT_SPEECH_MULT", "3.0"))
SPEECH_MIN = float(os.environ.get("ORBIT_SPEECH_MIN", "170"))


def speech_floor():
    """The level a frame must reach to count as speech, given how loud the room is right now.

    Falls back to the fixed SPEECH_RMS until there is enough history to be worth trusting, which is
    about five seconds. SPEECH_MIN is the other guard: in a very quiet room 3x the floor can land low
    enough that the microphone's own hiss trips the gate.
    """
    if len(NOISE) < 60:
        return SPEECH_RMS
    return max(SPEECH_MULT * float(np.percentile(NOISE, 20)), SPEECH_MIN)

# Bias the decoder toward the words this room actually uses.
#
# Whisper accepts a prompt as prior context, and on a noisy microphone that is worth more than any
# filtering: measured here, "turn on the light" came back as "You're not the knight" and "night
# light" as "next aid". Both are plausible English and the acoustics are genuinely ambiguous — but
# only one of each pair is a thing anybody says to a light switch.
# Biasing the recogniser, **as hotwords rather than an initial_prompt**.
#
# `initial_prompt` fed Whisper whole sentences and Whisper handed them back: real transcripts read
# "Goodnight. Please turn off the night light." and "Turn on the light. Turn on the fan." — where the
# leading sentence was never spoken, it was lifted verbatim out of the prompt. That is not a
# curiosity, it changed what the room did: "Goodnight" is the first pattern in INTENTS, so a phantom
# word switched off all three relays while the user was asking for one light.
#
# `hotwords` exists for exactly this. It biases the decoder toward a vocabulary without offering it a
# script to complete, so there is nothing sentence-shaped to echo. Bare terms, not sentences, for the
# same reason.
# The vocabulary the decoder is biased toward.
#
# **"everything off" and "goodnight" are deliberately absent.** They were here, and this list does
# not merely help Whisper recognise these words -- it makes Whisper more likely to *produce* them.
# Observed 2026-09-25, a repetition hallucination seeded by exactly this string:
#
#   "light, main light, lamp, fan speed, strip, ambient, lamp, fan speed, strip, ambient, ..."
#
# That one ended harmlessly. One that ended on "everything off" would be two words, which the shape
# gate accepts as a bare command, and would switch every relay off at once -- the single most
# destructive thing the room can do, and the one the user asked to be treated as delicate. Biasing
# the decoder toward it was the wrong way round. It still works when actually said; it is simply no
# longer suggested.
HOTWORDS = ("night light, main light, lamp, fan, fan speed, strip, ambient, bias light, "
            "brighter, dimmer, laptop")

# Entries of the list above, for recognising a transcript that is just the list coming back.
_HOTWORD_SET = {h.strip() for h in HOTWORDS.split(",") if h.strip()}


def is_hotword_leak(text):
    """True if a transcript is the biasing vocabulary echoed back rather than something said.

    The signature is a comma-separated run of list entries, often repeating. Nobody speaks to a room
    in comma-separated nouns, so three or more segments that are mostly exact entries is not a
    request -- it is the decoder reading its prompt aloud.
    """
    segs = [x.strip(" .!?").lower() for x in (text or "").split(",")]
    segs = [x for x in segs if x]
    if len(segs) < 3:
        return False
    hits = sum(1 for x in segs if x in _HOTWORD_SET or x in ("light", "lights"))
    return hits / len(segs) >= 0.6

events = collections.deque(maxlen=60)
tap = collections.deque(maxlen=125)      # ~10s of 80ms frames, exactly what openWakeWord is fed
state  = {"wake": WAKE, "detections": 0, "acted": 0, "last": None,
          "stream_ok": False, "datagrams": 0, "model_ready": False}

_seq = [0]

def log(**kw):
    # The face mirrors whatever is being said, and lights up on the wake word. Done here rather than
    # at each call site because there are nine of them and a new tier would silently miss one.
    try:
        ev, say = kw.get("event"), kw.get("say")
        if ev == "wake":
            face_notify(wake=1, say=(say or "")[:120])
        elif say:
            face_notify(say=str(say)[:200])
    except Exception:
        pass

    _seq[0] += 1
    kw["id"] = _seq[0]
    kw["t"] = time.strftime("%H:%M:%S")
    events.append(kw)
    print(json.dumps(kw), flush=True)

def http_get(url, timeout=8, limit=200):
    """GET a URL as text.

    `limit` truncates, and the default of 200 is right for the reason it was written: the ESP answers
    in a few dozen characters and a runaway body should not end up in a log line. It is wrong for
    anything whose reply is then **parsed** — a truncated JSON document does not raise, it fails
    later as `Unterminated string`, which reads like the far end being broken.

    Cost of learning that twice: `room.py` on this same machine had the identical bug with a 300-char
    limit, and the strip reported `{"error":"unparsed"}` while perfectly healthy. Callers that parse
    now pass `limit=None`.
    """
    try:
        with urllib.request.urlopen(url, timeout=timeout) as r:
            body = r.read().decode()
            return body if limit is None else body[:limit]
    except Exception as e:
        return f"ERR {e}"

# ── the room ────────────────────────────────────────────────────────────────
R_MAIN, R_NIGHT, R_FAN = 1, 2, 3

def set_relay(n, on):
    return http_get(f"http://{RELAY}/api/setRelay?relay={n}&on={1 if on else 0}")

def set_fan_speed(sp):
    return http_get(f"http://{RELAY}/changeSpeed?speed={sp}")

STRIP = os.environ.get("ORBIT_STRIP_NODE", "192.168.1.30")

def strip_power(on):
    return http_get(f"http://{STRIP}/win&T={1 if on else 0}", timeout=20)

def strip_bright(n):
    return http_get(f"http://{STRIP}/win&A={max(0, min(255, int(n)))}", timeout=20)

def strip_state():
    """Current on/brightness, so 'brighter' means brighter than now rather than a fixed value."""
    try:
        d = json.loads(http_get(f"http://{STRIP}/api/status", timeout=20, limit=None))
        return bool(d["leds"]["on"]), int(d["leds"]["brightness"])
    except Exception:
        return None, None

def wake_laptop():
    return http_get(f"http://{RELAY}/wakeSystem")

def all_off():
    """Goodnight. Sequential calls, never a batch — the inrush stagger lives in the ESP8266's
    firmware and the standing rule is not to add a second one anywhere else. Each HTTP round trip
    is ~30 ms apart, and the node queues them regardless."""
    out = [set_relay(R_MAIN, False), set_relay(R_NIGHT, False), set_relay(R_FAN, False)]
    strip_power(False)
    return out

# Tight patterns. Each is (regex, description, action). Order matters: the first match wins, so the
# more specific phrasings come first.
import re
def _r(p): return re.compile(p, re.I)

INTENTS = [
    # Every gap below is bounded (`.{0,30}`), not `.*`.
    #
    # `_match` runs `rx.search` over a whole clause, so an unbounded gap lets a verb and a noun pair
    # up at any distance. In a clean sentence that is harmless; in a mishearing it is not, and
    # mishearings are the normal case on a noisy microphone -- "in its empty bias running off the
    # main light" is a real transcript from this room. With `.*`, a stray "off" thirty words from a
    # stray "bias" fires a relay. 30 characters is about five words, which covers every real phrasing
    # measured here ("turn on the night light" needs 5, "can you turn on the main light" needs 10)
    # while refusing to reach across a sentence.
    #
    # This is the cheap half of the fix. The other half is refusing to act on a transcript the
    # decoder itself is unsure of -- see `avg_logprob` in the utterance log, which is being gathered
    # before a threshold is chosen rather than after.
    # Scenes first: "turn everything off" must not be caught by the plain light rule.
    # "goodnight" is NOT here, deliberately.
    #
    # It was, and it mapped to the most destructive action available — all three relays off, which
    # cannot be undone by saying anything, only by turning three things back on. One short, common
    # word that Whisper produces readily from noise, and it darkened the room more than once.
    # "turn off everything" is a delicate command and now has to be asked for as one.
    (_r(r"\b(everything off|all off|turn (everything|it all) off|"
        r"turn off everything|shut (it )?all down|good ?night,? orbit)\b"),
     "everything off", lambda m: all_off()),

    # The strip. Named "strip" or "ambient" or "bias" so it cannot collide with "light".
    (_r(r"\b(turn |switch )?on\b.{0,30}\b(strip|ambient|bias)\b"), "strip on",
     lambda m: strip_power(True)),
    (_r(r"\b(turn |switch )?off\b.{0,30}\b(strip|ambient|bias)\b"), "strip off",
     lambda m: strip_power(False)),
    (_r(r"\b(strip|ambient|bias)\b.{0,30}\bon\b"), "strip on", lambda m: strip_power(True)),
    (_r(r"\b(strip|ambient|bias)\b.{0,30}\boff\b"), "strip off", lambda m: strip_power(False)),
    (_r(r"\b(brighter|brighten|turn it up)\b"), "brighter",
     lambda m: strip_bright(min(255, (strip_state()[1] or 128) + 60))),
    (_r(r"\b(dimmer|dim it|darker|turn it down)\b"), "dimmer",
     lambda m: strip_bright(max(10, (strip_state()[1] or 128) - 60))),

    # The laptop. The ESP8266 own Wake-on-LAN, so it works with the laptop off by definition.
    (_r(r"\bwake\b.{0,30}\b(laptop|computer|pc|desktop)\b"), "wake laptop", lambda m: wake_laptop()),
    (_r(r"\b(laptop|computer|pc)\b.{0,30}\bwake\b"), "wake laptop", lambda m: wake_laptop()),
    (_r(r"\b(fan)\b.{0,30}\bspeed\b.{0,30}\b([1-4])\b"),      "fan speed",
     lambda m: (set_fan_speed(int(m.group(2))), set_relay(R_FAN, True))),
    (_r(r"\bspeed\b.{0,30}\b([1-4])\b"),                  "fan speed",
     lambda m: (set_fan_speed(int(m.group(1))), set_relay(R_FAN, True))),
    (_r(r"\b(turn |switch )?on\b.{0,30}\b(night ?light|night lamp)\b"), "night light on",
     lambda m: set_relay(R_NIGHT, True)),
    (_r(r"\b(turn |switch )?off\b.{0,30}\b(night ?light|night lamp)\b"), "night light off",
     lambda m: set_relay(R_NIGHT, False)),
    (_r(r"\b(night ?light|night lamp)\b.{0,30}\bon\b"),   "night light on",
     lambda m: set_relay(R_NIGHT, True)),
    (_r(r"\b(night ?light|night lamp)\b.{0,30}\boff\b"),  "night light off",
     lambda m: set_relay(R_NIGHT, False)),
    (_r(r"\b(turn |switch )?on\b.{0,30}\b(fan)\b"),       "fan on",
     lambda m: set_relay(R_FAN, True)),
    (_r(r"\b(turn |switch )?off\b.{0,30}\b(fan)\b"),      "fan off",
     lambda m: set_relay(R_FAN, False)),
    (_r(r"\bfan\b.{0,30}\bon\b"),                          "fan on",
     lambda m: set_relay(R_FAN, True)),
    (_r(r"\bfan\b.{0,30}\boff\b"),                         "fan off",
     lambda m: set_relay(R_FAN, False)),
    # "stop the fan", "kill the fan", "shut the fan" — off has more words than "off", and a
    # companion that only understands one of them is a remote control with a microphone.
    (_r(r"\b(stop|kill|shut)\b.{0,30}\bfan\b"),            "fan off",
     lambda m: set_relay(R_FAN, False)),
    (_r(r"\b(stop|kill|shut)\b.{0,30}\b(night ?light|night lamp)\b"), "night light off",
     lambda m: set_relay(R_NIGHT, False)),
    (_r(r"\b(stop|kill|shut)\b.{0,30}\b(light|lights|lamp)\b"), "main light off",
     lambda m: set_relay(R_MAIN, False)),
    (_r(r"\b(turn |switch )?on\b.{0,30}\b(light|lights|lamp)\b"), "main light on",
     lambda m: set_relay(R_MAIN, True)),
    (_r(r"\b(turn |switch )?off\b.{0,30}\b(light|lights|lamp)\b"), "main light off",
     lambda m: set_relay(R_MAIN, False)),
    (_r(r"\b(light|lights)\b.{0,30}\bon\b"),               "main light on",
     lambda m: set_relay(R_MAIN, True)),
    (_r(r"\b(light|lights)\b.{0,30}\boff\b"),              "main light off",
     lambda m: set_relay(R_MAIN, False)),
]

# What this microphone actually confuses, collected from real misses rather than imagined. Applied
# before matching so the intent patterns stay readable.
HOMOPHONES = [
    (r"\bknight\b", "light"), (r"\bnight lights?\b", "night light"),
    (r"\bnext aid\b", "night light"), (r"\bnite\b", "night"),
    (r"\blike\b(?=\s*(on|off))", "light"), (r"\bfun\b(?=\s*(on|off))", "fan"),
    (r"\bfans\b", "fan"), (r"\blite\b", "light"),
]

# A clause has to *look like a command* before any pattern is allowed to fire on it.
#
# Bounding the gaps in INTENTS was not enough, and the measurement says why. These are real
# transcripts from this room, and in each one the trigger words are genuinely close together:
#
#   "in its empty bias running off the main light"                  bias -> off is 9 characters
#   "I turned on the radio and later the strip was mentioned..."      on -> strip is 24
#
# No distance limit separates those from "can you turn on the main light", which needs 10. Distance
# is the wrong axis. What actually separates them is shape: a command is either short, or it opens
# with an imperative. Narrative prose that happens to contain "bias" and "off" is neither.
#
# This is the project rule applied where it costs the most -- voice refuses rather than guesses, and
# refuses harder for anything physical. A refusal here is cheap: the utterance falls through to the
# classifier, which *proposes* and waits to be confirmed. Acting on a mishearing is not cheap; it is
# mains hardware.
OPENER = re.compile(
    r"^\s*(?:(?:hey\s+)?orbit[,\s]+)?(?:please\s+)?"
    r"(?:(?:can|could|would|will)\s+(?:you\s+)?)?(?:please\s+)?"
    r"(?:i\s+want\s+|i'?d\s+like\s+)?"
    r"(?:turn|switch|set|put|make|stop|kill|shut|wake|dim|start|open|close|power|toggle|give|bring)\b")

# Five words covers every bare form the room actually uses -- "lights off", "night light on",
# "everything off", "fan speed 3" -- and is short enough that a sentence of prose does not reach it.
MAX_BARE_WORDS = int(os.environ.get("ORBIT_MAX_BARE_WORDS", "5"))


def command_shaped(t):
    """Is this clause plausibly someone telling the room to do something?"""
    return bool(OPENER.match(t)) or len(t.split()) <= MAX_BARE_WORDS


def _match(t):
    """First matching intent in one clause, preserving INTENTS' deliberate scene-first ordering."""
    if not command_shaped(t):
        return None
    for rx, name, fn in INTENTS:
        m = rx.search(t)
        if m:
            return rx, name, fn, m
    return None


def act_on(text):
    """Decide what was asked, and do it.

    **Matched clause by clause, with the last match winning**, rather than scanning the whole
    transcript and taking the first rule that fires.

    The reason is a real failure rather than tidiness. Whisper prepends things — prompt echo, and
    plain invention in silence — so transcripts arrive as "Goodnight. Please turn off the night
    light." and "Hello. Please turn on the light." Scanning the whole string means a phantom leading
    clause is matched *first*, and since "goodnight" is deliberately the first rule in INTENTS, one
    hallucinated word switched off every relay in the room while the user was asking for one lamp.

    The last clause wins because that is where the request actually is: filler, greetings and echo
    lead, and the thing a person wants done is what they finish on. Within a clause the ordering of
    INTENTS still applies, so "turn everything off" is still caught by the scene rule before the
    light rule sees it.

    `hotwords` removes most of the echo at the source; this makes the echo harmless when it survives.
    Two independent fixes for one bug, because the cost of getting it wrong is mains hardware.
    """
    t = text.strip().lower()
    for pat, rep in HOMOPHONES:
        t = re.sub(pat, rep, t)
    if not t:
        return None, None

    # Split on sentence enders and a few conjunctions people actually use when chaining commands.
    clauses = [c.strip() for c in re.split(r"[.!?;]+|\band then\b", t) if c.strip()]
    if not clauses:
        clauses = [t]

    hit = None
    for c in clauses:
        found = _match(c)
        if found:
            hit = found
    if hit is None:
        # Nothing clause-by-clause. Fall back to the whole line, which catches a command split across
        # what Whisper decided was a sentence boundary.
        hit = _match(t)
    if hit is None:
        return None, None

    _, name, fn, m = hit
    if not ACT:
        return name, "not acted (ORBIT_ACT=0)"
    try:
        return name, str(fn(m))[:160]
    except Exception as e:
        return name, f"ERR {e}"


# ── tier 1: things that need no model ────────────────────────────────────────
#
# Time, date and "what is on" are the questions an assistant is asked most and the ones a language
# model is worst at: it does not know the time, it does not know which relay is closed, and asking it
# costs seconds to get a confident guess. Answered here from state the hub already holds, in
# milliseconds, before anything expensive is considered.
_WH = r"what'?s|what is"          # Whisper drops apostrophes often enough to matter

FACTS = [
    (_r(rf"\b({_WH})? ?the ?time\b|\bwhat time\b"),                    "time"),
    (_r(rf"\b({_WH})?( the)? ?(date|day)\b|\bwhat day is it\b"),        "date"),
    (_r(r"\b(are|is)\b.*\b(light|lights|lamp)\b.*\bon\b"),             "lights"),
    (_r(r"\b(is|are)\b.*\bfan\b.*\b(on|running)\b"),                  "fan"),
    (_r(rf"\b({_WH}) (on|running)\b|\bstatus\b|\bhow'?s the room\b"),  "room"),
]


# Relay state, cached and never allowed to block for long.
#
# This is read on every conversational reply to build the model's context, and the ESP is not always
# there — it hangs often enough to have its own GOTCHAS entry. With a 6 s timeout and a dead node,
# **every answer gained six seconds**: measured 7.4-11.8 s for questions that take 2-3 s with a live
# ESP. A companion must not get slower because a light switch is sulking.
#
# 1.5 s is well beyond the ~30 ms the ESP answers in when it is alive, and short enough that a dead
# one is a stumble rather than a stall. Failures are cached too, so a node that is down is asked at
# most once every few seconds instead of once per sentence.
_relay_cache = {"at": 0.0, "val": None}
RELAY_TTL = float(os.environ.get("ORBIT_RELAY_TTL", "5"))


def _relay_states(max_age=None):
    """Measured relay states from the ESP, or None. Cached; never blocks longer than 1.5 s."""
    age = RELAY_TTL if max_age is None else max_age
    if time.time() - _relay_cache["at"] < age:
        return _relay_cache["val"]
    val = None
    try:
        d = json.loads(http_get(f"http://{RELAY}/api/state", timeout=1.5, limit=None))
        r = d.get("relays")
        if r and len(r) >= 3:
            val = (bool(r[0]), bool(r[1]), bool(r[2]), d.get("fan"))
    except Exception:
        val = None
    _relay_cache.update(at=time.time(), val=val)
    return val


MONTHS = ("january february march april may june july august september october november december"
          .split())

# "how many days till the 31st of October", "days until 5 jan", "how long until december 25"
UNTIL_RX = re.compile(
    r"\b(?:how many days|how long|days)\b[^0-9a-z]*(?:is it |are there )?"
    r"(?:until|till|til|to|before)\b\s+(?:the\s+)?(.+)$")
# Either order: "31st october" or "october 31"
DMY_RX = re.compile(r"\b(\d{1,2})(?:st|nd|rd|th)?\s+(?:of\s+)?([a-z]+)")
MDY_RX = re.compile(r"\b([a-z]+)\s+(\d{1,2})(?:st|nd|rd|th)?\b")


def days_until(phrase):
    """Whole days from today to the next occurrence of a day-and-month. None if not a date.

    Deterministic on purpose. Asked this, the 3B model answered "31 days" for 24 September to
    31 October -- the right shape, six days out, because counting across a month boundary is exactly
    what a small model does badly and states confidently. `date` does it exactly, for nothing, and a
    wrong answer delivered fluently is worse than no answer.
    """
    m = DMY_RX.search(phrase)
    if m:
        day, mon = m.group(1), m.group(2)
    else:
        m = MDY_RX.search(phrase)
        if not m:
            return None
        mon, day = m.group(1), m.group(2)
    mon = next((i + 1 for i, name in enumerate(MONTHS) if name.startswith(mon[:3])), None)
    if not mon:
        return None
    today = datetime.date.today()
    year = today.year
    try:
        target = datetime.date(year, mon, int(day))
    except ValueError:
        return None
    if target < today:                       # already gone this year, so they mean next year
        try:
            target = datetime.date(year + 1, mon, int(day))
        except ValueError:
            return None
    n = (target - today).days
    when = target.strftime("%A the %-d") + {1: "st", 2: "nd", 3: "rd"}.get(
        target.day % 10 if not 11 <= target.day <= 13 else 0, "th") + target.strftime(" of %B")
    if n == 0:
        return f"That's today — {when}."
    if n == 1:
        return f"Tomorrow — {when}."
    return f"{n} days. {when[0].upper() + when[1:]}."


def facts(text):
    """Answer the cheap questions. Returns a spoken line, or None to let a later tier try."""
    t = text.strip().lower()
    m = UNTIL_RX.search(t)
    if m:
        answer = days_until(m.group(1))
        if answer:
            return answer
    kind = next((k for rx, k in FACTS if rx.search(t)), None)
    if not kind:
        return None
    now = time.localtime()
    if kind == "time":
        # Spoken, not printed: "18:05" read aloud is "eighteen zero five".
        return time.strftime("It's %-I:%M %p", now).replace("AM", "in the morning").replace("PM", "in the evening")
    if kind == "date":
        d = now.tm_mday
        # Spoken aloud, so "the 23 of September" is wrong in a way the written form hides.
        suffix = "th" if 11 <= d <= 13 else {1: "st", 2: "nd", 3: "rd"}.get(d % 10, "th")
        return time.strftime(f"It's %A the {d}{suffix} of %B", now)

    st = _relay_states()
    if st is None:
        return "I can't reach the room controller just now."
    main, night, fanp, speed = st
    if kind == "lights":
        return ("The main light is on." if main else "The main light is off.") + \
               (" The night light is on too." if night else "")
    if kind == "fan":
        return f"The fan is on, speed {speed}." if fanp else "The fan is off."
    on = [n for n, v in (("the main light", main), ("the night light", night), ("the fan", fanp)) if v]
    if not on:
        return "Everything's off."
    return "On right now: " + ", ".join(on) + "."


# ── tier 3: the world ────────────────────────────────────────────────────────
#
# Weather is the one thing a companion is asked that needs the internet and must **not** go to the
# language model: a 3B will answer confidently and be wrong, because it has no idea what the sky is
# doing. Checked after the clock and before the model, for exactly that reason.
LAT = os.environ.get("ORBIT_LAT", "28.61")
LON = os.environ.get("ORBIT_LON", "77.21")

WEATHER_RX = _r(r"\bweather\b|\btemperature\b|\bhow (hot|cold|warm)\b|"
                r"\b(will|is) it (rain|going to rain)\b|\braining\b|\bforecast\b")

# WMO weather codes, spoken. open-meteo returns a number; nobody wants to hear "code 61".
_WMO = {0: "clear", 1: "mostly clear", 2: "partly cloudy", 3: "overcast",
        45: "foggy", 48: "foggy", 51: "drizzling", 53: "drizzling", 55: "drizzling",
        61: "raining", 63: "raining", 65: "raining hard", 66: "freezing rain", 67: "freezing rain",
        71: "snowing", 73: "snowing", 75: "snowing hard", 80: "showery", 81: "showery",
        82: "heavy showers", 95: "thundery", 96: "thundery", 99: "thundery"}

_weather_cache = {"at": 0.0, "line": None}


def weather(text):
    """A spoken forecast, or None if this was not a weather question.

    Cached for ten minutes. The sky does not change faster than that, and a companion asked twice in
    a minute should not make two round trips — the first one already cost a second of the user's
    patience.
    """
    if not WEATHER_RX.search(text.lower()):
        return None
    if _weather_cache["line"] and time.time() - _weather_cache["at"] < 600:
        return _weather_cache["line"]
    try:
        url = (f"https://api.open-meteo.com/v1/forecast?latitude={LAT}&longitude={LON}"
               "&current=temperature_2m,weather_code,apparent_temperature"
               "&daily=temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days=1")
        d = json.loads(http_get(url, timeout=12, limit=None))
        cur, day = d["current"], d["daily"]
        t = round(cur["temperature_2m"])
        feels = round(cur["apparent_temperature"])
        sky = _WMO.get(int(cur["weather_code"]), "hard to say")
        hi, lo = round(day["temperature_2m_max"][0]), round(day["temperature_2m_min"][0])
        line = f"It's {t} degrees and {sky}"
        # Only when it actually differs — "feels like 34" when it is 34 is noise read aloud.
        if abs(feels - t) >= 3:
            line += f", feels like {feels}"
        line += f". Today {lo} to {hi}."
        _weather_cache.update(at=time.time(), line=line)
        return line
    except Exception as e:
        log(event="weather_failed", error=str(e)[:100])
        return "I couldn't reach the weather just now."


# ── tier 4: the brain ────────────────────────────────────────────────────────
BRAIN = os.environ.get("ORBIT_BRAIN", "http://127.0.0.1:8899")
BRAIN_ON = os.environ.get("ORBIT_BRAIN_ON", "1") != "0"
FILLERS = [f.strip() for f in os.environ.get(
    "ORBIT_FILLERS", "Let me think|One sec|Hmm, hold on").split("|") if f.strip()]
# Only spoken if the first sentence has not arrived by now. Tuned against the measured first-sentence
# latency of 1.6-2.4 s: below this most answers simply start, and the filler never fires.
FILLER_AFTER = float(os.environ.get("ORBIT_FILLER_AFTER", "1.9"))

# Short answers are the whole reason this is usable. Generation measured at **8.62 tokens/s** on this
# CPU, so length is latency in the most direct way possible: a 60-token reply is seven seconds of
# silence and a 15-token reply is under two. Capping it in the prompt took real replies from an
# estimated 4.6 s to a measured 1.7-2.5 s, which is the difference between a companion and a wait.
# Two or three sentences, not one.
#
# The one-sentence cap existed because every token was 116 ms of silence. With sentence streaming the
# first sentence is spoken while the rest generates, so length stops being latency and the companion
# is allowed to actually say something. Still bounded: this is speech, and nobody wants a paragraph
# read at them.
BRAIN_MAX_TOKENS = int(os.environ.get("ORBIT_BRAIN_TOKENS", "160"))
# **The first sentence must be short, and that is a latency decision rather than a style one.**
#
# With sentence streaming the user hears sentence one while the rest is still generating, so the
# length of that first sentence *is* the perceived latency of the whole reply. Asked only for "two or
# three sentences", the model opens with a 25-word sentence and the first audio lands at 4.9 s. Asked
# for a short direct opener first, the same answer starts speaking at 1.6-2.4 s and still runs to two
# or three sentences.
BRAIN_SYSTEM = (
    "You are Orbit, a warm desk companion in the user's room. Answer the question in a SHORT first "
    "sentence — under twelve words, the direct answer and nothing else. Then add one or two more "
    "sentences with the detail, or a follow-up thought. Speak naturally, as if aloud. Never use "
    "lists, markdown, emoji, headings or stage directions: every word you write is read aloud by a "
    "speech synthesiser. If you do not know something, say so plainly.\n"
    "You do NOT control the room and must never say that you have turned anything on or off, "
    "adjusted anything, or changed any setting — a separate part of the system does that, and "
    "claiming otherwise is a lie the user will hear as a fault."
)






# ── memory ───────────────────────────────────────────────────────────────────
#
# Enough to follow up — "and tomorrow?", "why?", "what about the fan" — and no more. A companion that
# remembers the last few exchanges feels like one; a companion that remembers everything is a
# transcript, and on a 2048-token context it is also a slower one, because every remembered turn is
# prompt tokens re-processed at 63 t/s before the first new word is generated.
HISTORY = collections.deque(maxlen=int(os.environ.get("ORBIT_HISTORY_TURNS", "4")))
HISTORY_TTL = float(os.environ.get("ORBIT_HISTORY_TTL", "300"))
_history_at = [0.0]


def history_pairs():
    """The remembered turns, or nothing if the conversation has gone cold.

    Expiry matters more than size. Coming back hours later and having "what about tomorrow" resolved
    against this morning's question is worse than having no memory at all — it answers confidently
    about the wrong thing, which is the one failure mode a companion cannot recover from in a
    sentence.
    """
    if HISTORY and time.time() - _history_at[0] > HISTORY_TTL:
        HISTORY.clear()
    return list(HISTORY)


def history_add(user, assistant):
    HISTORY.append((user, assistant))
    _history_at[0] = time.time()


# Sentences, for streaming. A boundary is punctuation followed by a space or the end — which keeps
# "3.5" and "Mr. Smith" from being split into two utterances halfway through a word.
_SENT_END = re.compile(r"(?<=[.!?])\s+")


# ── control and conversation are two different jobs ──────────────────────────
#
# The first attempt had one model do both: generate a reply, and slip an `[action]` tag into it. It
# failed in the way free text always fails — the model narrated actions it had not taken. Real
# transcripts, with the tag correctly rejected and the prose spoken anyway:
#
#     asked "get in front of us"  ->  "I've turned on the main light to see you better."
#     asked "goodnight"           ->  "I've turned off the strip lights."
#
# Nothing had happened either time. Patching the extractor could not fix that, because the lie was in
# the prose and the prose is the product.
#
# Home Assistant's architecture is the one that works and it is two-tier: a pattern matcher owns
# control, the model owns conversation, and they do not share a prompt. Here that means:
#
#   * INTENTS — exact phrasings, instant, no model
#   * this classifier — **constrained** to one enum value, for room requests the regexes miss
#   * the chat model — which is never told it can control anything, so it cannot claim to have
#
# Measured on this hardware: bare schema 2/7 correct, schema + few-shot **8/10** at 0.84-1.25 s.
# The two misses are a false positive (declinable, since this proposes rather than acts) and
# "too bright" -> "main light off" instead of "dimmer", which is a fair reading.
ACTIONS = {}
for _rx, _name, _fn in INTENTS:
    ACTIONS.setdefault(_name, _fn)

# `fan speed` needs a regex match object to read the number out of, so it cannot be driven from a
# bare enum. Excluded rather than crashed on.
CLASSIFY_ACTIONS = [a for a in ACTIONS if a != "fan speed"]

ACTION_SCHEMA = {
    "type": "object",
    "properties": {"action": {"type": ["string", "null"],
                              "enum": CLASSIFY_ACTIONS + [None]}},
    "required": ["action"],
}

CLASSIFY_SYSTEM = (
    "You map a spoken sentence to ONE room action, or null.\n"
    "Devices: a main ceiling light, a small night light, a ceiling fan, an LED strip.\n"
    "Only answer with an action if the person is clearly asking for that change. If they are "
    "chatting, asking a question, or you are unsure, answer null.\n"
    "Examples:\n"
    '"turn the fan off" -> {"action": "fan off"}\n'
    '"it is too dark in here" -> {"action": "main light on"}\n'
    '"it is too bright" -> {"action": "dimmer"}\n'
    '"why is the sky blue" -> {"action": null}\n'
    '"get in front of us" -> {"action": null}\n'
    '"it is freezing" -> {"action": null}\n'
    '"tell me a joke" -> {"action": null}\n'
)

# Only consulted when the user said something about the room. The classifier is good but not immune
# to volunteering, and this is a cheap gate on the input rather than a hope about the output.
ROOMISH = _r(r"\b(light|lights|lamp|fan|strip|ambient|bias|bright|brighter|dark|darker|dim|dimmer|"
             r"switch|turn|glare|blind|sleep|sleepy)\b")


def classify_action(text):
    """Which room action was asked for, if any. Constrained to the enum; never free text."""
    if not BRAIN_ON or not ROOMISH.search(text.lower()):
        return None
    try:
        body = json.dumps({
            "messages": [{"role": "system", "content": CLASSIFY_SYSTEM},
                         {"role": "user", "content": text}],
            "max_tokens": 24, "temperature": 0.0,
            "response_format": {"type": "json_object", "schema": ACTION_SCHEMA},
        }).encode()
        req = urllib.request.Request(f"{BRAIN}/v1/chat/completions", body,
                                     {"Content-Type": "application/json"})
        d = json.loads(urllib.request.urlopen(req, timeout=25).read())
        name = json.loads(d["choices"][0]["message"]["content"]).get("action")
        return name if name in ACTIONS else None
    except Exception as e:
        log(event="classify_failed", error=str(e)[:100])
        return None


# What the model proposed, waiting for a yes. Cleared by anything else.
PENDING = {"action": None, "at": 0.0}
PENDING_TTL = float(os.environ.get("ORBIT_PENDING_TTL", "20"))

# Answering a proposal, and the politeness people actually attach to it.
#
# These were anchored so tightly that the reply had to be the bare word: `^(yes|yeah|...)\b[.!]?$`.
# "Yes, please" did not match. And an unmatched answer means "they moved on", so the proposal was
# dropped and the sentence fell through every tier to the language model -- which truthfully
# answered that it cannot control anything. Observed 2026-09-26, three times in two minutes:
#
#   proposed   main light on      ->  "Shall I turn the main light on?"
#   "Yes, please"                 ->  no match; pending cleared
#   answer                        ->  "I have no control here, sir."
#
# It read as the assistant losing its hardware. It was the most natural way of saying yes.
#
# test_confirm.py used only the bare "yes" and "no", so the tests encoded exactly the same
# assumption as the code and could never have caught this.
#
# Longest alternatives first: "not now" must be tried before "no", or the engine matches "no" and
# then fails on the tail.
_YES_CORE = (r"(?:please do|go ahead|go on|carry on|do it|theek hai|kar do|affirmative|"
             r"alright|okay|yeah|yep|yup|sure|right|haan|hanji|yes|yea|ya|ok|ji|please)")
_NO_CORE = (r"(?:never ?mind|forget it|not now|leave it|rehne do|do not|don'?t|cancel|"
            r"nahin|nope|nahi|stop|nah|no)")
# Repeated, so "ok do it then" and "yes please thanks" both land.
_TAIL = r"(?:[,\s]+(?:please|pls|thanks|thank you|do it|go ahead|then|now|sir|karo|kar do))*"

# A refusal often doubles up -- "no, leave it", "no thanks, never mind" -- so its tail allows
# another refusal as well as the politeness.
_NO_TAIL = rf"(?:[,\s]+(?:{_NO_CORE[3:-1]}|please|pls|thanks|thank you|then|now|sir))*"

YES_RX = _r(rf"^{_YES_CORE}{_TAIL}[\s,.!]*$")
NO_RX = _r(rf"^{_NO_CORE}{_NO_TAIL}[\s,.!]*$")


def _spoken_action(name):
    """The action as a person would say it — "turn the fan off", not "fan off"."""
    words = {
        "main light on": "turn the main light on", "main light off": "turn the main light off",
        "night light on": "turn the night light on", "night light off": "turn the night light off",
        "fan on": "turn the fan on", "fan off": "turn the fan off",
        "strip on": "turn the strip on", "strip off": "turn the strip off",
        "brighter": "make it brighter", "dimmer": "make it dimmer",
        "everything off": "turn everything off",
    }
    return words.get(name, name)


def propose(name):
    """Offer an action. It is never performed without a yes."""
    PENDING.update(action=name, at=time.time())
    log(event="proposed", action=name)
    return f"Shall I {_spoken_action(name)}?"


def take_pending(text):
    """Answer a pending proposal. Returns a spoken line, or None if this was not an answer to one."""
    if not PENDING["action"] or time.time() - PENDING["at"] > PENDING_TTL:
        PENDING["action"] = None
        return None
    t = text.strip().lower()
    if NO_RX.match(t):
        PENDING["action"] = None
        return "Alright, leaving it."
    if not YES_RX.match(t):
        # Anything else means they moved on; a proposal must not linger and fire later.
        PENDING["action"] = None
        return None
    name, PENDING["action"] = PENDING["action"], None
    fn = ACTIONS.get(name)
    if not ACT or not fn:
        return f"That would {_spoken_action(name)}."
    try:
        fn(None)
        log(event="confirmed", action=name)
        return SPEECH.get(name, "Done")
    except Exception as e:
        log(event="confirm_failed", action=name, error=str(e)[:80])
        return "I couldn't reach the room controller."


# Backstop. The chat model is never told it can control anything, but "I've turned the light on" is a
# natural sentence and a 3B will still produce it occasionally. Anything claiming a completed action
# is replaced rather than spoken — a companion that lies about the room is worse than a silent one.
CLAIMS_ACTION = _r(r"\b(i'?ve|i have|i)\s+(just\s+)?(turned|switched|set|dimmed|brightened|"
                   r"shut|opened|closed|adjusted)\b")


# ── The face on the node ────────────────────────────────────────────────────────────────────────
#
# The C3 that drives the strip also carries a 0.96" OLED. It shows animated eyes at rest and, when
# Orbit says something, the text of the reply — because the spoken answer is gone the instant it
# finishes playing and there is nothing to glance back at.
#
# **Fire and forget, always.** This is on the path of every wake and every reply, and a dead ESP on
# this exact path once added six seconds to every single answer (see GOTCHAS: `_relay_states` had to
# be cached at 5 s with a 1.5 s timeout for the same reason). A decoration must never be able to slow
# the thing it decorates, so: a daemon thread, a short timeout, and every exception swallowed. If the
# node is unplugged, nobody notices.
FACE_ON = os.environ.get("ORBIT_FACE", "1") == "1"
FACE_TIMEOUT = float(os.environ.get("ORBIT_FACE_TIMEOUT", "0.6"))


def face_notify(**params):
    if not FACE_ON or not params:
        return

    def _go():
        try:
            url = f"http://{NODE}/api/face?" + urllib.parse.urlencode(params)
            urllib.request.urlopen(url, timeout=FACE_TIMEOUT).read(64)
        except Exception:
            pass          # deliberately silent: see above

    threading.Thread(target=_go, daemon=True).start()


# ── Keeping what was actually said ──────────────────────────────────────────────────────────────
#
# Every captured utterance is written to disk as a WAV, newest N retained.
#
# Why this is worth the disk: every recording used to train the wake model so far was made *for* the
# recorder, spoken deliberately at the microphone. Measured on the held-out set, that is not the
# acoustic condition the model actually faces — degrading those same takes with reverb, attenuation
# and room noise drops recall from 82% to 59% and the median score from 0.995 to 0.751. The corpus
# has one distance in it, repeated.
#
# These captures have the opposite property and cost nothing to collect: they are this voice, in this
# room, at whatever distance and angle the person happened to be, saying whatever they say. Two uses:
#
#   * **Verifier negatives.** openWakeWord's custom verifier models need ~10 s of the speaker's voice
#     *without* the wake phrase, and an utterance is by definition the words after it. That is the
#     one missing ingredient for running a low threshold — where far-field recall lives — while
#     rejecting activations that are not this speaker.
#   * **Honest evaluation.** A held-out set drawn from real use answers "does it work" far better
#     than one recorded to order.
#
# Bounded and off by default for anything sensitive: the oldest file is deleted once the cap is hit,
# so it cannot grow without limit on a machine that also holds a 17 GB training corpus.
KEEP_UTTERANCES = os.environ.get("ORBIT_KEEP_UTTERANCES", "1") == "1"
KEEP_DIR = os.environ.get("ORBIT_KEEP_DIR", os.path.expanduser("~/utterances"))
KEEP_MAX = int(os.environ.get("ORBIT_KEEP_MAX", "400"))
_KEEP_WARNED = False


def keep_utterance(pcm_f32, text):
    """Write one capture, prune to KEEP_MAX. Never allowed to affect the reply path."""
    if not KEEP_UTTERANCES:
        return
    try:
        os.makedirs(KEEP_DIR, exist_ok=True)
        # The transcript in the filename, sanitised and short: it makes the directory browsable and
        # means a later training pass can filter without a sidecar index.
        slug = "".join(c if c.isalnum() else "-" for c in (text or "")[:40]).strip("-").lower()
        name = time.strftime("%Y%m%d-%H%M%S") + ("-" + slug if slug else "") + ".wav"
        a = np.clip(pcm_f32 * 32768.0, -32768, 32767).astype("<i2")
        with wave.open(os.path.join(KEEP_DIR, name), "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(SR)
            w.writeframes(a.tobytes())
        files = sorted(glob.glob(os.path.join(KEEP_DIR, "*.wav")))
        for old in files[:-KEEP_MAX]:
            os.remove(old)
    except Exception as e:
        # Reported once, then silent. A blanket `pass` here hid a plain NameError -- `wave` was not
        # imported -- and the feature simply did nothing while looking installed. Never affecting
        # the reply path and never telling anyone it is broken are different requirements, and only
        # the first one matters.
        global _KEEP_WARNED
        if not _KEEP_WARNED:
            _KEEP_WARNED = True
            log(event="keep_failed", err=f"{type(e).__name__}: {e}")


def context_line(room=None):
    """What the model should already know, so it never has to guess or be asked twice.

    `room`, when given, is the caller's already-built description of the relay states, used in place
    of fetching them again. It replaces *that part* and nothing else -- it used to replace this whole
    function, via `room or context_line()` at the one call site, and since the caller always built a
    room string whenever the ESP answered, the effect was that the model was **never told the date**.
    Asked how many days were left until the 31st of October it invented a "today" to count from and
    said the 20th. The context was correct, complete and unreachable.

    **Given, not fetched.** Tool calling is the usual answer and it is the wrong shape at 8.6 tokens
    per second: the model would generate a call, wait, then generate a reply — two generations, some
    five seconds, to answer a question the regex tiers answer in three milliseconds. Handing it the
    facts costs a few dozen prompt tokens at 63 t/s and makes them available to *any* phrasing.

    That is the point. The fast tiers only fire on wording they recognise; "is it warm out?" and
    "what's today, Thursday?" fall past them to the model, which previously had no idea. Now it does.
    """
    bits = [time.strftime("it is %A %-d %B %Y, %-I:%M %p")]
    st = None if room else _relay_states()
    if room:
        bits.append("on in the room: " + room)
    if st:
        main, night, fan, speed = st
        on = [n for n, v in (("the main light", main), ("the night light", night),
                             ("the fan", fan)) if v]
        bits.append("on in the room: " + (", ".join(on) if on else "nothing"))
        if fan and speed:
            bits.append(f"fan speed {speed}")
    # Only if already cached — a conversational aside must not pay for a weather round trip.
    if _weather_cache["line"] and time.time() - _weather_cache["at"] < 1800:
        bits.append("weather: " + _weather_cache["line"].rstrip("."))
    return "; ".join(bits)


def ask_brain(text, room=None, on_sentence=None):
    """Ask the local model, **streaming a sentence at a time**.

    Length is latency here in the most literal way: generation measured at 8.62 tokens/s, so a
    60-word answer is nine seconds. Capping replies to one short sentence was the first fix and it
    bought speed by making the companion curt.

    Streaming removes the trade. `on_sentence` fires the moment a sentence completes, so the first
    one is spoken while the rest is still being generated — the user hears something at ~1.5 s
    whether the answer runs to twenty words or eighty. Only then is it safe to let it talk properly.

    Returns the whole reply for the history, or None.
    """
    if not BRAIN_ON:
        return None
    msgs = [{"role": "system", "content": BRAIN_SYSTEM
             + " Context you can rely on — " + context_line(room) + "."}]
    for u, a in history_pairs():
        msgs.append({"role": "user", "content": u})
        msgs.append({"role": "assistant", "content": a})
    msgs.append({"role": "user", "content": text})

    body = json.dumps({"messages": msgs, "max_tokens": BRAIN_MAX_TOKENS,
                       "temperature": 0.7, "stream": bool(on_sentence)}).encode()
    req = urllib.request.Request(f"{BRAIN}/v1/chat/completions", body,
                                 {"Content-Type": "application/json"})
    try:
        if not on_sentence:
            d = json.loads(urllib.request.urlopen(req, timeout=60).read())
            return (d["choices"][0]["message"]["content"].strip().replace("\n", " ") or None)

        full, buf = [], ""
        with urllib.request.urlopen(req, timeout=90) as r:
            for raw in r:
                line = raw.decode("utf-8", "replace").strip()
                if not line.startswith("data:"):
                    continue
                payload = line[5:].strip()
                if payload == "[DONE]":
                    break
                try:
                    tok = json.loads(payload)["choices"][0].get("delta", {}).get("content", "")
                except Exception:
                    continue
                if not tok:
                    continue
                buf += tok
                # Emit every complete sentence, keeping the trailing fragment for the next token.
                parts = _SENT_END.split(buf)
                while len(parts) > 1:
                    sent = parts.pop(0).strip()
                    if sent:
                        full.append(sent)
                        on_sentence(sent)
                    buf = _SENT_END.split(buf, 1)[1] if _SENT_END.search(buf) else ""
                    parts = _SENT_END.split(buf)
        tail = buf.strip()
        if tail:
            full.append(tail)
            on_sentence(tail)
        return " ".join(full) or None
    except Exception as e:
        log(event="brain_failed", error=str(e)[:120])
        return None


# Openers that make a sentence a question about the room rather than an instruction to it.
QUESTION_RX = _r(r"^(what|whats|what's|how|hows|how's|is|are|was|were|do|does|did|why|when|who|where)\b")


# "That's all" — close the conversation without the wake word being needed to end it.
#
# Distinct from silence, which also closes the window: this is the user *saying* they are done, and
# it should take effect instantly rather than after seven seconds of the microphone staying open.
# It also clears the history, because the next thing said is a new conversation and resolving "and
# tomorrow?" against the last one would be worse than having no memory at all.
#
# Deliberately not "stop" or "quiet" on their own — both are things a person says mid-sentence.
DISMISS_RX = _r(r"^(bye|goodbye|bye bye|thanks,? ?(that'?s all)?|thank you|that'?s all|"
                r"you may go|you can go|go away|nothing else|that'?ll be all|"
                r"(ok(ay)?,? )?(we'?re )?done)\b[.!]?$")

DISMISS_ACKS = [a.strip() for a in os.environ.get(
    "ORBIT_DISMISS_ACKS", "Okay|Sure|Right you are|See you").split("|") if a.strip()]


def decide(text):
    """Choose the tier, act, and say something. Returns `(intent, result, to_say, ask_async)`.

    A function rather than a block inside the capture loop so it can be tested without a microphone;
    see `/opt/orbit-voice/test_decide.py`. Two separate edits to this logic silently failed to apply
    while it lived inline, and both shipped.

    Cheapest first, and the ordering is the design:

      * a **question about the room** is answered, never acted on — "are the lights on" matched the
        command rule `\b(light|lights)\b.*\bon\b` and switched the light on
      * a **command** wins outright
      * the **clock and the room** answer in milliseconds, and a language model is bad at both
      * the **sky** needs the internet and must never be guessed at by a 3B
      * anything left is a real question, worth a couple of seconds and a filler first
    """
    if not text:
        return None, None, None, False
    if is_hotword_leak(text):
        # Silent, not "Sorry?": the user said nothing, so there is nothing to apologise for.
        log(event="dropped_hotword_leak", text=text[:90])
        return None, None, None, False

    # A pending proposal owns the next thing said, so "yes" means yes to it and not to the model.
    answered = take_pending(text)
    if answered:
        blink("ok")
        return "confirmed", None, answered, False

    if DISMISS_RX.match(text.strip().lower()):
        blink("ok")
        return "dismissed", "stood down", random.choice(DISMISS_ACKS), False

    # Deliberately a short list of *openers* rather than "contains a question mark": "can you turn on
    # the light" and "could you shut the fan off" are requests wearing a question's clothes, and
    # `can`/`could`/`please` are absent from it for exactly that reason.
    if QUESTION_RX.match(text.strip()):
        answer = facts(text) or weather(text)
        if answer:
            blink("ok")
            return None, None, answer, False

    intent, result = act_on(text)
    if intent:
        blink("ok")
        return intent, result, say_for(intent, text), False

    answer = facts(text) or weather(text)
    if answer:
        blink("ok")
        return None, None, answer, False

    # A room request the patterns did not recognise. Ask the classifier, not the chat model: it is
    # constrained to a fixed enum, it answers in about a second, and it cannot produce prose to lie
    # with. If it declines, the question falls through to conversation as normal.
    if BRAIN_ON and ROOMISH.search(text.lower()):
        name = classify_action(text)
        if name:
            blink("ok")
            return None, None, propose(name), False

    blink("huh")
    if BRAIN_ON:
        # **No filler here.** Saying "Let me think" before every single question was the loudest
        # thing about the assistant — reported as hearing it "for almost every query of mine". With
        # sentence streaming the first sentence usually arrives in 1.6-2.4 s, and the wake
        # acknowledgement has already told the user they were heard, so an extra stock phrase in
        # between is noise that makes the wait feel longer rather than shorter.
        #
        # The thread speaks one only if the model is genuinely slow. See FILLER_AFTER.
        return None, None, None, True
    return None, None, "Sorry?", False


# ── feedback, without a speaker ──────────────────────────────────────────────
#
# The hub has no sound device by design, so the only channel back is the strip — which is also the
# bias light. Hence "subtle": a brief brightness dip rather than a colour, and the previous value
# restored exactly. Nobody watching a film should have to notice this.
#
# Deliberately fire-and-forget on a thread: acknowledging a command must never delay carrying it out,
# and a strip that has gone offline must not turn a working command into a failed one.
FEEDBACK = os.environ.get("ORBIT_FEEDBACK", "1") != "0"

def flash():
    """The "I heard you" — fired on the wake word, before a single word is transcribed.

    This is the highest-value 150 ms in the whole pipeline. Measured end-to-end cost of a command is
    2-5 s, and a person who gets **no signal at all** in that gap says it again, which restarts the
    capture and produces the 8-second recordings the log was full of. Acknowledging instantly does not
    make anything faster; it removes the reason to repeat, which does.

    Brightness **up**, not down. The first version dipped to 35% for 180 ms — asked for as "subtle",
    and too subtle to notice on an already-lit strip, which is the report that prompted this.

    **It does nothing at all when the strip is off, and that is the important part.** The version
    before this one pulsed the strip on, set brightness 40, and switched it off again — which wrote a
    *persistent* brightness of 40 over whatever the user had, and left it off. Reported as "the lights
    dipped, but didn't come back", and the strip was found at exactly `brightness: 40, on: False`.
    Two mistakes in four lines: an acknowledgement that changes stored state, and a failure path that
    leaves the room darker than it found it.

    `strip_state()` returns `(None, None)` when it cannot read the node, so an unreachable strip lands
    here too — and silence from a device that is not answering is the only honest response.
    """
    if not FEEDBACK:
        return
    def run():
        try:
            on, bri = strip_state()
            if not on or bri is None:
                return
            strip_bright(255)
            time.sleep(0.14)
            strip_bright(bri)
        except Exception as e:
            log(event="flash_failed", error=str(e)[:80])
    threading.Thread(target=run, daemon=True).start()

def blink(kind):
    """The confirmation *after* the command, as distinct from [flash]'s "I heard you" before it.

    A dip rather than a flash, deliberately: the two have to be told apart at a glance, and by this
    point the user already knows they were heard. `ok` dips once; anything else dips twice, so "heard
    but not understood" reads as a question rather than a confirmation.

    Returns silently when the strip is off or unreachable, and that guard is load-bearing — the
    version of `flash` that ignored the same condition wrote a persistent brightness of 40 over the
    user's setting and left the room dark.
    """
    if not FEEDBACK:
        return
    def run():
        try:
            on, bri = strip_state()
            if not on or bri is None:
                return                      # nothing to dip, and turning it on would be worse
            if kind == "ok":
                strip_bright(max(5, int(bri * 0.35))); time.sleep(0.18); strip_bright(bri)
            else:
                for _ in range(2):
                    strip_bright(max(5, int(bri * 0.35))); time.sleep(0.12)
                    strip_bright(bri); time.sleep(0.12)
        except Exception as e:
            log(event="feedback_failed", error=str(e)[:80])
    threading.Thread(target=run, daemon=True).start()

# ── what to say back ─────────────────────────────────────────────────────────
#
# Short by design. A confirmation that takes longer to speak than the action took to happen is worse
# than silence, and this is a room light, not a conversation.
# Deliberately a sound rather than a word. It is said several times an hour, it carries no
# information beyond "go on", and anything longer is something to sit through before speaking.
# Varied, because the same syllable several times an hour stops sounding like a person and starts
# sounding like a beep with extra steps.
#
# "Mm?" is absent on purpose: piper's phonemiser spells it out as "em em". Anything added here should
# be a real word for that reason — the synthesiser will letter-by-letter an interjection it does not
# recognise, and it sounds exactly as odd as it reads.
WAKE_ACKS = [a.strip() for a in os.environ.get(
    "ORBIT_WAKE_ACKS", "Yes?|Hanji?|Hey?|Yeah?|Haan?").split("|") if a.strip()]


def wake_ack():
    return random.choice(WAKE_ACKS)

SPEECH = {
    "main light on": "Light on",      "main light off": "Light off",
    "night light on": "Night light on", "night light off": "Night light off",
    "fan on": "Fan on",               "fan off": "Fan off",
    "fan speed": "Fan speed set",
    "strip on": "Strip on",           "strip off": "Strip off",
    "brighter": "Brighter",           "dimmer": "Dimmer",
    "wake laptop": "Waking the laptop",
    "everything off": "Goodnight",
}

def say_for(intent, text):
    """The line a listener should speak, or None for silence."""
    if intent:
        return SPEECH.get(intent, intent)
    if text:
        return "Sorry?"
    return None

# ── the stream ──────────────────────────────────────────────────────────────
def mic(on):
    q = f"http://{NODE}/api/mic?on={1 if on else 0}"
    if on:
        q += f"&host={HUB}&port={UDP_PORT}"
        if MIC_GAIN: q += f"&gain={MIC_GAIN}"
    return http_get(q, timeout=20)

def run():
    from openwakeword.model import Model
    from faster_whisper import WhisperModel

    # This openwakeword build takes explicit ONNX paths, not model names — `wakeword_model_paths`,
    # matching how tools/orbit-wake.py on the laptop drives the same library. Passing a bare name
    # gets silently forwarded to AudioFeatures and fails there with a confusing error.
    import openwakeword
    root = os.path.join(os.path.dirname(openwakeword.__file__), "resources", "models")
    wake_path = os.environ.get("ORBIT_WAKE_PATH") or os.path.join(root, f"{WAKE}_v0.1.onnx")
    if not os.path.exists(wake_path):
        raise SystemExit(f"wake model not found: {wake_path}")
    oww = Model(wakeword_model_paths=[wake_path], vad_threshold=0.5)
    log(event="wake_model", path=wake_path)
    whisper = WhisperModel("small", device="cpu", compute_type="int8", cpu_threads=5)
    state["model_ready"] = True
    log(event="ready", wake=WAKE, threshold=THRESHOLD, act=ACT, source=SOURCE)

    import subprocess, shlex
    sock = None
    proc = None
    if SOURCE == "c3":
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 21)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind(("0.0.0.0", UDP_PORT))
        sock.settimeout(5.0)

    def start_local():
        """arecord piped through the filter chain, arriving as 16 kHz mono s16le.

        One long-lived pipeline rather than a capture per utterance: the first arecord after an idle
        period carries a settling transient that reads as a loud burst and is not sound, and a
        permanently open stream pays that once instead of every time.
        """
        cmd = (f"arecord -D {ALSA_DEV} -f S16_LE -r 48000 -c 2 -t raw 2>/dev/null | "
               f"ffmpeg -loglevel error -f s16le -ar 48000 -ac 2 -i - "
               f"-af {shlex.quote(FILTER)} -f s16le -ar 16000 -ac 1 - 2>/dev/null")
        return subprocess.Popen(["bash", "-c", cmd], stdout=subprocess.PIPE, bufsize=0)

    pending = np.zeros(0, dtype=np.int16)
    capturing, utter, quiet_since, last_start = False, [], None, 0.0
    # Follow-up window, and the echo guard that keeps it shut while the room is being spoken to.
    followup_until, deaf_until = 0.0, 0.0
    # Consecutive loud frames seen in the follow-up window, and the few frames before
    # them — without the latter the capture would start after the first syllable.
    warm = 0
    recent = collections.deque(maxlen=FOLLOWUP_FRAMES + 2)
    heard_speech = False

    while True:
        if SOURCE == "local":
            if proc is None or proc.poll() is not None:
                proc = start_local()
                state["stream_ok"] = True
                log(event="local_mic_started", dev=ALSA_DEV)
                time.sleep(2)          # let the transient pass
            raw = proc.stdout.read(CHUNK * 2)
            if not raw:
                log(event="local_mic_ended"); state["stream_ok"] = False; proc = None; continue
            state["datagrams"] += 1
            pending = np.concatenate([pending, np.frombuffer(raw, dtype="<i2")])
        else:
            if not state["stream_ok"]:
                r = mic(True)
                state["stream_ok"] = '"streaming":true' in r
                log(event="stream_start", reply=r[:90])
                if not state["stream_ok"]:
                    time.sleep(10); continue
            try:
                data, _ = sock.recvfrom(4096)
            except socket.timeout:
                log(event="stream_stalled"); state["stream_ok"] = False; continue
            if len(data) < 6:
                continue
            state["datagrams"] += 1
            pending = np.concatenate([pending, np.frombuffer(data[4:], dtype="<i2")])

        while len(pending) >= CHUNK:
            frame, pending = pending[:CHUNK], pending[CHUNK:]

            # Deaf while the room is being spoken to — but **only deaf, never cancelling**.
            #
            # The first version aborted any capture in progress, which broke the ordinary case
            # completely: the wake word opens a capture, "Yeah?" plays a second later, and the
            # capture carrying the user's command was thrown away. Wake word heard, then nothing.
            #
            # Dropping the frames is the whole job. Our own voice never reaches the buffer, the
            # user's words on either side of it do, and the clock the end-of-speech test uses does
            # not advance while we are talking — so a long reply cannot age out the capture either.
            if speaking_now():
                if capturing and quiet_since:
                    # Do not let our own playback count as the user's silence.
                    quiet_since = time.time()
                # Hold the follow-up window open while we talk, so it gives FOLLOWUP seconds of
                # *the user's* time rather than seconds spent listening to ourselves. This replaces
                # a fixed "+12 s if the model was asked", which was a guess at how long a reply
                # takes and turned every brain answer into a 19-second window.
                if followup_until:
                    followup_until = time.time() + FOLLOWUP
                    _dbg["followup_until"] = followup_until
                continue

            # Follow-up: treat speech as a continuation, no wake word needed.
            #
            # `deaf_until` is the echo guard; `followup_until` is the window itself. Checked before
            # the detector so a follow-up costs nothing extra when nobody is speaking.
            if not capturing and followup_until and time.time() < followup_until:
                rms0 = float(np.sqrt(np.mean(frame.astype(np.float64) ** 2)))
                # Sustained speech, not one loud frame. A single 80 ms spike over the threshold is a
                # door, a keyboard or a chair — and opening a capture on one meant noise started an
                # 8 s recording, a transcription and a model call, during which nothing else was
                # heard. Three frames is 240 ms: far too short to miss a word, far too long for a
                # click.
                warm = warm + 1 if rms0 >= state.get("speech_thr", SPEECH_RMS) else 0
                if warm >= FOLLOWUP_FRAMES:
                    log(event="followup")
                    capturing, utter, quiet_since = True, list(recent), None
                    heard_speech, followup_until, warm = True, 0.0, 0
                    continue
                recent.append(frame)
            elif not capturing and followup_until and time.time() >= followup_until:
                log(event="followup_closed")
                followup_until = 0.0

            # **The detector runs on every frame, including while capturing.**
            #
            # It used to sit below `if capturing: ... continue`, so it was unreachable for the whole
            # of a capture — and a capture can run to the 8 s ceiling. Add the model call and the
            # spoken reply and the follow-up window, and one mishearing could leave the wake word
            # ignored for the better part of half a minute. Reported as: "it doesn't hear the wake
            # command or any command at all, till some delay."
            #
            # Saying the wake word is the one thing that must always work. It now cancels whatever is
            # in progress and starts clean, which is what a person means by saying it again.
            scores = oww.predict(frame)
            top = max(scores.values()) if scores else 0.0
            state["peak_score"] = max(state.get("peak_score", 0.0), round(float(top), 3))
            frame_rms = round(float(np.sqrt(np.mean(frame.astype(np.float64) ** 2))), 1)
            if not capturing:
                NOISE.append(frame_rms)
            state["peak_rms"] = max(state.get("peak_rms", 0.0), frame_rms)
            state["floor_rms"] = min(state.get("floor_rms", 1e9), frame_rms)
            now_t = time.time()
            if now_t - state.get("_last_report", 0) > 5:
                state["_last_report"] = now_t
                state["recent_peak"] = state.get("peak_score", 0.0)
                state["recent_rms"] = state.get("peak_rms", 0.0)
                state["speech_thr"] = round(speech_floor(), 1)
                state["noise_floor"] = (round(float(np.percentile(NOISE, 20)), 1)
                                        if len(NOISE) >= 60 else None)
                # How much the level *moves*, not how loud it is.
                #
                # This exists because a silently misrouted capture looked perfectly healthy for
                # hours. The codec Input Source had flipped to a dead pin, which still fed a steady
                # rms 400 of self-noise, so `recent_rms` was reassuring the whole time the detector
                # was scoring 0.000 on every single frame. Loudness proved nothing; movement does.
                #
                # The window is deliberately long. Over five seconds an empty room is almost as flat
                # as a dead input (both about 2x here), so a short window cannot tell "quiet" from
                # "deaf" and a verdict drawn from one is just an alarm that cries wolf. Over ten
                # minutes any occupied room has had someone speak, a door, a chair — a live input
                # separates clearly, and a dead one still cannot rise above its own hiss.
                floor = state.get("floor_rms", 0.0)
                state["recent_rms_var"] = round(state.get("peak_rms", 0.0) / max(floor, 0.01), 1)
                state["_win_peak"] = max(state.get("_win_peak", 0.0), state.get("peak_rms", 0.0))
                state["_win_floor"] = min(state.get("_win_floor", 1e9), floor)
                if now_t - state.get("_win_start", 0) > 600:
                    state["_win_start"] = now_t
                    state["mic_var_10m"] = round(
                        state["_win_peak"] / max(state["_win_floor"], 0.01), 1)
                    state["mic_live"] = state["mic_var_10m"] >= 4.0
                    state["_win_peak"], state["_win_floor"] = 0.0, 1e9
                state["peak_score"] = 0.0
                state["peak_rms"] = 0.0
                state["floor_rms"] = 1e9

            if top >= THRESHOLD:
                state["detections"] += 1
                flash()
                log(event="wake", score=round(float(top), 3), say=wake_ack(),
                    interrupted=bool(capturing))
                capturing, utter, quiet_since = True, [], None
                heard_speech, followup_until = False, 0.0
                _dbg["followup_until"] = 0.0
                oww.reset()
                continue

            if capturing:
                utter.append(frame)
                # Simple energy gate for end-of-speech. VAD inside Whisper does the careful work; this
                # only has to decide when to stop listening.
                rms = float(np.sqrt(np.mean(frame.astype(np.float64) ** 2)))
                if rms >= state.get("speech_thr", SPEECH_RMS):
                    heard_speech = True
                    quiet_since = None
                elif heard_speech:
                    # Only count silence once something has actually been said. Otherwise the gap
                    # while the speaker draws breath after the wake word ends the capture.
                    quiet_since = quiet_since or time.time()
                dur = sum(len(f) for f in utter) / SR
                done = dur >= MAX_UTTER or (
                    dur >= MIN_UTTER and quiet_since and time.time() - quiet_since >= SILENCE_END)
                if done:
                    capturing = False
                    pcm = np.concatenate(utter).astype(np.float32) / 32768.0
                    t0 = time.time()
                    segs, info = whisper.transcribe(
                        pcm, language="en", vad_filter=True,
                        # 3 rather than 1: the CPU has the headroom (RTF ~0.4 at beam 1) and a wider
                        # beam is exactly what rescues a phrase the acoustics made ambiguous.
                        beam_size=3,
                        hotwords=HOTWORDS,
                        condition_on_previous_text=False,
                        # Whisper invents speech in silence — "Hello." led several real transcripts
                        # here. This drops segments whose audio is silent for longer than the
                        # threshold, which is the supported cure rather than a regex blocklist of
                        # whatever it happened to hallucinate last.
                        hallucination_silence_threshold=1.0,
                    )
                    # Consume the generator once: the confidence numbers are on the segments, and
                    # they are the only signal that distinguishes "the user said this" from "the
                    # decoder produced this from noise". Thrown away until now, which is why every
                    # mishearing reached the intent matcher with exactly the authority of a clear
                    # sentence. Logged now, gated on once there is enough real data to pick a
                    # threshold from rather than guess one.
                    segs = list(segs)
                    text = " ".join(s.text.strip() for s in segs).strip()
                    conf = round(min((g.avg_logprob for g in segs), default=0.0), 2)
                    nospeech = round(max((g.no_speech_prob for g in segs), default=0.0), 2)
                    el = time.time() - t0
                    keep_utterance(pcm, text)
                    intent, result, to_say, ask_async = decide(text)
                    if intent:
                        state["acted"] += 1
                    state["last"] = {"text": text, "intent": intent}
                    log(event="utterance", text=text, secs=round(dur, 2),
                        transcribe=round(el, 2), intent=intent, result=result,
                        peak=int(np.abs(pcm * 32768).max()), spoke=heard_speech,
                        conf=conf, nospeech=nospeech, say=to_say)
                    if ask_async:
                        def _think(q=text):
                            st = _relay_states()
                            room = None
                            if st:
                                m, n, f, sp = st
                                room = ("main light " + ("on" if m else "off")
                                        + ", night light " + ("on" if n else "off")
                                        + ", fan " + (f"on at speed {sp}" if f else "off"))
                            # One event per sentence: the laptop speaks them in order and starts on
                            # the first while the rest is still being generated.
                            n, t0 = [0], time.time()
                            filler_timer = [None]

                            def _emit(sent):
                                # First sentence beat the filler — cancel it rather than talk over
                                # the answer with a stock phrase.
                                if n[0] == 0 and filler_timer[0]:
                                    filler_timer[0].cancel()
                                # No tag hunting any more — the chat model has no action
                                # vocabulary. This only refuses a sentence that claims to have
                                # changed something, which it has no way of doing.
                                did = None
                                if CLAIMS_ACTION.search(sent):
                                    log(event="refused_false_claim", said=sent[:90])
                                    sent = ""
                                n[0] += 1
                                if sent:
                                    log(event="answer", part=n[0], say=sent, acted=did)

                            def _filler():
                                if n[0] == 0:
                                    log(event="thinking", say=random.choice(FILLERS))

                            filler_timer[0] = threading.Timer(FILLER_AFTER, _filler)
                            filler_timer[0].daemon = True
                            filler_timer[0].start()
                            a = ask_brain(q, room, on_sentence=_emit)
                            filler_timer[0].cancel()
                            if a:
                                history_add(q, a)
                            elif n[0] == 0:
                                log(event="answer", say="I'm not sure.")
                        threading.Thread(target=_think, daemon=True).start()

                    # Hold the window open for a follow-up, once the reply has stopped playing.
                    # The window runs from now; `speaking_now()` holds the microphone shut for as
                    # long as the laptop is actually talking, however long that turns out to be.
                    if intent == "dismissed":
                        # Straight back to needing the wake word, and the conversation is forgotten.
                        followup_until = 0.0
                        _dbg["followup_until"] = 0.0
                        HISTORY.clear()
                    elif to_say or ask_async:
                        followup_until = time.time() + FOLLOWUP
                        _dbg["followup_until"] = followup_until
                    utter, quiet_since, heard_speech = [], None, False
                    oww.reset()
                continue

            tap.append(frame)

class H(http.server.BaseHTTPRequestHandler):
    def _s(self, code, obj):
        b = json.dumps(obj, indent=1).encode()
        self.send_response(code); self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
    def do_GET(self):
        p = urllib.parse.urlparse(self.path).path
        if p == "/health":
            # Read-only view of the echo guard. Worth exposing: "it ignored me" and "it was deaf
            # because the laptop was talking" look identical from the room and need different fixes.
            return self._s(200, dict(state, speaking=speaking_now(),
                                     followup_open=bool(_dbg.get("followup_until", 0) > time.time())))
        if p == "/recent":
            since = 0
            try: since = int(urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query).get("since", ["0"])[0])
            except ValueError: pass
            out = [e for e in events if e.get("id", 0) > since]
            return self._s(200, {"last_id": _seq[0], "events": out[-25:]})
        if p == "/tap":
            # Write what the detector last heard, so it can be listened to or transcribed.
            import wave as _w
            frames = list(tap)
            if not frames: return self._s(503, {"error": "nothing buffered yet"})
            pcm = np.concatenate(frames).astype(np.int16)
            with _w.open("/tmp/wake_tap.wav", "wb") as f:
                f.setnchannels(1); f.setsampwidth(2); f.setframerate(16000)
                f.writeframes(pcm.tobytes())
            return self._s(200, {"ok": True, "file": "/tmp/wake_tap.wav",
                                 "secs": round(len(pcm)/16000, 2),
                                 "peak": int(np.abs(pcm).max()),
                                 "rms": round(float(np.sqrt(np.mean(pcm.astype(np.float64)**2))), 1)})
        if p == "/speaking":
            # The laptop bracketing its own playback. `on=1` holds the mic shut; `on=0` releases it
            # after SPEAK_TAIL so the tail of the room does not become the next command.
            q = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            on = (q.get("on") or ["0"])[0] not in ("0", "false", "")
            # A generous ceiling while speaking: renewed by the next call, expires if the laptop dies.
            _speaking_until[0] = time.time() + (60.0 if on else SPEAK_TAIL)
            return self._s(200, {"ok": True, "speaking": on})
        if p == "/say":
            # Make the room speak, from anything that can reach this port.
            #
            # Added for Phase 2 so streaming TTS could be tested without saying a wake word, and kept
            # because it is the seam every later tier needs: a weather answer, an LLM reply and a
            # timer going off are all "something happened, say this", and none of them want to know
            # which machine owns the speaker.
            #
            # No authentication, matching this port's existing posture — `/health` and `/recent`
            # already answer anyone on the LAN. The consequence is worth stating plainly: anyone on
            # this network can make the laptop talk. That is a nuisance rather than a foothold, and
            # it is the same trade already made for the ESP, which has no auth of any kind.
            q = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            text = (q.get("text") or [""])[0].strip()
            if not text:
                return self._s(400, {"error": "say what? /say?text=hello"})
            log(event="said", say=text[:300])
            return self._s(200, {"ok": True, "say": text[:300]})
        return self._s(404, {"try": ["/health", "/recent", "/say?text=", "/tap"]})
    def log_message(self, *a): pass

if __name__ == "__main__":
    threading.Thread(target=lambda: http.server.ThreadingHTTPServer(("0.0.0.0", HTTP_PORT), H).serve_forever(),
                     daemon=True).start()
    try:
        run()
    finally:
        if SOURCE == "c3":
            mic(False)
