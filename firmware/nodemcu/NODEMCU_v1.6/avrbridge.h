// avrbridge.h — flash the Arduino Pro Mini over the air, through this board.
//
// ## The problem this solves
//
// The Pro Mini has no radio. Every change to it has meant carrying the board to a desk, finding
// a USB-serial adapter and unplugging it from the room. Meanwhile the NodeMCU sitting next to it
// has been OTA-updatable since v1.5 and is *already wired to the Arduino's serial port*.
//
// So: let this board be the USB-serial adapter. It has the wires already; all it was missing was
// a way to pulse RESET.
//
// ## Why avrdude does the work and this file does not
//
// The obvious design — receive a .hex over HTTP and speak STK500 to the bootloader — means
// writing a programmer, in C, on a device with 37 KB of free heap, and getting Intel-HEX parsing
// and page-write timing right with no way to debug it. The alternative is to be a *dumb pipe*:
// expose a TCP port, shuttle bytes to the serial line, and let the real avrdude on the laptop do
// all the protocol work. avrdude has supported `-P net:host:port` for years.
//
// That is what this is. It parses nothing, buffers no firmware image, and cannot be wrong about
// STK500 because it has never heard of it.
//
//     avrdude -c arduino -p atmega328p -P net:192.168.1.20:3333 -b 57600 -U flash:w:sketch.hex:i
//
// ## The reset pulse, and why it lands on DTR rather than RESET
//
// avrdude cannot toggle DTR through a TCP socket, so *this* side has to produce the reset. It
// fires on TCP connect, which is exactly the moment avrdude starts trying to sync — the
// bootloader window is ~1 s on a Pro Mini and that is comfortably enough.
//
// The wire goes to the **DTR pin on the 6-pin header, not RESET**, and that matters twice over.
// The Pro Mini already has a 100 nF capacitor between DTR and RESET, so the pulse shaping is
// done for us; and because a capacitor blocks DC, the ESP8266 pin never sees the 5 V that the
// board's 10 kΩ pull-up puts on the RESET node. **ESP8266 GPIOs are not 5 V tolerant** (3.6 V
// absolute maximum), so wiring to RESET directly without adding a cap would slowly cook the pin.
//
// The pin idles as INPUT rather than driven, for the same reason plus one more: if a USB-serial
// adapter is ever plugged into that header, a driven GPIO would fight its DTR line.
//
// ## What is deliberately not here
//
// **No authentication.** Consistent with the rest of this firmware, which has none, and with
// `daemon/src/integration/esp.rs`'s constraint 1 — this LAN is trusted by assumption and the
// daemon is the auth boundary. But note the bridge is a bigger prize than a relay toggle, so it
// **must be armed over HTTP before the TCP port opens** and it disarms itself again. An
// always-listening port that resets the Arduino on connect is a denial-of-service against the
// room's lights waiting to happen.

#ifndef AVRBRIDGE_H
#define AVRBRIDGE_H

// D2/GPIO4. Chosen because it is one of only two pins on this board with no boot-time role
// (the other, D1, is already the state-return line) and nothing else claims it. D7 was the
// other candidate and is deliberately left free: if SoftwareSerial cannot hold 57600 under
// WiFi load, the escape route is moving the Arduino link to the hardware UART via
// Serial.swap(), which needs GPIO13 (D7) and GPIO15 (D8).
#define AVR_DTR_PIN D2

// The Pro Mini's bootloader speed. 57600 is what the Arduino IDE uses by default for a
// 16 MHz ATmega328P Pro Mini. An older ATmega168 board would want 19200.
#define AVR_BRIDGE_BAUD 57600
#define AVR_BRIDGE_PORT 3333

// Armed-but-unused windows close on their own. Long enough for a person to arm it and then find
// their terminal, short enough that forgetting does not leave the port open all day.
#define AVR_BRIDGE_ARM_MS 300000UL

static WiFiServer avrBridgeServer(AVR_BRIDGE_PORT);
static WiFiClient avrBridgeClient;

// NO third SoftwareSerial instance, and this is the whole reason v1.6's first build crashed the
// board with an Exception the moment avrdude connected. EspSoftwareSerial does allow several
// instances, but a second one claiming a pin another instance has an ISR on does not survive
// `end()` cleanly — and `stateSerial` already owns D1.
//
// So the bridge does not create anything. It re-`begin()`s the two instances that are already
// wired to the Arduino at the bootloader's baud, uses `Serial2` for TX (its TX pin is D5, into
// the Arduino's RX) and `stateSerial` for RX (D1, from the Arduino's TX), and puts both back to
// 9600 afterwards. Fewer moving parts and no pin is ever owned twice.

static bool avrBridgeArmed = false;
static bool avrBridgeStreaming = false;
static unsigned long avrBridgeArmedAt = 0;
static uint32_t avrBridgeToArduino = 0;
static uint32_t avrBridgeToClient = 0;

// True while the Arduino's serial line belongs to the bridge rather than to us. Everything that
// normally talks to the Arduino has to stand down — a relay command or a state heartbeat
// arriving mid-upload is garbage to the bootloader.
inline bool avrBridgeBusy() { return avrBridgeStreaming; }

// One reset pulse. Safe to call at any time; see the header note on why it ends as INPUT.
static void avrPulseReset() {
  pinMode(AVR_DTR_PIN, OUTPUT);
  digitalWrite(AVR_DTR_PIN, HIGH);
  delayMicroseconds(200);
  // The falling edge is the reset. The capacitor turns it into a brief negative-going pulse on
  // RESET, and the board's 10k pull-up restores it in about a millisecond — far longer than the
  // ~2.5 us the AVR requires.
  digitalWrite(AVR_DTR_PIN, LOW);
  delay(10);
  digitalWrite(AVR_DTR_PIN, HIGH);
  delayMicroseconds(200);
  pinMode(AVR_DTR_PIN, INPUT);
}

static void avrBridgeStart() {
  // ── Getting the Arduino into its bootloader ────────────────────────────────
  //
  // Two mechanisms, tried in this order, because the first needs no hardware and the second
  // needs a part the board may not have.
  //
  // **1. Ask it.** ARDUINO_v1.6 answers `{"bootloader":1337}` by jumping into its own boot
  // section. This is the mechanism that actually works today: it travels down the serial line
  // that already exists, so it needs no reset wire at all. It must be sent at 9600, the baud the
  // *sketch* listens on, before anything switches to the bootloader's rate.
  //
  // **2. Pulse the reset line anyway.** Harmless if D2 is unwired, and ineffective on a 5 V Pro
  // Mini through the DTR capacitor (measured: it can only reach 1.7 V, above the reset
  // threshold — see GOTCHAS). Kept because it costs nothing and becomes the *better* path the
  // moment a transistor pull-down is fitted, at which point it works on an Arduino running any
  // firmware, including one whose sketch is too broken to answer a serial command. That is worth
  // having as a way back.
  Serial2.println("{\"bootloader\":1337}");
  Serial2.flush();
  delay(60);            // the sketch's ~20 ms drain plus room for the jump

  avrPulseReset();

  // Now switch both instances to the bootloader's rate.
  Serial2.begin(AVR_BRIDGE_BAUD);
  stateSerial.begin(AVR_BRIDGE_BAUD);
  avrBridgeStreaming = true;
  avrBridgeToArduino = 0;
  avrBridgeToClient = 0;
  addLog("SYS", "AVR bridge open");
}

static void avrBridgeStop() {
  Serial2.begin(9600);
  stateSerial.begin(9600);
  avrBridgeStreaming = false;
  // Ask the Arduino to report, so /api/state stops being stale the moment the bridge closes
  // rather than waiting out the 5 s heartbeat.
  Serial2.println("{\"getState\":1}");
  char msg[26];
  snprintf(msg, sizeof(msg), "AVR bridge closed");
  addLog("SYS", msg);
}

static void avrBridgeArm(bool on) {
  if (on) {
    if (!avrBridgeArmed) {
      avrBridgeServer.begin();
      avrBridgeServer.setNoDelay(true);
    }
    avrBridgeArmed = true;
    avrBridgeArmedAt = millis();
    addLog("SYS", "AVR bridge armed");
  } else {
    if (avrBridgeStreaming) {
      if (avrBridgeClient) avrBridgeClient.stop();
      avrBridgeStop();
    }
    if (avrBridgeArmed) avrBridgeServer.stop();
    avrBridgeArmed = false;
    addLog("SYS", "AVR bridge disarmed");
  }
}

// Called every loop pass. Cheap when disarmed.
static void avrBridgePoll() {
  if (!avrBridgeArmed) return;

  if (!avrBridgeStreaming && (millis() - avrBridgeArmedAt) > AVR_BRIDGE_ARM_MS) {
    avrBridgeArm(false);
    return;
  }

  if (!avrBridgeClient || !avrBridgeClient.connected()) {
    WiFiClient incoming = avrBridgeServer.available();
    if (incoming) {
      if (avrBridgeClient) avrBridgeClient.stop();
      avrBridgeClient = incoming;
      avrBridgeClient.setNoDelay(true);
      avrBridgeStart();          // pulses reset, so avrdude's sync lands in the boot window
    } else if (avrBridgeStreaming) {
      avrBridgeStop();           // the client went away
    }
    if (!avrBridgeStreaming) return;
  }

  // The pipe itself. Bounded per pass so one direction cannot starve the other, or the rest of
  // the loop — this board still has to answer HTTP and keep OTA alive while a flash is running.
  uint8_t buf[64];
  int n = 0;
  while (avrBridgeClient.available() && n < (int)sizeof(buf)) buf[n++] = avrBridgeClient.read();
  if (n > 0) { Serial2.write(buf, n); avrBridgeToArduino += n; }

  n = 0;
  while (stateSerial.available() && n < (int)sizeof(buf)) buf[n++] = stateSerial.read();
  if (n > 0) { avrBridgeClient.write(buf, n); avrBridgeToClient += n; }
}

#endif
