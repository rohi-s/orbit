#!/usr/bin/env bash
# Build (and optionally OTA-flash) the Orbit Node firmware.
#
# arduino-cli, not PlatformIO — following the tree. firmware/nodemcu/NODEMCU_v1.4/build/
# contains an `esp8266.esp8266.nodemcuv2` directory, which is an arduino-cli FQBN build path,
# and there is no platformio.ini or CMakeLists.txt anywhere in firmware/. One toolchain for
# both boards is worth more than a marginally nicer build file for one of them.
set -euo pipefail

SKETCH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# ESP32C3 Dev Module. There is no Super Mini variant in the esp32 core's board list — checked
# with `arduino-cli board listall | grep -i c3` — and the generic C3 module is what the board
# actually is: a bare ESP32-C3-MINI-1 with a USB socket. See README.md for the flash and USB
# settings this implies.
FQBN="esp32:esp32:esp32c3"

# USB CDC on boot, so Serial goes to the native USB port rather than to UART0.
#
# The Super Mini has no USB-serial bridge chip — the C3's built-in USB peripheral is the only
# port. Without this, Serial.print() output vanishes and the board looks dead over USB, which
# is a confusing first impression when the strip is otherwise working fine.
#
# PartitionScheme=no_fs — "No FS 4MB (2MB APP x2)". This one is load-bearing and was chosen
# from a measurement, not a preference. Built against the core's `default` scheme the image
# came out at **1,277,576 bytes, 97% of the 1.2 MB app partition**. That is not a
# "tidy it up later" number: at 97% the next feature does not fit, and more urgently, an OTA
# update needs a *second* app partition of the same size to receive the image into. no_fs
# gives two 2,031,616-byte slots and drops the SPIFFS partition this firmware never uses —
# state is kept in NVS (see persist.h), which no_fs still provides. Same image, 63%.
#
# Changing this later is not free: the partition table lives in flash, so a scheme change
# cannot itself be delivered over the air. Get it right on the one USB flash.
BUILD_OPTS="CDCOnBoot=cdc,FlashSize=4M,PartitionScheme=no_fs"

# The OTA target. Deliberately the mDNS name and not an address: 192.168.1.30 is a DHCP
# reservation, and daemon/src/integration/wled.rs makes the same choice for the same reason —
# "hard-coding what it happened to be is how an integration breaks silently on a router reboot."
OTA_HOST="${ORBIT_NODE_HOST:-wled.local}"
# From secrets.env (gitignored), never from this file. See SECRETS.md.
if [[ -f "$(dirname "$0")/secrets.env" ]]; then
  # shellcheck source=/dev/null
  source "$(dirname "$0")/secrets.env"
fi
: "${OTA_PASSWORD:?secrets.env is missing or does not set OTA_PASSWORD}"

compile() {
  echo "==> compiling for $FQBN"
  arduino-cli compile \
    --fqbn "$FQBN" \
    --board-options "$BUILD_OPTS" \
    --build-path "$SKETCH_DIR/build" \
    --warnings default \
    "$SKETCH_DIR"
}

ota() {
  local bin="$SKETCH_DIR/build/$(basename "$SKETCH_DIR").ino.bin"
  [[ -f "$bin" ]] || { echo "no binary at $bin — compile first" >&2; exit 1; }

  # espota.py ships with the esp32 core. Located rather than assumed to be on PATH.
  local espota
  espota="$(find "$HOME/.arduino15/packages/esp32/hardware/esp32" -name espota.py | head -1)"
  [[ -n "$espota" ]] || { echo "espota.py not found in the esp32 core" >&2; exit 1; }

  echo "==> OTA to $OTA_HOST"
  # -r for progress. If this reports "No response from device", the usual cause is that the
  # node is on a different subnet from this laptop — espota needs to receive an inbound
  # connection back from the device, so it cannot cross a NAT.
  python3 "$espota" -i "$OTA_HOST" -p 3232 --auth="$OTA_PASSWORD" -f "$bin" -r
}

case "${1:-}" in
  --ota) compile; ota ;;
  --ota-only) ota ;;
  "") compile ;;
  *) echo "usage: $0 [--ota|--ota-only]" >&2; exit 2 ;;
esac
