#!/usr/bin/env bash
# Pre-install checks for the Orbit shell extension.
#
# Two of these catch mistakes that `node --check` cannot, and both have already been made:
#
#  1. A backtick inside daemon.js's XML template literal silently *terminates the string*. The result
#     is still valid JavaScript, so node --check passes and the interface is truncated at that point —
#     every method after it vanishes, and calls fail as "FooRemote is not a function", which reads
#     like an extension bug rather than a truncated string.
#  2. A method called but never declared in that XML fails the same confusing way.
set -u
cd "$(dirname "$0")"
fail=0

for f in extension.js prefs.js lib/*.js; do
    node --check "$f" || { echo "SYNTAX  $f"; fail=1; }
done

python3 - <<'PY' || fail=1
import re, sys, glob, xml.etree.ElementTree as ET
src = open('lib/daemon.js').read()
a = src.index('const XML = `') + len('const XML = `')
b = src.index('`;\n\nconst Proxy')
xml = src[a:b]
if '`' in xml:
    print('BACKTICK in the XML literal — the interface is truncated there:')
    for m in re.finditer(r'`[^`\n]*`?', xml):
        print('   ', m.group(0)[:60])
    sys.exit(1)
root = ET.fromstring(re.sub(r'<!--.*?-->', '', xml, flags=re.S))
declared = {m.get('name') for m in root.iter('method')}

called = set()
for path in glob.glob('lib/*.js') + ['extension.js']:
    for m in re.finditer(r"call(?:Json)?\(\s*'([A-Za-z][A-Za-z0-9]*)'", open(path).read()):
        called.add(m.group(1))
missing = sorted(called - declared)
if missing:
    print('CALLED BUT NOT DECLARED in daemon.js XML:', missing)
    sys.exit(1)
print(f'ok: {len(declared)} methods declared, {len(called)} called, none missing')
PY

exit $fail
