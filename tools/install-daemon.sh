#!/usr/bin/env bash
# Build and install orbitd + orbitctl, then prove that what is on PATH is what was just built.
#
# This exists because of a real waste of time: a feature was added to orbitctl, rebuilt
# successfully, and then tested with the copy on PATH — which was eight hours old. The new output
# simply did not appear, and the obvious conclusion was that the daemon was not sending the new
# fields. Nothing was wrong with the code.
#
# `cargo build` succeeding says nothing about what `orbitctl` on your PATH will run.
set -euo pipefail

cd "$(dirname "$0")/.."
DEST="${1:-$HOME/.local/bin}"

echo "building…"
(cd daemon && cargo build --release)

mkdir -p "$DEST"
for b in orbitd orbitctl; do
    src="daemon/target/release/$b"
    [ -f "$src" ] || { echo "missing $src" >&2; exit 1; }
    # The daemon may be running; replacing a busy binary fails with ETXTBSY, so move it aside first.
    if ! install -m755 "$src" "$DEST/$b" 2>/dev/null; then
        mv -f "$DEST/$b" "$DEST/$b.old" 2>/dev/null || true
        install -m755 "$src" "$DEST/$b"
        rm -f "$DEST/$b.old"
    fi
done

echo
fail=0
for b in orbitd orbitctl; do
    on_path="$(command -v "$b" || true)"
    if [ -z "$on_path" ]; then
        echo "  $b: NOT ON PATH — add $DEST to PATH"; fail=1; continue
    fi
    if cmp -s "daemon/target/release/$b" "$on_path"; then
        echo "  $b: on PATH and identical to the build ($on_path)"
    else
        echo "  $b: MISMATCH — $on_path differs from the freshly built binary"
        echo "      installed to $DEST, but PATH is finding a different copy first"
        fail=1
    fi
done
exit $fail
