#!/usr/bin/env bash
# gsconnect-toggle.sh — enable/disable GSConnect for wire-compatibility testing.
#
# Why this exists (PROJECT_PLAN §1.3, RECON §7.3): GSConnect binds UDP 1716.
# Our daemon cannot bind it while GSConnect runs. Run dozens of times a day
# during Phase 1.
#
# CORRECTION found in Phase 0 (2026-08-14) — this is the whole point of the
# script and both RECON.md and PROJECT_PLAN.md were wrong about it:
#   GSConnect does NOT run inside gnome-shell. It is a separate D-Bus-activated
#   systemd user service:
#       org.gnome.Shell.Extensions.GSConnect.service
#       /usr/bin/gjs -m ~/.local/share/gnome-shell/extensions/gsconnect@.../service/daemon.js
#   parented to `systemd --user`, not to gnome-shell.
#   => Disabling the Shell extension does NOT release UDP 1716.
#   => The service must be stopped, and because it is D-Bus activatable it will
#      be restarted on demand by anything that pokes its bus name, so 'off'
#      masks it too.
#
#   ./gsconnect-toggle.sh off      # disable extension + stop & mask service
#   ./gsconnect-toggle.sh on       # unmask + start service + enable extension
#   ./gsconnect-toggle.sh status
#   ./gsconnect-toggle.sh toggle
set -uo pipefail

UUID="gsconnect@andyholmes.github.io"
SVC="org.gnome.Shell.Extensions.GSConnect.service"
PORT=1716

# NB: in `ss -ulnp` output the Local Address:Port is field 4, not 5.
port_line() { ss -ulnp 2>/dev/null | awk -v p=":$PORT\$" '$4 ~ p'; }

port_holder() {
    local l; l="$(port_line)"
    if [[ -n "$l" ]]; then echo "  $l"; else echo "  (nothing bound to UDP $PORT)"; fi
}
port_bound() { [[ -n "$(port_line)" ]]; }

ext_state() { gnome-extensions info "$UUID" 2>/dev/null | awk -F': ' '/^  State/{print $2}'; }
svc_state() { systemctl --user is-active "$SVC" 2>/dev/null; }

wait_port() {  # $1 = free|bound
    local want="$1" i
    for i in $(seq 1 24); do
        if port_bound; then [[ "$want" == "bound" ]] && return 0
        else [[ "$want" == "free" ]] && return 0; fi
        sleep 0.25
    done
    return 1
}

case "${1:-status}" in
  off|disable)
      echo "1. disabling extension $UUID"
      gnome-extensions disable "$UUID" 2>/dev/null
      echo "2. stopping service $SVC"
      systemctl --user stop "$SVC" 2>/dev/null
      echo "3. masking service (it is D-Bus activatable and would restart on demand)"
      systemctl --user mask "$SVC" 2>/dev/null
      if wait_port free; then
          echo "OK — UDP $PORT is free. The daemon can bind it."
      else
          echo "WARNING — UDP $PORT still bound:"; port_holder
          echo "  try: systemctl --user status $SVC"
      fi
      ;;
  on|enable)
      echo "1. unmasking service"
      systemctl --user unmask "$SVC" 2>/dev/null
      echo "2. enabling extension"
      gnome-extensions enable "$UUID" 2>/dev/null
      echo "3. starting service"
      systemctl --user start "$SVC" 2>/dev/null
      if wait_port bound; then
          echo "OK — GSConnect has re-bound UDP $PORT."
      else
          echo "NOTE — UDP $PORT not bound yet; GSConnect binds on first use."
      fi
      ;;
  toggle)
      if [[ "$(ext_state)" == "ACTIVE" || "$(svc_state)" == "active" ]]; then
          exec "$0" off
      else
          exec "$0" on
      fi ;;
  status)
      echo "extension state : $(ext_state)"
      echo "service state   : $(svc_state)  ($SVC)"
      echo "service masked  : $(systemctl --user is-enabled "$SVC" 2>&1)"
      echo "UDP $PORT holder :"; port_holder
      ;;
  *)
      echo "usage: $0 {on|off|toggle|status}" >&2; exit 2 ;;
esac
