"""The propose-and-confirm flow. Nothing touches a relay without a spoken yes."""
import importlib.util, sys
spec = importlib.util.spec_from_file_location("wk", sys.argv[1] if len(sys.argv) > 1
                                              else "/opt/orbit-voice/wake.py")
m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
bad = 0
def show(label, got, want):
    global bad
    ok = got == want; bad += not ok
    print("  %s %-34s -> %r" % ("ok  " if ok else "FAIL", label, got))

m.PENDING["action"] = None
show("propose phrases it as a question", m.propose("fan off"), "Shall I turn the fan off?")
show("held, not performed",              m.PENDING["action"], "fan off")
show("yes performs it",                  m.take_pending("yes"), "That would turn the fan off.")
show("cleared after",                    m.PENDING["action"], None)

m.propose("everything off")
show("no cancels",                       m.take_pending("no"), "Alright, leaving it.")
show("cleared after",                    m.PENDING["action"], None)

m.propose("fan off")
show("unrelated drops it",               m.take_pending("what time is it"), None)
show("cannot fire later",                m.PENDING["action"], None)

show("bare yes with nothing pending",    m.take_pending("yes"), None)

# every action the classifier may emit must be performable
missing = [a for a in m.CLASSIFY_ACTIONS if a not in m.ACTIONS]
show("every enum value is wired",        missing, [])
show("fan speed excluded (needs a match)", "fan speed" in m.CLASSIFY_ACTIONS, False)

print("\n  %d failures" % bad)
sys.exit(1 if bad else 0)
