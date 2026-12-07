"""Exercise the whole tier decision — the thing that could only be tested by talking before.

Run:  ORBIT_ACT=0 ORBIT_FEEDBACK=0 ./venv/bin/python test_decide.py
ORBIT_ACT=0 matters: without it a failing test switches the room's lights.
"""
import importlib.util, sys

spec = importlib.util.spec_from_file_location("wk", sys.argv[1] if len(sys.argv) > 1
                                              else "/opt/orbit-voice/wake.py")
m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
bad = 0


def check(label, text, want_intent, want_in, want_async):
    global bad
    intent, _, say, asked = m.decide(text)
    ok = (intent == want_intent) and (asked == want_async)
    if ok and want_in is not None:
        ok = say is not None and want_in in say
    bad += not ok
    print("  %s %-8s %-38s -> %-16r say=%-32r brain=%s"
          % ("ok  " if ok else "FAIL", label, text[:38], intent, (say or "")[:30], asked))


# commands act
check("cmd", "turn on the light", "main light on", "Light on", False)
check("cmd", "Goodnight. Please turn off the night light.", "night light off", "Night light", False)
check("cmd", "turn everything off", "everything off", "Goodnight", False)
check("cmd", "can you turn on the light", "main light on", "Light on", False)
check("cmd", "could you turn off the fan", "fan off", "Fan off", False)

# a bare goodnight must NOT darken the room
check("safe", "goodnight", None, None, True)
check("safe", "good night", None, None, True)
check("safe", "goodnight orbit", "everything off", "Goodnight", False)

# questions answer, never act
check("ask", "what time is it", None, "It's", False)
check("ask", "whats the time", None, "It's", False)
check("ask", "what day is it", None, "It's", False)
check("ask", "are the lights on", None, None, False)   # needs the ESP; content not asserted
check("ask", "is the fan on", None, None, False)
check("ask", "whats on", None, None, False)
check("ask", "what is the weather", None, "degrees", False)

# open questions reach the brain, and say nothing up front
check("brain", "why is the sky blue", None, None, True)
check("brain", "tell me a joke", None, None, True)

# dismissals stand it down
for t in ("bye", "thanks", "you may go", "that's all", "okay done", "goodbye"):
    check("bye", t, "dismissed", None, False)
# ...but not when they lead a real request
check("bye", "stop the fan", "fan off", "Fan off", False)
check("cmd", "kill the night light", "night light off", None, False)
check("cmd", "shut the light", "main light off", None, False)

check("empty", "", None, None, False)

print()
print("  %d checks, %d failures" % (24, bad))
sys.exit(1 if bad else 0)
