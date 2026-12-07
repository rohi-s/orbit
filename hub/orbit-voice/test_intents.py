import os, sys
os.environ["ORBIT_ACT"] = "0"          # match only, touch nothing
sys.path.insert(0, "/opt/orbit-voice")
import importlib.util
spec = importlib.util.spec_from_file_location("wake", "/opt/orbit-voice/wake.py")
w = importlib.util.module_from_spec(spec)
spec.loader.exec_module(w)

CASES = [
    # (what was said, what should happen)
    ("turn on the light",            "main light on"),
    ("turn off the lights",          "main light off"),
    ("switch on the room light",     "main light on"),
    ("lights off",                   "main light off"),
    ("turn on the night light",      "night light on"),
    ("night light off",              "night light off"),
    ("turn on the fan",              "fan on"),
    ("turn off the fan",             "fan off"),
    ("fan speed 3",                  "fan speed"),
    ("set the fan to speed 2",       "fan speed"),
    # These must NOT act.
    ("what time is it",              None),
    ("",                             None),
    ("the light is nice today",      None),
    ("turn on the air conditioner",  None),   # AC is deliberately unreachable
    ("kiitos",                       None),   # a whisper hallucination
    ("pa va ver que a mo secta",     None),
]
ok = bad = 0
for said, expect in CASES:
    intent, _ = w.act_on(said)
    good = (intent == expect)
    ok, bad = ok + good, bad + (not good)
    print(f"  {'ok  ' if good else 'FAIL'} {said!r:34} -> {intent!r}" + ("" if good else f"   expected {expect!r}"))
print(f"\n  {ok} correct, {bad} wrong")
