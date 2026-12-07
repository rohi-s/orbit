#!/usr/bin/env bash
# bench-phone-encoder.sh — PROJECT_PLAN Phase 1.0
#
# Measures whether the phone's hardware H.264 encoder SUSTAINS its rate, or
# thermally collapses after a minute or two. This is the last unknown that could
# derail Phase 5 (mirroring), and the vendor XML's 245,760 blocks/s claim is not
# an answer — that is a peak number on a Unisoc T606 that idles at ~47 °C.
#
# Method: `screenrecord --output-format=h264` streams the *real* MediaCodec encode
# path to the laptop over USB (no phone storage used). A known high-motion clip
# plays fullscreen so the encoder is genuinely loaded — a static screen emits
# almost no frames, since screencast only encodes on damage.
#
# Frames are counted by parsing Annex-B NAL units as they arrive and bucketing by
# wall-clock second, giving fps over time rather than just an average. Thermals and
# CPU frequency are sampled in parallel.
#
# Result on this hardware (2026-08-14, 180s @ 720x1600, 8 Mbps requested):
#   AVG_FPS 30.27, flat across the whole run (29.2 first bucket, 30.2 last).
#   No thermal decay: battery 36.9 -> 37.6 C, SoC zones 42.9-45.0 C afterwards,
#   which is no higher than the pre-run idle baseline. CPU DVFS oscillated
#   614-1612 MHz with no sustained downclock.
#   CAVEATS: screenrecord caps at 180s, not the 5 min the plan asked for; the
#   encoder settled at ~4 Mbps so it was NOT saturated; and 30 fps was the source
#   clip's rate, so headroom above 30 is untested.
#
# Usage: ./bench-phone-encoder.sh [seconds] [WxH] [bitrate]
set -uo pipefail

SECS="${1:-180}"          # screenrecord hard-caps at 180
SIZE="${2:-720x1600}"
RATE="${3:-8000000}"
OUT="${TMPDIR:-/tmp}/orbit-encbench"
mkdir -p "$OUT"

command -v adb >/dev/null || { echo "adb not found"; exit 1; }
adb get-state >/dev/null 2>&1 || { echo "phone not reachable over adb"; exit 1; }

echo "=== Orbit phone encoder benchmark ==="
echo "  duration : ${SECS}s   size: ${SIZE}   bitrate: ${RATE}"
echo

# ── frame counter: parse Annex-B, bucket by arrival second ───────────────────
cat > "$OUT/count.py" <<'PY'
import sys, time
BUF = b""
start = time.time()
buckets = {}          # second -> frame count
bytes_b = {}          # second -> bytes
prev_tail = b""
while True:
    chunk = sys.stdin.buffer.read(65536)
    if not chunk:
        break
    t = int(time.time() - start)
    bytes_b[t] = bytes_b.get(t, 0) + len(chunk)
    data = prev_tail + chunk
    # Scan for start codes 00 00 01 and read nal_unit_type from the next byte.
    i = 0
    n = len(data)
    while True:
        j = data.find(b"\x00\x00\x01", i)
        if j < 0 or j + 3 >= n:
            break
        nal = data[j + 3] & 0x1F
        # 1 = non-IDR slice, 5 = IDR slice. screenrecord emits one slice per
        # picture, so slice count == frame count.
        if nal in (1, 5):
            buckets[t] = buckets.get(t, 0) + 1
        i = j + 3
    prev_tail = data[-3:]
total = sum(buckets.values())
elapsed = max(time.time() - start, 0.001)
print(f"TOTAL_FRAMES={total}")
print(f"ELAPSED={elapsed:.1f}")
print(f"AVG_FPS={total/elapsed:.2f}")
print("SERIES_START")
for s in sorted(set(list(buckets) + list(bytes_b))):
    print(f"{s} {buckets.get(s,0)} {bytes_b.get(s,0)}")
print("SERIES_END")
PY

# ── thermal sampler ─────────────────────────────────────────────────────────
(
  while :; do
    ts=$(date +%s)
    # Sample MEANINGFUL zones by name. The first mValue in dumpsys output is
    # ank5-thmzone, which reads a constant 42.941 on this device and told us
    # nothing — an earlier run reported a perfectly flat "SoC temp" because of it.
    # cputop0 and gpu are the ones that actually move under encode load.
    zones=$(adb shell "dumpsys thermalservice 2>/dev/null | grep -oE 'mValue=[0-9.]+, mType=[-0-9]+, mName=[a-z0-9-]+'" 2>/dev/null)
    cpu_t=$(echo "$zones" | grep -m1 'cputop0'      | grep -oE 'mValue=[0-9.]+' | cut -d= -f2)
    gpu_t=$(echo "$zones" | grep -m1 'gpu-thmzone'  | grep -oE 'mValue=[0-9.]+' | cut -d= -f2)
    max_t=$(echo "$zones" | grep -oE 'mValue=[0-9.]+' | cut -d= -f2 | sort -rn | head -1)
    soc="${cpu_t:-?}/${gpu_t:-?}/${max_t:-?}"
    bat=$(adb shell "dumpsys battery | grep -m1 -i temperature" 2>/dev/null | tr -dc '0-9')
    f0=$(adb shell "cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq" 2>/dev/null | tr -dc '0-9')
    f6=$(adb shell "cat /sys/devices/system/cpu/cpu6/cpufreq/scaling_cur_freq" 2>/dev/null | tr -dc '0-9')
    echo "$ts ${soc:-?} ${bat:-?} ${f0:-?} ${f6:-?}"
    sleep 10
  done
) > "$OUT/thermal.log" 2>/dev/null &
THERM=$!
trap 'kill $THERM 2>/dev/null' EXIT

echo "recording ${SECS}s ..."
adb exec-out "screenrecord --output-format=h264 --size $SIZE --bit-rate $RATE --time-limit $SECS -" \
  | python3 "$OUT/count.py" > "$OUT/frames.txt" 2>"$OUT/frames.err"

kill $THERM 2>/dev/null

echo
echo "=== RESULT ==="
grep -E '^(TOTAL_FRAMES|ELAPSED|AVG_FPS)=' "$OUT/frames.txt"

echo
echo "=== FPS OVER TIME (10s means) ==="
awk '/SERIES_START/{f=1;next} /SERIES_END/{f=0} f' "$OUT/frames.txt" \
| awk '{b=int($1/10); fr[b]+=$2; by[b]+=$3}
       END{for(i=0;i<=b;i++) printf "  t=%3ds-%3ds  fps=%5.1f  %6.2f Mbps\n",
                 i*10,(i*10)+9, fr[i]/10, (by[i]*8)/10/1000000}'

echo
echo "=== THERMALS / CPU FREQ ==="
printf "  %-8s %-22s %-9s %-10s %-10s\n" ELAPSED "CPU/GPU/MAX_C" BATT_C CPU0_MHz CPU6_MHz
first=$(head -1 "$OUT/thermal.log" | cut -d' ' -f1)
while read -r ts soc bat f0 f6; do
  [ -z "${ts:-}" ] && continue
  printf "  %-8s %-22s %-9s %-10s %-10s\n" \
    "$((ts - first))s" "$soc" \
    "$(awk -v b="$bat" 'BEGIN{if(b=="?"||b=="")print"?";else printf "%.1f", b/10}')" \
    "$(awk -v f="$f0" 'BEGIN{if(f=="?"||f=="")print"?";else printf "%d", f/1000}')" \
    "$(awk -v f="$f6" 'BEGIN{if(f=="?"||f=="")print"?";else printf "%d", f/1000}')"
done < "$OUT/thermal.log"

echo
echo "Interpretation: compare the first and last fps buckets. A flat curve means the"
echo "encoder sustains and Phase 5 targets hold. A curve that decays while SOC_C rises"
echo "and CPU_MHz falls is thermal throttling, and mirroring quality targets must be"
echo "set from the SUSTAINED rate, not the peak."
