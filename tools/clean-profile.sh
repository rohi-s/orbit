#!/usr/bin/env bash
# clean-profile.sh — isolate our Shell extension from conflicting ones.
#
# Why this exists (PROJECT_PLAN §5.4): blur-my-shell, just-perfection and
# desktop-cube all patch the same Shell internals our extension touches. When a
# widget misbehaves, the first question is always "is it us, or one of those?".
# This records the current enabled set, disables everything except a keep-list,
# and restores exactly afterwards.
#
#   ./clean-profile.sh enter [UUID ...]   # disable all but the listed UUIDs
#   ./clean-profile.sh exit               # restore the saved set
#   ./clean-profile.sh status
#   ./clean-profile.sh list               # enabled extensions + conflict risk
set -uo pipefail

STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/phoneintegration"
SAVE="$STATE_DIR/extensions.saved"
mkdir -p "$STATE_DIR"

# Extensions RECON flagged as patching Shell internals we depend on.
declare -A RISK=(
  ["blur-my-shell@aunetx"]="HIGH  patches panel/overview actors; z-order + blur bugs"
  ["just-perfection-desktop@just-perfection"]="HIGH  hides/moves panel elements; can hide our indicator"
  ["desktop-cube@schneegans.github.com"]="HIGH  reparents workspace actors; mangles desktop-layer widgets"
  ["dash-to-dock@micxgx.gmail.com"]="MED   owns screen edges + struts"
  ["gsconnect@andyholmes.github.io"]="CRIT  holds UDP 1716; replacement target"
  ["clipboard-indicator@tudmotu.com"]="CRIT  competing clipboard owner; selection race"
  ["compiz-windows-effect@hermes83.github.com"]="LOW   per-frame GPU cost on shared UHD 620"
  ["compiz-alike-magic-lamp-effect@hermes83.github.com"]="LOW   per-frame GPU cost"
  ["caffeine@patapon.info"]="LOW   also manages idle inhibition; coordinate for proximity lock"
  ["vertical-workspaces@G-dH.github.com"]="CRIT  severe overview/panel conflict — keep disabled"
)

enabled_list() {
    gsettings get org.gnome.shell enabled-extensions \
      | tr -d "[]'" | tr ',' '\n' | sed 's/^ *//;s/ *$//' | grep -v '^$'
}

case "${1:-status}" in
  enter)
      shift
      KEEP=("$@")
      if [[ -f "$SAVE" ]]; then
          echo "ERROR: already in a clean profile (saved state at $SAVE)." >&2
          echo "Run '$0 exit' first, or delete that file if it is stale." >&2
          exit 1
      fi
      gsettings get org.gnome.shell enabled-extensions > "$SAVE"
      echo "Saved current set to $SAVE"
      mapfile -t CUR < <(enabled_list)
      for e in "${CUR[@]}"; do
          skip=false
          for k in "${KEEP[@]:-}"; do [[ "$e" == "$k" ]] && skip=true; done
          if $skip; then
              echo "  keep    $e"
          else
              echo "  disable $e"
              gnome-extensions disable "$e" 2>/dev/null
          fi
      done
      echo "Clean profile active. Run '$0 exit' to restore."
      ;;
  exit)
      if [[ ! -f "$SAVE" ]]; then
          echo "No saved state at $SAVE — nothing to restore." >&2; exit 1
      fi
      echo "Restoring saved extension set ..."
      gsettings set org.gnome.shell enabled-extensions "$(cat "$SAVE")"
      # gsettings alone does not always re-init; nudge each one.
      for e in $(cat "$SAVE" | tr -d "[]'" | tr ',' '\n' | sed 's/^ *//;s/ *$//' | grep -v '^$'); do
          gnome-extensions enable "$e" 2>/dev/null && echo "  enable  $e"
      done
      rm -f "$SAVE"
      echo "Restored."
      ;;
  status)
      if [[ -f "$SAVE" ]]; then
          echo "CLEAN PROFILE ACTIVE (saved set at $SAVE)"
      else
          echo "normal profile (no saved state)"
      fi
      echo "currently enabled:"; enabled_list | sed 's/^/  /'
      ;;
  list)
      printf "%-52s %s\n" "EXTENSION" "CONFLICT RISK"
      while read -r e; do
          printf "%-52s %s\n" "$e" "${RISK[$e]:-none known}"
      done < <(enabled_list)
      ;;
  *)
      echo "usage: $0 {enter [UUID...]|exit|status|list}" >&2; exit 2 ;;
esac
