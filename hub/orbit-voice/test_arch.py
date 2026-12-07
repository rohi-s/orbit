"""The two-tier split: control is deterministic, conversation cannot claim to control."""
import importlib.util
spec = importlib.util.spec_from_file_location("wk", "/tmp/wake_new.py")
m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
bad = 0

print("  --- exact phrasings stay instant, no model involved ---")
for t, want in [("turn on the light","main light on"), ("stop the fan","fan off"),
                ("turn everything off","everything off")]:
    got,_ = m.act_on(t); ok = got==want; bad += not ok
    print("  %s %-28s -> %r" % ("ok  " if ok else "FAIL", t, got))

print("  --- roomish misses go to the constrained classifier ---")
# "switch the night light on" is deliberately absent: it matches the regex tier and acts outright,
# which is the faster and more certain path. Only wordings the patterns miss should reach here.
for t, want_action in [("it is too dark in here", True), ("there is too much glare", True),
                       ("why is the sky blue", False), ("tell me a joke", False),
                       ("what is the weather", False)]:
    m.PENDING["action"] = None
    _,_,say,asked = m.decide(t)
    proposed = (say or "").startswith("Shall I")
    ok = proposed == want_action; bad += not ok
    print("  %s %-28s -> say=%-34r brain=%s" % ("ok  " if ok else "FAIL", t, (say or "")[:32], asked))

print("  --- a reply claiming a completed action is refused ---")
for line, keep in [("I've turned on the main light.", False),
                   ("I have switched the fan off.", False),
                   ("The sky is blue because of scattering.", True)]:
    hit = bool(m.CLAIMS_ACTION.search(line))
    ok = (not hit) == keep; bad += not ok
    print("  %s %-40s -> refused=%s" % ("ok  " if ok else "FAIL", line[:40], hit))

print("\n  %d failures" % bad)
