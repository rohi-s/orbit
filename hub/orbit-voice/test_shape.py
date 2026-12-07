#!/usr/bin/env python
"""A mishearing must not reach a relay, and a real command must still get through.

Both halves matter equally and they pull against each other, which is why they are tested together.
A gate that refuses everything passes the second half of this file trivially and makes the room
useless; a gate that allows everything passes the first half and switches the lights on because
Whisper heard "bias" in a sentence about a bus.

The mishearings below are not invented. They are real transcripts from this microphone, kept because
the trigger words in them sit *closer together* than in some of the genuine commands -- which is what
ruled out fixing this with a distance limit.
"""
import importlib.util
import os
import sys

os.environ["ORBIT_ACT"] = "0"          # never touch hardware from a test

spec = importlib.util.spec_from_file_location("w", "/opt/orbit-voice/wake.py")
w = importlib.util.module_from_spec(spec)
spec.loader.exec_module(w)

MUST_MATCH = [
    ("turn on the light", "main light on"),
    ("can you turn on the main light?", "main light on"),
    ("turn off the night light", "night light off"),
    ("please turn on the night light", "night light on"),
    ("could you please turn on the night light", "night light on"),
    ("switch off the fan", "fan off"),
    ("turn the fan on", "fan on"),
    ("set the fan to speed 3", "fan speed"),
    ("turn on the strip", "strip on"),
    ("turn off the ambient", "strip off"),
    ("wake the laptop", "wake laptop"),
    ("turn everything off", "everything off"),
    ("orbit, turn off the fan", "fan off"),
    # Bare forms: no verb at all, allowed through only because they are short.
    ("lights off", "main light off"),
    ("night light on", "night light on"),
    ("stop the fan", "fan off"),
    ("can you turn off the nightlight please?", "night light off"),
]

MUST_REFUSE = [
    "in its empty bias running off the main light",
    "on the way to work I saw a bias in the shop window and it was off",
    "I turned on the radio and later the strip was mentioned by someone off hand",
    "the fan in the office was running off a different supply than the light",
    # Whisper's stock inventions in silence. None of these should ever move anything.
    "Don't forget to like, comment, subscribe and share!",
    "Thank you for watching, and I will see you in the next video where we turn off the lights",
]

fails = 0
for text, expected in MUST_MATCH:
    got, _ = w.act_on(text)
    if got != expected:
        print(f"  FAIL  {text!r} -> {got!r}, expected {expected!r}")
        fails += 1

for text in MUST_REFUSE:
    got, _ = w.act_on(text)
    if got is not None:
        print(f"  FAIL  mishearing reached a relay: {text!r} -> {got!r}")
        fails += 1

total = len(MUST_MATCH) + len(MUST_REFUSE)
print(f"test_shape.py       {total} checks, {fails} failures")
sys.exit(1 if fails else 0)
