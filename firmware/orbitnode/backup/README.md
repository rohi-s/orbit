# WLED flash backup — the way back

Full 4 MB dump of the ESP32-C3 Super Mini (MAC `de:ad:be:ef:00:0a`) taken immediately before the
first Orbit Node flash on 2026-08-22.

This is the **entire** flash, not just the app: bootloader, partition table, NVS and both app slots.
That matters because Orbit Node changes the partition scheme (`no_fs`, 2 MB × 2), and a partition
table cannot be delivered over the air. Restoring the app alone would leave Orbit Node's partition
table in place and WLED would not boot.

## Restore

```sh
ESPTOOL=~/.arduino15/packages/esp32/tools/esptool_py/5.3.1/esptool
"$ESPTOOL" --port /dev/ttyACM0 --baud 921600 \
  write-flash 0 firmware/orbitnode/backup/wled-full-4MB-20260822-0754.bin
```

Then power-cycle. WLED's saved settings — LED count, GRB order, the 4500 mA limit, the WiFi
credentials — come back with it, because NVS is inside this image.

## Verify before trusting it

```sh
md5sum wled-full-4MB-20260822-0754.bin   # expect 89dbe8271789330b5166671ea7f7ae23
```

A restore is a USB job, like the flash it undoes. There is no network path back.
