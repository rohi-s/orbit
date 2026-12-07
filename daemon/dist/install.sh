#!/usr/bin/env bash
# Install orbitd as a systemd *user* service. No root required — everything lands
# under $HOME. Run from anywhere.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DAEMON_DIR="$(dirname "$HERE")"
BIN_DIR="$HOME/.local/bin"
UNIT_DIR="$HOME/.config/systemd/user"
UNIT="orbit-daemon.service"

case "${1:-install}" in
  install)
      echo "1. building (release)"
      ( cd "$DAEMON_DIR" && cargo build --release )

      echo "2. installing binaries to $BIN_DIR"
      mkdir -p "$BIN_DIR"
      install -m755 "$DAEMON_DIR/target/release/orbitd"   "$BIN_DIR/orbitd"
      install -m755 "$DAEMON_DIR/target/release/orbitctl" "$BIN_DIR/orbitctl"

      echo "3. installing unit to $UNIT_DIR"
      mkdir -p "$UNIT_DIR"
      install -m644 "$HERE/$UNIT" "$UNIT_DIR/$UNIT"

      echo "4. reloading systemd --user"
      systemctl --user daemon-reload
      systemctl --user enable --now "$UNIT"

      sleep 2
      echo
      echo "5. status"
      systemctl --user --no-pager status "$UNIT" | head -12 || true
      echo
      "$BIN_DIR/orbitctl" status || true
      echo
      case ":$PATH:" in
        *":$BIN_DIR:"*) ;;
        *) echo "NOTE: $BIN_DIR is not on your PATH — add it to use orbitctl directly." ;;
      esac
      ;;

  uninstall)
      echo "stopping and disabling $UNIT"
      systemctl --user disable --now "$UNIT" 2>/dev/null || true
      rm -f "$UNIT_DIR/$UNIT"
      systemctl --user daemon-reload
      rm -f "$BIN_DIR/orbitd" "$BIN_DIR/orbitctl"
      echo "removed. (cargo build artifacts left in $DAEMON_DIR/target — 'cargo clean' to reclaim)"
      ;;

  restart)
      ( cd "$DAEMON_DIR" && cargo build --release )
      install -m755 "$DAEMON_DIR/target/release/orbitd"   "$BIN_DIR/orbitd"
      install -m755 "$DAEMON_DIR/target/release/orbitctl" "$BIN_DIR/orbitctl"
      systemctl --user restart "$UNIT"
      sleep 2
      systemctl --user --no-pager status "$UNIT" | head -8
      ;;

  # The two privileged helpers. Kept out of `install` on purpose: both need root, and a script that
  # silently asks for sudo during an ordinary install is a script people stop reading.
  #
  #   orbit-unlock-helper  - run by PAM at the lock screen, verifies the phone's signature
  #   orbit-greeter-wake   - setuid, wakes the lock screen so that PAM conversation starts at all
  #
  # `orbit-greeter-wake` is setuid-root because /dev/uinput is root-only, and the alternative - a
  # udev rule opening /dev/uinput to the user's group - would hand *every* process running as the
  # user the ability to synthesise input at the lock screen. This binary takes no arguments and its
  # virtual device declares exactly two keycodes, so what it grants is "press Escape and Space",
  # which is what anyone standing at the machine already has.
  helpers)
      ( cd "$DAEMON_DIR" && cargo build --release --bin orbit-unlock-helper --bin orbit-greeter-wake )
      sudo install -o root -g root -m 0755 \
          "$DAEMON_DIR/target/release/orbit-unlock-helper" /usr/local/bin/orbit-unlock-helper
      # 0755, NOT setuid. A systemd user service could not successfully exec the setuid form here
      # (see GOTCHAS); the udev rule below gives it the device instead, and the daemon keeps its
      # NoNewPrivileges/RestrictSUIDSGID hardening as a result.
      sudo install -o root -g root -m 0755 \
          "$DAEMON_DIR/target/release/orbit-greeter-wake"  /usr/local/bin/orbit-greeter-wake
      # /dev/uinput is root-only. OWNER= rather than a group because group membership needs a full
      # logout to take effect, and remote unlock has to work on a machine nobody can log in to.
      echo "KERNEL==\"uinput\", SUBSYSTEM==\"misc\", OWNER==\"$USER\", MODE=\"0600\", OPTIONS+=\"static_node=uinput\"" \
          | sed 's/OWNER==/OWNER=/' \
          | sudo tee /etc/udev/rules.d/99-orbit-uinput.rules >/dev/null
      sudo udevadm control --reload
      sudo udevadm trigger /dev/uinput
      ls -la /dev/uinput
      ls -la /usr/local/bin/orbit-unlock-helper /usr/local/bin/orbit-greeter-wake
      echo
      echo "PAM line, if not already in /etc/pam.d/gdm-password:"
      echo "  auth  sufficient  pam_exec.so quiet /usr/local/bin/orbit-unlock-helper"
      ;;

  *)
      echo "usage: $0 {install|uninstall|restart|helpers}" >&2; exit 2 ;;
esac
