#!/usr/bin/env python
"""How a person actually says yes and no to a proposal.

This file exists because `test_confirm.py` tested the bare words "yes" and "no" and nothing else, so
it encoded the same assumption the code did: that a reply to "Shall I turn the main light on?" would
be one word. It never is. Observed on 2026-09-26, three times inside two minutes:

    proposed   main light on      ->  "Shall I turn the main light on?"
    "Yes, please"                 ->  no match; the proposal was dropped
    answer                        ->  "I have no control here, sir."

An unmatched reply means "they moved on", so the pending action was discarded and the sentence fell
past every tier to the language model -- which said, accurately, that it cannot control anything.
The user reported it as the assistant losing control of the room. It was the politest possible yes.

The NEITHER list matters as much as the other two: a confirmation matcher that is too greedy will
swallow the next real command.
"""
import importlib.util
import os
import sys

os.environ["ORBIT_ACT"] = "0"
spec = importlib.util.spec_from_file_location("w", "/opt/orbit-voice/wake.py")
w = importlib.util.module_from_spec(spec)
spec.loader.exec_module(w)

YES = [
    "yes", "Yes, please", "yes please", "yes, do it please", "yeah", "yeah go ahead",
    "yep", "ok", "okay do it", "ok do it then", "sure", "go ahead", "do it", "please",
    "alright", "haan", "hanji", "ji", "theek hai",
]
NO = [
    "no", "no thanks", "no, leave it", "nope", "nah", "don't", "dont", "leave it",
    "never mind", "nevermind", "cancel", "stop", "not now", "nahi", "forget it",
]
# Must match neither: these are new instructions or questions, not answers to one.
NEITHER = [
    "turn on the fan", "what time is it", "main light", "yes but not the fan",
    "please turn off the light", "i said no to the fan", "okay so what about dinner",
]

fails = 0
for t in YES:
    if not w.YES_RX.match(t.strip().lower()):
        print(f"  FAIL  yes not recognised: {t!r}")
        fails += 1
for t in NO:
    if not w.NO_RX.match(t.strip().lower()):
        print(f"  FAIL  no not recognised: {t!r}")
        fails += 1
for t in NEITHER:
    tl = t.strip().lower()
    if w.YES_RX.match(tl):
        print(f"  FAIL  treated as yes: {t!r}")
        fails += 1
    if w.NO_RX.match(tl):
        print(f"  FAIL  treated as no: {t!r}")
        fails += 1

# And end to end, because the regex being right is not the same as the proposal being taken.
w.PENDING["action"], w.PENDING["at"] = "main light on", w.time.time()
got = w.take_pending("Yes, please")
if got is None:
    print("  FAIL  take_pending('Yes, please') returned None — the proposal was dropped")
    fails += 1
if w.PENDING["action"] is not None:
    print("  FAIL  the proposal was left pending after being answered")
    fails += 1

total = len(YES) + len(NO) + len(NEITHER) * 2 + 2
print(f"test_yes.py          {total} checks, {fails} failures")
sys.exit(1 if fails else 0)
