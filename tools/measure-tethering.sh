#!/usr/bin/env bash
# measure-tethering.sh — measure USB-tethering throughput and latency.
#
# PROJECT_PLAN §8.1 item 2 / §2.4: this is the highest-value missing number in
# the project. It decides whether screen mirroring, virtual input, webcam and
# second-monitor ship at all, and it is the reference the link-quality probe
# (§2.3) will be calibrated against.
#
# PREREQUISITE — a phone tap, cannot be automated:
#   Settings -> Connections -> Mobile Hotspot and Tethering -> USB tethering ON
#   (Android does not expose this to an unprivileged host. ADB is used here only
#    to place a throughput endpoint on the phone; nothing shipped depends on it.)
#
# Usage:  ./measure-tethering.sh            # full run
#         ./measure-tethering.sh --detect   # just identify the interface
set -uo pipefail

PORT=5399
DUR=10
BASE_WIFI_MBPS=13        # RECON §7.5 measured Tx link rate
BASE_WIFI_RTT=237        # RECON §7.5 warm average, ms
BASE_ADB_MBPS=152        # RECON §7.5 sustained adb exec-out stream

say()  { printf '\n\033[1m== %s\033[0m\n' "$*"; }
warn() { printf '   !! %s\n' "$*"; }
ok()   { printf '   -> %s\n' "$*"; }

# ---------------------------------------------------------------- detection
detect_iface() {
    # RNDIS/NCM tethering shows up as usb0, or a predictable enp*u* name.
    local cand
    for cand in $(ip -br link show up | awk '{print $1}'); do
        case "$cand" in
            usb*|enp*u*|rndis*|ncm*)
                # must have an IPv4 and a default-ish route via it
                if ip -4 addr show "$cand" 2>/dev/null | grep -q 'inet '; then
                    echo "$cand"; return 0
                fi ;;
        esac
    done
    return 1
}

IFACE="$(detect_iface || true)"
if [[ -z "${IFACE}" ]]; then
    say "NO TETHERING INTERFACE FOUND"
    cat <<'EOF'
   Current interfaces:
EOF
    ip -br addr | sed 's/^/     /'
    cat <<'EOF'

   To enable, on the phone:
     Settings -> Connections -> Mobile Hotspot and Tethering -> USB tethering

   Then re-run this script. Expected: a new usb0 / enp*u* interface with an
   address like 192.168.42.x, phone as gateway at 192.168.42.129.
EOF
    exit 1
fi

LOCAL_IP=$(ip -4 -o addr show "$IFACE" | awk '{print $4}' | cut -d/ -f1)
# The phone is the gateway on the tether subnet.
PHONE_IP=$(ip -4 route show dev "$IFACE" | awk '/via/{print $3; exit}')
[[ -z "$PHONE_IP" ]] && PHONE_IP=$(echo "$LOCAL_IP" | awk -F. '{printf "%s.%s.%s.129",$1,$2,$3}')

say "TETHERING INTERFACE"
ok "iface     : $IFACE"
ok "laptop IP : $LOCAL_IP"
ok "phone IP  : $PHONE_IP (assumed gateway)"
ip -br addr show "$IFACE" | sed 's/^/     /'
ethtool "$IFACE" 2>/dev/null | grep -iE 'speed|duplex' | sed 's/^/     /'

[[ "${1:-}" == "--detect" ]] && exit 0

# ---------------------------------------------------------------- latency
say "LATENCY (100 pkts @ 20ms over $IFACE)"
ping -I "$IFACE" -c 100 -i 0.02 -W 1 "$PHONE_IP" 2>&1 | tail -3 | sed 's/^/     /'
RTT=$(ping -I "$IFACE" -c 50 -i 0.02 -W 1 "$PHONE_IP" 2>/dev/null \
      | awk -F'/' '/rtt|round-trip/{print $5}')

# ---------------------------------------------------------------- throughput
ADB_OK=false
adb get-state >/dev/null 2>&1 && ADB_OK=true

TP_DOWN=""; TP_UP=""
if $ADB_OK; then
    say "THROUGHPUT (nc endpoint on phone via adb; adb is a dev tool only)"

    # -- laptop -> phone: phone sinks to /dev/null
    adb shell "toybox nc -l -p $PORT > /dev/null" >/dev/null 2>&1 &
    APID=$!; sleep 2
    T0=$(date +%s.%N)
    dd if=/dev/zero bs=1M count=200 2>/dev/null | timeout 60 nc -w 5 "$PHONE_IP" "$PORT"
    T1=$(date +%s.%N)
    kill $APID 2>/dev/null; wait $APID 2>/dev/null
    D=$(echo "$T1 - $T0" | bc -l)
    TP_DOWN=$(echo "scale=1; 200*8/$D" | bc -l 2>/dev/null)
    ok "laptop -> phone : ${TP_DOWN} Mbps (200 MB in ${D}s)"

    # -- phone -> laptop: laptop sinks
    ( timeout 60 nc -l -p "$PORT" > /dev/null ) &
    NPID=$!; sleep 1
    T0=$(date +%s.%N)
    adb shell "dd if=/dev/zero bs=1M count=200 2>/dev/null | toybox nc -w 5 $LOCAL_IP $PORT" >/dev/null 2>&1
    T1=$(date +%s.%N)
    kill $NPID 2>/dev/null; wait $NPID 2>/dev/null
    D=$(echo "$T1 - $T0" | bc -l)
    TP_UP=$(echo "scale=1; 200*8/$D" | bc -l 2>/dev/null)
    ok "phone -> laptop : ${TP_UP} Mbps (200 MB in ${D}s)"
else
    warn "adb unavailable (device unauthorized?) — cannot place a phone-side endpoint."
    warn "Authorise USB debugging on the phone, or install an iperf3 app and run:"
    warn "  iperf3 -s   on the phone, then:  iperf3 -c $PHONE_IP -t $DUR -R"
fi

# ---------------------------------------------------------------- verdict
say "COMPARISON vs RECON §7.5 BASELINES"
printf '     %-26s %12s %12s\n' "PATH" "THROUGHPUT" "RTT"
printf '     %-26s %12s %12s\n' "Wi-Fi (2.4GHz, measured)" "${BASE_WIFI_MBPS} Mbps" "${BASE_WIFI_RTT} ms"
printf '     %-26s %12s %12s\n' "adb over USB (measured)"  "${BASE_ADB_MBPS} Mbps" "-"
printf '     %-26s %12s %12s\n' "USB tethering (this run)" "${TP_DOWN:-n/a} Mbps" "${RTT:-n/a} ms"

cat <<'EOF'

   Decision thresholds (PROJECT_PLAN §2.2 / §2.3):
     mirroring 720x1600 H.264   needs >= ~8 Mbps sustained, jitter < ~30 ms
     virtual input                needs RTT < ~50 ms
     webcam 720p                  needs >= ~6 Mbps sustained
   If USB clears these and Wi-Fi does not, §2.2's two-plane split is confirmed
   and the bulk plane is USB-only until a 5 GHz link exists.
EOF
