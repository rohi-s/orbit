#!/usr/bin/env bash
# Deploy extension/ to ~/.local/share/gnome-shell/extensions/orbit@rohit.local and reload.
#
# The repo's extension/ directory is the source; the installed directory is a copy. There
# is deliberately no symlink: gnome-shell resolves the extension directory once and a
# symlinked tree makes "which file is actually running" ambiguous the moment anything is
# added.
#
# Three facts this script exists to encode, each of which has cost time:
#
#  1. **Disable + enable is NOT enough to load changed code.** This was believed for two
#     sessions and is wrong. Measured on 18 Aug 2026: gnome-shell started 11:29, the new
#     files were written 12:31-13:18, and after several disable/enable cycles the Shell was
#     still running the module it imported at 11:29 — a `log()` added to enable() never
#     appeared, and _onAvailability never fired. disable/enable re-instantiates the
#     extension class from the ALREADY-IMPORTED module; it does not re-import the file.
#
#     So: **changed JS needs a full Shell restart.** On X11 that is Alt-F2 `r`. On Wayland,
#     which is what this machine runs, there is no in-place restart and it means a LOGOUT.
#
#     This is exactly why T1 ("the extension will not register its clipboard bridge")
#     resisted debugging: the files were in sync, the daemon was correct, the journal was
#     clean, and the code being edited was never being executed.
#
#     enable() now logs a BUILD_STAMP. If that stamp is missing or old after a reload, the
#     Shell is running stale code and nothing you change will take effect until logout.
#  2. **A new gschema key needs `glib-compile-schemas` and a recopy.** Without it,
#     `get_boolean('new-key')` throws, enable() aborts half-built, and the symptom is a
#     missing indicator rather than anything mentioning schemas.
#  3. **Stale files in the target are invisible failures.** A file deleted from the repo but
#     still installed keeps being importable, so a refactor appears to work while the Shell
#     runs the old code. Hence `--delete` on the copy.
#
# Usage:
#   tools/install-extension.sh              copy, compile schemas, disable+enable, tail log
#   tools/install-extension.sh --no-reload  copy only (for when the Shell is mid-something)
#   tools/install-extension.sh --logs       just show the recent journal for the extension
set -euo pipefail

UUID="orbit@rohit.local"
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC="$REPO_DIR/extension"
DEST="$HOME/.local/share/gnome-shell/extensions/$UUID"

log() { printf '\033[1m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[33m==> %s\033[0m\n' "$*" >&2; }

show_logs() {
    log "journal (last 2 min)"
    journalctl --user -b --since '2 min ago' --no-pager \
        | grep -iE 'orbit|gnome-shell.*(error|warn)' || echo "(nothing — that is the good case)"
}

if [[ "${1:-}" == "--logs" ]]; then
    show_logs
    exit 0
fi

[[ -d "$SRC" ]] || { warn "no $SRC — run this from the repo"; exit 1; }
[[ -f "$SRC/metadata.json" ]] || { warn "$SRC has no metadata.json"; exit 1; }

# Fail before copying rather than after: a half-copied extension that throws on import is
# harder to diagnose than a script that refused to start.
if command -v node >/dev/null 2>&1; then
    log "syntax-checking JS"
    while IFS= read -r -d '' f; do
        node --check "$f" || { warn "syntax error in $f — not deploying"; exit 1; }
    done < <(find "$SRC" -name '*.js' -print0)
else
    warn "node not found; skipping the syntax check (gjs will find errors at enable time)"
fi

log "compiling schemas"
glib-compile-schemas "$SRC/schemas/"

log "copying to $DEST"
mkdir -p "$DEST"
# --delete so a file removed from the repo also disappears from the install. Excluding
# nothing: metadata.json, schemas and the stylesheet all have to travel.
rsync -a --delete "$SRC/" "$DEST/"

# The repo tree was, at one point, deployed with lib/daemon.js also copied to the root.
# A stale root-level module shadows nothing but does confuse `grep` in the install dir.
for stale in "$DEST/daemon.js" "$DEST/island.js" "$DEST/clipboard.js"; do
    [[ -f "$stale" ]] && { warn "removing stale top-level $(basename "$stale")"; rm -f "$stale"; }
done

if [[ "${1:-}" == "--no-reload" ]]; then
    log "copied; not reloading (--no-reload)"
    exit 0
fi

if ! gnome-extensions list 2>/dev/null | grep -qx "$UUID"; then
    warn "$UUID is not in gnome-extensions list yet."
    warn "A brand-new uuid needs a LOGOUT before the Shell will see it. Files are in place."
    exit 0
fi

log "reloading"
# Disable then enable. Errors from disable are not fatal: it may already be disabled, and
# refusing to enable because of that would be worse than the warning.
gnome-extensions disable "$UUID" || warn "disable reported an error; continuing"
gnome-extensions enable "$UUID"

log "state: $(gnome-extensions info "$UUID" | sed -n 's/^ *State: //p')"

# Check the deployed stamp against what the running Shell reports. A mismatch means the
# copy succeeded and the reload did nothing, which is the failure mode this script exists
# to make visible rather than mysterious.
DEPLOYED_STAMP="$(sed -n "s/^const BUILD_STAMP = '\(.*\)';/\1/p" "$SRC/extension.js" | head -1)"
if [[ -n "$DEPLOYED_STAMP" ]]; then
    sleep 2
    if journalctl --user -b --since '30 sec ago' --no-pager 2>/dev/null \
         | grep -q "Orbit: enable() — build $DEPLOYED_STAMP"; then
        log "running build $DEPLOYED_STAMP (the Shell picked up this deploy)"
    else
        warn "the Shell is NOT running build $DEPLOYED_STAMP."
        warn "Deployed files are correct, but gnome-shell is still executing a module it"
        warn "imported earlier. On Wayland the only fix is a LOGOUT. Until then, nothing"
        warn "you change in extension/ will have any effect."
    fi
fi

# Give the Shell a moment to actually run enable() before reading the journal, or the log
# is empty and looks like success.
sleep 2
show_logs
