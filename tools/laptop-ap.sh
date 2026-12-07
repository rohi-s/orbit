#!/usr/bin/env bash
# laptop-ap.sh — turn the laptop's Wi-Fi radio into a 5 GHz access point for the phone.
#
# WHY (PROJECT_PLAN §9a.3): the phone's link is the bottleneck, not the laptop's. At home
# the phone associates to a congested 2.4 GHz router and measures ~13 Mbps / 237 ms.
# Joining an uncontended 5 GHz AP one metre away should give it a clean 802.11n 1x1 link
# (~150 Mbps PHY, 60-90 Mbps TCP) — far more than mirroring needs.
#
# WHEN THIS IS THE RIGHT SETUP: the laptop is on **ethernet**, so its Wi-Fi radio is idle
# and can host an AP without giving up internet. The phone then gets internet *through the
# laptop's ethernet*, which costs the phone's own data and radio nothing. That is the home
# case. In the office, where the laptop needs its Wi-Fi for internet, do not use this.
#
# The Intel 8265 supports AP mode (`iw list` reports AP and AP/VLAN), verified on this
# machine. Concurrent AP + station on one radio is unreliable on iwlwifi, which is exactly
# why this is for the ethernet-connected case.
#
#   ./laptop-ap.sh up [ssid] [password]
#   ./laptop-ap.sh down
#   ./laptop-ap.sh status
set -uo pipefail

# Machine-specific overrides (gitignored); see tools/local.env.example
[ -r "${BASH_SOURCE%/*}/local.env" ] && . "${BASH_SOURCE%/*}/local.env"

WIFI_IF="${WIFI_IF:-wlan0}"
CON="${CON:-orbit-ap}"
SSID_DEFAULT="${SSID_DEFAULT:-orbit-ap}"

have_ethernet() {
    ip -4 route show default 2>/dev/null | grep -qE 'dev (en|eth)'
}

case "${1:-status}" in
  up)
      SSID="${2:-$SSID_DEFAULT}"
      PASS="${3:-}"
      if [[ -z "$PASS" ]]; then
          # 12 hex chars: long enough to not be guessable, short enough to type on a phone.
          PASS=$(head -c 6 /dev/urandom | od -An -tx1 | tr -d ' \n')
      fi

      if ! have_ethernet; then
          echo "WARNING: no ethernet default route found."
          echo "  Hosting an AP will take this laptop's Wi-Fi offline, and iwlwifi cannot"
          echo "  reliably be both AP and station at once — so you would lose internet on"
          echo "  BOTH devices. Plug in ethernet first, or run this at home."
          echo
          read -r -p "  Continue anyway? [y/N] " ans
          [[ "${ans,,}" == "y" ]] || exit 1
      fi

      echo "1. checking AP support on $WIFI_IF"
      iw list 2>/dev/null | grep -qE '^\s+\* AP$' \
        && echo "   AP mode supported" \
        || { echo "   ERROR: this radio does not report AP mode"; exit 1; }

      echo "2. creating 5 GHz hotspot '$SSID'"
      # band a = 5 GHz. NetworkManager handles the DHCP server and NAT to the ethernet
      # upstream itself, so no dnsmasq/iptables work is needed here.
      nmcli device wifi hotspot \
          ifname "$WIFI_IF" \
          con-name "$CON" \
          ssid "$SSID" \
          band a \
          password "$PASS" 2>&1 | sed 's/^/   /'

      sleep 3
      echo
      echo "=== AP UP ==============================================="
      printf "  SSID     : %s\n" "$SSID"
      printf "  Password : %s\n" "$PASS"
      printf "  Band     : 5 GHz\n"
      printf "  Laptop   : %s\n" \
        "$(ip -4 -o addr show "$WIFI_IF" 2>/dev/null | awk '{print $4}')"
      echo
      echo "  On the phone: Settings -> Connections -> Wi-Fi -> '$SSID'"
      echo "  (This is the one step that cannot be automated — 'cmd wifi"
      echo "   connect-network' is blocked for adb shell with a SecurityException.)"
      echo
      echo "  Then:  orbitctl announce && orbitctl links"
      echo "  Expect the Wifi row to target the phone directly with low jitter."
      echo "========================================================="
      ;;

  down)
      echo "bringing the AP down and restoring normal Wi-Fi"
      nmcli connection down "$CON" 2>/dev/null || true
      nmcli connection delete "$CON" 2>/dev/null || true
      # Reconnect to whatever the strongest known network is.
      nmcli device connect "$WIFI_IF" 2>&1 | sed 's/^/  /' || true
      sleep 2
      nmcli -t -f DEVICE,STATE,CONNECTION device | grep "^$WIFI_IF" | sed 's/^/  /'
      ;;

  status)
      echo "wifi device : $WIFI_IF"
      nmcli -t -f DEVICE,STATE,CONNECTION device 2>/dev/null | grep "^$WIFI_IF" | sed 's/^/  /'
      echo "ethernet default route: $(have_ethernet && echo yes || echo no)"
      if nmcli -t -f NAME connection show 2>/dev/null | grep -qx "$CON"; then
          echo "AP profile '$CON' exists"
          nmcli -t -f 802-11-wireless.ssid,802-11-wireless.band \
                connection show "$CON" 2>/dev/null | sed 's/^/  /'
      else
          echo "no AP profile"
      fi
      ;;

  *)
      echo "usage: $0 {up [ssid] [password]|down|status}" >&2; exit 2 ;;
esac
