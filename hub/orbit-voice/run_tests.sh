#!/usr/bin/env bash
# Every check that must pass before wake.py is deployed. Run from /opt/orbit-voice.
#
# Exists because three separate edits shipped broken — a swallowed function twice, a patch that
# silently did not apply once — and because two suites later "passed" by erroring out before their
# first assertion. A runner that reports a non-zero exit is the only version of this worth having.
set -u
W="${1:-/opt/orbit-voice/wake.py}"
cd /opt/orbit-voice || exit 1
fail=0
python3 check_names.py "$W" || fail=1
for t in test_decide.py test_confirm.py test_arch.py test_shape.py test_yes.py; do
  [ -f "$t" ] || continue
  printf "  %-18s " "$t"
  out=$(ORBIT_ACT=0 ORBIT_FEEDBACK=0 ./venv/bin/python "$t" "$W" 2>&1 | grep -viE "warn|CUDAExecution|^\{")
  rc=$?
  echo "$out" | grep -E "failures|correct" | tail -1
  if [ $rc -ne 0 ] || echo "$out" | grep -qE "Traceback|Error"; then
    echo "$out" | tail -4 | sed 's/^/      /'
    fail=1
  fi
done
[ $fail -eq 0 ] && echo "  ALL GREEN" || echo "  FAILURES PRESENT — do not deploy"
exit $fail
