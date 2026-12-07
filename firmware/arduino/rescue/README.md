# Rescue flash for the Arduino Pro Mini

`ARDUINO_v1.6.ino.hex` — compiled 2026-08-27 from `../ARDUINO_v1.6/`, for
**Arduino Pro or Pro Mini, ATmega328P (5V, 16 MHz)**. 16778 bytes, 54% of flash.

Only needed if the IDE cannot compile. Normally just open the sketch and upload — the IDE does both.

## Board settings

    Board:     Arduino Pro or Pro Mini
    Processor: ATmega328P (5V, 16 MHz)
    Port:      /dev/ttyUSB0        (a PL2303 adapter, 067b:2303)

## The reset timing, and why it is needed

This adapter's DTR does not appear to reach the board's reset, so the IDE cannot open the bootloader
window itself. Open it by hand:

1. Press and **hold** the Arduino's reset.
2. Start the upload. Let it compile.
3. **Release** reset the moment the IDE says `Uploading...`.

The bootloader listens for about a second after reset. Releasing on "Uploading" puts that second where
avrdude is looking.

## What the result tells you

* **Uploads and the sketch runs** — it was a corrupt or empty flash. Watch for `{"st":{...}}` every 5 s
  at 9600 in the serial monitor; that is `STATE_HEARTBEAT_MS`.
* **`not in sync: resp=0x00`** — this is what we saw. Zeros rather than silence means the line is being
  read low, which points at the wiring rather than at the timing. Check, in this order: TX/RX **crossed**
  (adapter TX → board RXI, adapter RX → board TXO), a **common ground**, and that the board is not being
  fed 5 V from the supply and the adapter at the same time.
* **Uploads at 115200 rather than 57600** — then `BOOTLOADER_BYTE_ADDR` in the sketch is wrong for this
  bootloader and needs changing before the software bootloader-entry command can work again.

## After it is running

Reconnect the NodeMCU (its TX → board RX, board TX → level shifter → NodeMCU D1, common ground) and
check `http://192.168.1.20/api/state`. It answers with relay states, or names the wire that is missing.
