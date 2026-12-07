// ARDUINO v1.6 — relay measurement no longer starves.
//
// v1.5 reported a false "all relays off" about 3% of the time. Measured on the real board by
// polling the NodeMCU's /api/state at 12 Hz for 28 s with the room untouched: 9 of 293 readings
// came back [0,0,0] while the truth was [1,0,1], each lasting 90-190 ms. It burst around a fan
// change, which is how it was noticed.
//
// The cause was here, not in the wiring or the optocouplers. optoStates[i] is not a level, it is
// "did I see a LOW pulse within the last OFF_THRESHOLD (100 ms)" -- the optocoupler pulses at
// twice mains frequency while the line is live. getOptoState() used to sit INSIDE the
// loopIntervalTime (50 ms) gate, so there were only two sampling opportunities per threshold
// window, and all three relays are tested against the same `now`. Starve the sampler by one
// extra cycle and every relay that was on flips to false together.
//
// Starving it was easy. A 96-byte state line at 9600 baud blocks ~33 ms once the AVR's 64-byte
// TX buffer fills; Serial.readStringUntil('\n') blocks for its default 1000 ms timeout if a
// line arrives without a terminator; an IR send blocks for tens of ms. A fan change does the
// first two in one cycle, which is why it bursts there.
//
// Two changes, both cheap:
//
//   1. getOptoState() is called on EVERY loop pass, outside the interval gate. It is three
//      digitalRead()s -- it was never worth rate-limiting, and at full loop speed the 100 ms
//      threshold has thousands of samples of margin instead of two.
//   2. Serial.setTimeout(20). readStringUntil() can no longer block for a second on a truncated
//      line. 20 ms is ~19 characters of wire time at 9600 baud, comfortably longer than the gap
//      between bytes of a real line and far shorter than the sampling threshold.
//
// OFF_THRESHOLD stays at 100 ms deliberately. It is the correct figure for the physics (5 mains
// half-cycles); it was never the problem, and raising it would have slowed genuine off-detection
// to hide a scheduling bug.
//
// The laptop also filters this defensively (daemon/src/integration/esp.rs) because the Arduino is
// flashed over USB by hand. That filter becomes redundant once this is flashed, and its
// suppressed-reading counter is how to tell: it should stop climbing.

#include <ArduinoJson.h>
#include <Arduino.h>
#include <IRremote.hpp>

// ── Entering our own bootloader on command, so this board can be flashed over the air ────────
//
// The NodeMCU next door has been OTA-updatable since v1.5 and is already wired to this board's
// serial port. NODEMCU_v1.6 turns that into a TCP-to-serial bridge so `avrdude -P net:...` can
// reach us. One piece was missing: something has to put this chip into its bootloader.
//
// **Why not a reset line.** The obvious answer is a wire from a NodeMCU GPIO to RESET, and it was
// tried and measured on 2026-08-23. It does not work on a **5 V** Pro Mini. Through the DTR
// header's 100 nF the ESP's 3.3 V swing can only pull RESET from 5 V down to
// `0 + (5.0 - 3.3) = 1.7 V`, and the ATmega328P's `V_RST` is specified as 0.2 VCC min / 0.9 VCC
// max — so a guaranteed reset needs below 1.0 V and 1.7 V sits in the indeterminate band. It did
// nothing, repeatably. No software can widen a 3.3 V swing, so that route needs a transistor.
//
// **Why a jump and not a watchdog reset.** The usual "reset into the bootloader" trick is
// `wdt_enable(WDTO_15MS); while(1);`. It is wrong here, and wrong in *both* directions depending
// on which bootloader this board carries. ATmegaBOOT built with `WATCHDOG_MODS` clears the
// watchdog and then does `if (!(ch & _BV(EXTRF))) app_start()` — it deliberately skips the
// bootloader unless the reset was *external*, so a watchdog reset would run straight past it.
// Built without `WATCHDOG_MODS` it never disables the watchdog at all, so a 15 ms timeout would
// re-fire before the ~1 s sync window elapsed: an infinite reset loop, recoverable only with an
// ISP programmer. Neither outcome is acceptable when the fallback costs a trip to the desk.
//
// Jumping into the bootloader sidesteps the `EXTRF` check entirely, because we are not resetting.
//
// **The failure mode is deliberately benign.** If avrdude never connects, the bootloader times
// out and jumps to 0x0000 — the reset vector — so crt0 re-runs, globals are re-initialised and
// the sketch starts normally. Nothing hangs. The visible cost is the same as any reset: the shift
// register goes back to its defaults, so the lights and fan switch off.
#include <avr/wdt.h>
#include <avr/interrupt.h>

// Byte address of the boot section, set by the BOOTSZ fuses. 0x7800 is a 2 KB boot section, which
// is what ATmegaBOOT (the Arduino IDE's "Pro or Pro Mini" default, uploading at 57600) uses. A
// board carrying optiboot has a 512-byte section starting at 0x7E00 instead. **The upload speed
// the IDE reports identifies which**: 57600 means ATmegaBOOT and this value is right; 115200
// means optiboot and this must become 0x7E00.
#define BOOTLOADER_BYTE_ADDR 0x7800UL

// Hand control to the bootloader. Never returns.
static void enterBootloader() {
  cli();
  // Leave nothing running that could interrupt a flash. The bootloader sets up its own USART, but
  // an armed timer interrupt vectoring through *our* table after it has started is a hang.
  TIMSK0 = 0;
  TIMSK1 = 0;
  TIMSK2 = 0;
  ADCSRA = 0;
  UCSR0B = 0;
  wdt_disable();
  MCUSR = 0;
  // avr-gcc function pointers hold WORD addresses, hence the halving. Getting this wrong jumps
  // into the middle of the boot section and hangs, which is why the constant above is expressed
  // in bytes and converted here exactly once.
  ((void (*)(void))(BOOTLOADER_BYTE_ADDR / 2))();
}

const int speed1Switch = A0;
const int speed2Switch = A1;
const int speed3Switch = A2;
const int speed4Switch = A3;

// Physical Override Button Configuration
const int buttonPin = A4;
bool lastButtonState = HIGH;
unsigned long lastButtonPress = 0;
const unsigned long buttonDebounce = 400;

// State Tracking Profiles (Volatile RAM)
bool hasSavedState = false;
int relayStateSave[8] = { 1, 1, 1, 1, 1, 1, 0, 0 };

const int DATA_PIN = 4;
const int LATCH_PIN = 3;
const int CLOCK_PIN = 2;

const int fairyLight1 = 5;
const int fairyLight2 = 6;

const int relayPOWER = 10;
const int nodePOWER = 11;

int lastSpeedLevel = -1;
int currentSpeedLevel = -1;

unsigned long lastDebounceTime = 0;
const unsigned long debounceDelay = 500;

int relayState[8] = { 1, 1, 1, 1, 1, 1, 0, 0 };

const int optoPins[3] = {7, 8, 9};
bool optoStates[3] = {false};
unsigned long lastLowTime[3] = {0};
const unsigned long OFF_THRESHOLD = 100;

bool wifiConnected = false;

// ── State reporting to the NodeMCU (v1.5) ────────────────────────────────────
//
// The NodeMCU has always been able to *send* commands here and never able to ask what the
// state actually is. Everything it exposed over HTTP was therefore a toggle, which cannot be
// made idempotent and cannot notice a light switched at the wall.
//
// This board already knows the truth: optoStates[] is read from the optocouplers, so it is the
// real line state, not a memory of the last command. It survives a wall-switch change, a power
// cut and a relay that failed to latch. All that was missing was saying so out loud.
//
// One JSON line on the hardware UART, on change plus a slow heartbeat. Deliberately hand-built
// with snprintf rather than ArduinoJson: this is a 2 KB SRAM part already using 42% of it, and a
// second JsonDocument for output would be spent on a string of known shape.
//
// Honesty about what is and is not measured, because the laptop reports it verbatim:
//   * relays 0-2 (lights)  -> MEASURED, from the optocouplers
//   * fan                  -> INTENDED, derived from relayState[3..5]; there is no fan feedback
//   * dim                  -> not reported at all; dim is an action here, not a state
bool lastReportedOpto[3] = { false, false, false };
int  lastReportedFan = -1;
unsigned long lastStateReport = 0;
const unsigned long STATE_HEARTBEAT_MS = 5000;

// Fan speed as encoded in the shift register by changeFanSpeed(). Active LOW: a 0 means that
// relay is energised. Returns -1 when the pattern is not one changeFanSpeed() produces, which
// happens after the physical knob is moved — better to say "unknown" than to guess.
int inferFanSpeed() {
  bool r3 = relayState[3] == 0;
  bool r4 = relayState[4] == 0;
  bool r5 = relayState[5] == 0;
  if (r3 && r4 && !r5) return 0;
  if (!r3 && r4 && !r5) return 1;
  if (r3 && !r4 && !r5) return 2;
  if (!r3 && !r4 && !r5) return 3;
  if (!r3 && !r4 && r5)  return 4;
  return -1;
}

// Emit the state line. `force` bypasses the change check, for the heartbeat and for a fresh
// request from the NodeMCU.
void reportState(bool force) {
  int fan = inferFanSpeed();
  bool changed = force
      || optoStates[0] != lastReportedOpto[0]
      || optoStates[1] != lastReportedOpto[1]
      || optoStates[2] != lastReportedOpto[2]
      || fan != lastReportedFan;
  if (!changed) return;

  for (int i = 0; i < 3; i++) lastReportedOpto[i] = optoStates[i];
  lastReportedFan = fan;
  lastStateReport = millis();

  // Compact on purpose: this shares a 9600 baud line with command traffic, and a heartbeat
  // every 5 s should not be the thing that delays a relay command.
  char line[96];
  snprintf(line, sizeof(line),
           "{\"st\":{\"src\":\"measured\",\"relays\":[%d,%d,%d],\"fan\":%d,"
           "\"fan_src\":\"intended\",\"up\":%lu}}",
           optoStates[0] ? 1 : 0,
           optoStates[1] ? 1 : 0,
           optoStates[2] ? 1 : 0,
           fan,
           millis() / 1000UL);
  Serial.println(line);
}

const int powerLED = 13;
const unsigned long glowDuration = 150;
unsigned long offDuration = 2000;

unsigned long previousMillis = 0;
long interval = 500;
long temporaryInterval = 50;
long temporaryIntervalLimit = 500;
unsigned long intervalChangeTime = 0;
bool isIntervalChanged = false;

const int IR_SEND_PIN = A5;
const int NUM_BUTTONS = 12;
const int CODES_PER_BUTTON = 3;

uint32_t irCodes[NUM_BUTTONS][CODES_PER_BUTTON] = {
  {0x73808C, 0x778088, 0x7B8084}, // Button 0 - POWER
  {0x17E088, 0x1BE084, 0x13E08C}, // Button 1 - SWEEP
  {0xE71088, 0xEB1084, 0xE3108C}, // Button 2 - TURBO
  {0xA75088, 0xAB5084, 0xA3508C}, // Button 3 - TEMP +
  {0x47B088, 0x4BB084, 0x43B08C}, // Button 4 - TEMP -
  {0x27D088, 0x2BD084, 0x23D08C}, // Button 5 - TIMER
  {0xC73088, 0xCB3084, 0xC3308C}, // Button 6 - COOL
  {0x877088, 0x8B7084, 0x83708C}, // Button 7 - DRY
  {0xBF084, 0x3F08C, 0x7F088},    // Button 8 - FAN
  {0xF30884, 0xFD088C, 0xFB0888}, // Button 9 - FAN SPEED
  {0x738884, 0x7D888C, 0x7B8888}, // Button 10 - SLEEP
  {0x33C884, 0x3DC88C, 0x3BC888}, // Button 11 - ENERGY SAVING
};

int codeIndex[NUM_BUTTONS] = {0};

unsigned long lastLoopExecution = 0;
const unsigned long loopIntervalTime = 50;

int fairyState = 0;        
int currentBrightness = 0; 
unsigned long lastFairyUpdate = 0;
const unsigned long fairyFadeInterval = 15; 

unsigned long lastWakeTime = 0;
const unsigned long LISTENING_TIMEOUT = 7000; 

void setup() {
  Serial.begin(9600);
  // Without this, readStringUntil() below blocks for a full second on a line that arrives
  // without its newline -- ten times the optocoupler threshold, which is how a lost byte used
  // to turn into a false "everything is off".
  Serial.setTimeout(20);
  IrSender.begin(IR_SEND_PIN);

  pinMode(buttonPin, INPUT_PULLUP);

  pinMode(DATA_PIN, OUTPUT);
  pinMode(CLOCK_PIN, OUTPUT);
  pinMode(LATCH_PIN, OUTPUT);

  pinMode(fairyLight1, OUTPUT);
  pinMode(fairyLight2, OUTPUT);

  pinMode(powerLED, OUTPUT);
  pinMode(relayPOWER, OUTPUT);
  pinMode(nodePOWER, OUTPUT);

  digitalWrite(relayPOWER, LOW);
  digitalWrite(nodePOWER, LOW);

  pinMode(speed1Switch, INPUT_PULLUP);
  pinMode(speed2Switch, INPUT_PULLUP);
  pinMode(speed3Switch, INPUT_PULLUP);
  pinMode(speed4Switch, INPUT_PULLUP);

  for (int i = 0; i < 3; i++) {
    pinMode(optoPins[i], INPUT_PULLUP);
  }

  digitalWrite(LATCH_PIN, LOW);
  for (int i = 7; i >= 0; i--) {
    digitalWrite(DATA_PIN, HIGH);
    digitalWrite(CLOCK_PIN, HIGH);
    digitalWrite(CLOCK_PIN, LOW);
  }
  digitalWrite(LATCH_PIN, HIGH);

  digitalWrite(powerLED, HIGH);
  digitalWrite(relayPOWER, HIGH);
  digitalWrite(nodePOWER, HIGH);
}

void loop() {
  unsigned long currentTimingMillis = millis();

  renderVoiceIndicator();

  // Sampled every pass, not on the 50 ms cadence below. optoStates[] is a "seen a pulse
  // within OFF_THRESHOLD" detector, so the sampling rate IS the accuracy -- see the header
  // note. Three digitalRead()s per pass is nothing next to being wrong 3% of the time.
  getOptoState();

  if (currentTimingMillis - lastLoopExecution >= loopIntervalTime) {
    lastLoopExecution = currentTimingMillis;

    if (fairyState == 2 && (currentTimingMillis - lastWakeTime >= LISTENING_TIMEOUT)) {
      fairyState = 0; 
    }

    bool currentButtonState = digitalRead(buttonPin);
    if (lastButtonState == HIGH && currentButtonState == LOW) {
      if (currentTimingMillis - lastButtonPress > buttonDebounce) {
        lastButtonPress = currentTimingMillis;

        bool anyOn = optoStates[0] || optoStates[1] || optoStates[2];
        
        if (hasSavedState) {
          for (int i = 0; i < 8; i++) relayState[i] = relayStateSave[i];
          hasSavedState = false;
        } 
        else {
          if (anyOn) {
            for (int i = 0; i < 8; i++) relayStateSave[i] = relayState[i];
            hasSavedState = true;
            dimPower(); 
            clearSpeed(); 
          } 
          else {
            if (!optoStates[0]) relayState[0] = !relayState[0]; 
            if (!optoStates[2]) relayState[2] = !relayState[2]; 
            changeFanSpeed(2); 
          }
        }
        updateShiftRegister();
      }
    }
    lastButtonState = currentButtonState;

    if (Serial.available() > 0) {
      String jsonString = Serial.readStringUntil('\n');
      processJsonData(jsonString);
    }

    handleFanKnob();
    // Change-driven, with a slow heartbeat so the NodeMCU can tell 'unchanged' from
    // 'this board stopped talking'. reportState() decides which; this just offers it
    // the chance every cycle.
    reportState(millis() - lastStateReport >= STATE_HEARTBEAT_MS);
    handleUpdateShift();

    if (wifiConnected) {
      handlePowerLED();
    } else {
      digitalWrite(powerLED, HIGH);
    }
  }
}

void renderVoiceIndicator() {
  unsigned long now = millis();
  if (now - lastFairyUpdate >= fairyFadeInterval) {
    lastFairyUpdate = now;

    if (fairyState == 2) {
      static float angle = 0;
      angle += 0.05; 
      if (angle > 360) angle = 0;
      
      currentBrightness = 20 + (int)(117.5 * (1.0 + sin(angle)));
      analogWrite(fairyLight1, currentBrightness);
      analogWrite(fairyLight2, currentBrightness);
    } 
    else {
      if (currentBrightness > 0) {
        currentBrightness -= 6; 
        if (currentBrightness < 0) currentBrightness = 0;
        analogWrite(fairyLight1, currentBrightness);
        analogWrite(fairyLight2, currentBrightness);
      } else {
        digitalWrite(fairyLight1, LOW);
        digitalWrite(fairyLight2, LOW);
      }
    }
  }
}

void advanceCodeIndex(int button) {
  if (button < 0 || button >= NUM_BUTTONS) return;
  codeIndex[button]++;
  if (codeIndex[button] >= CODES_PER_BUTTON) {
    codeIndex[button] = 0;
  }
}

void sendIRCode(int button) {
  if (button < 0 || button >= NUM_BUTTONS) return;
  uint32_t codeToSend = irCodes[button][codeIndex[button]];

  IrSender.sendPulseDistanceWidth(
    38, 8400, 4100, 550, 1550, 550, 500,
    codeToSend, 24, PROTOCOL_IS_LSB_FIRST, 167.65, 3
  );
  advanceCodeIndex(button);
}

void handleUpdateShift() {
  unsigned long currentMillisForUpdate = millis();
  if (isIntervalChanged && (currentMillisForUpdate - intervalChangeTime >= temporaryIntervalLimit)) {
    interval = 500;
    isIntervalChanged = false;
  }
  if (currentMillisForUpdate - previousMillis >= interval) {
    previousMillis = currentMillisForUpdate;
    updateShiftRegister();
  }
}

void changeInterval() {
  interval = temporaryInterval;
  intervalChangeTime = millis();
  isIntervalChanged = true;
}

void handlePowerLED() {
  static int ledState = 0;
  static unsigned long currentStepTime = 0;
  unsigned long currentTime = millis();

  switch (ledState) {
    case 0:
      if (currentTime - currentStepTime >= offDuration) {
        digitalWrite(powerLED, HIGH);
        currentStepTime = currentTime;
        ledState = 1;
      }
      break;
    case 1:
      if (currentTime - currentStepTime >= glowDuration) {
        digitalWrite(powerLED, LOW);
        currentStepTime = currentTime;
        ledState = 2;
      }
      break;
    case 2:
      if (currentTime - currentStepTime >= 50) {
        digitalWrite(powerLED, HIGH);
        currentStepTime = currentTime;
        ledState = 3;
      }
      break;
    case 3:
      if (currentTime - currentStepTime >= glowDuration) {
        digitalWrite(powerLED, LOW);
        currentStepTime = currentTime;
        ledState = 0;
      }
      break;
  }
}

void dimPower() {
  for (int i = 0; i < 3; i++) {
    if (optoStates[i]) {
      relayState[i] = !relayState[i];
    }
  }
}

void dimLight() {
  for (int i = 0; i < 2; i++) {
    if (optoStates[i]) {
      relayState[i] = !relayState[i];
    }
  }
}

void unDimPower() {
  if (!optoStates[0]) relayState[0] = !relayState[0];
  if (!optoStates[2]) relayState[2] = !relayState[2];
}

void getOptoState() {
  unsigned long now = millis();
  for (int i = 0; i < 3; i++) {
    if (digitalRead(optoPins[i]) == LOW) {
      lastLowTime[i] = now;
    }
    if (now - lastLowTime[i] > OFF_THRESHOLD) {
      optoStates[i] = false;
    } else {
      optoStates[i] = true;
    }
  }
}

void processJsonData(String jsonString) {
  StaticJsonDocument<128> jsonDoc;
  DeserializationError error = deserializeJson(jsonDoc, jsonString);

  if (error) return;

  JsonObject obj = jsonDoc.as<JsonObject>();
  JsonPair kv = *obj.begin();
  String key = kv.key().c_str();
  int value = kv.value();

  if (key == "fairyState") {
    fairyState = value;
    if (fairyState == 2) {
      lastWakeTime = millis();
    }
  }
  else if (key == "toToggle") {
    value--;
    if (value < 3) relayState[value] = !relayState[value];
  }
  else if (key == "dim") {
    if (value == 0) dimPower();
    else if (value == 1) dimLight();
    else if (value == 2) unDimPower();
  }
  else if (key == "fanSpeed") {
    if (value < 5) changeFanSpeed(value);
  }
  else if (key == "OFF") {
    if (value < 3 && optoStates[value]) relayState[value] = !relayState[value];
  }
  else if (key == "ACcontrol") {
    if (value < 12) sendIRCode(value);
  }
  else if (key == "ACremote") {
    if (value < 12) advanceCodeIndex(value);
  }
  else if (key == "ON") {
    if (value < 3 && !optoStates[value]) relayState[value] = !relayState[value];
  }
  else if (key == "connection") {
    if (value == 2) wifiConnected = true;
    else if (value == 1) wifiConnected = false;
  }
  else if (key == "bootloader") {
    // Guarded by a magic value rather than accepting any truthy number: this hands the board to a
    // flasher and switches the room's lights off on the way, so a stray or corrupted serial line
    // must not be able to trigger it by accident. 1337 is arbitrary and only has to be unlikely.
    if (value == 1337) {
      Serial.println(F("{\"bootloader\":\"entering\"}"));
      Serial.flush();
      delay(20);          // let the line drain before the USART is torn down
      enterBootloader();  // never returns
    }
    return;
  }
  else if (key == "getState") {
    // The NodeMCU asking outright, e.g. because it just booted and has nothing cached.
    // Answered below by the forced report; no relay work to do.
    updateShiftRegister();
    reportState(true);
    return;
  }

  updateShiftRegister();
  changeInterval();

  // Report straight after acting rather than waiting for the next poll: the optocouplers need a
  // moment to settle after a relay moves, so this reports the *pre-settle* value and the
  // change-detector in loop() corrects it within one cycle. Sending both is cheap and means a
  // command's effect shows up immediately in the common case.
  reportState(true);
}

void updateShiftRegister() {
  digitalWrite(LATCH_PIN, LOW);
  for (int i = 7; i >= 0; i--) {
    digitalWrite(DATA_PIN, relayState[i]);
    digitalWrite(CLOCK_PIN, HIGH);
    digitalWrite(CLOCK_PIN, LOW);
  }
  digitalWrite(LATCH_PIN, HIGH);
}

void handleFanKnob() {
  static int lastReadingS1 = HIGH;
  static int lastReadingS2 = HIGH;
  static int lastReadingS3 = HIGH;
  static int lastReadingS4 = HIGH;

  int s1 = digitalRead(speed1Switch);
  int s2 = digitalRead(speed2Switch);
  int s3 = digitalRead(speed3Switch);
  int s4 = digitalRead(speed4Switch);

  if (s1 != lastReadingS1 || s2 != lastReadingS2 || s3 != lastReadingS3 || s4 != lastReadingS4) {
    lastDebounceTime = millis();
    lastReadingS1 = s1; lastReadingS2 = s2; lastReadingS3 = s3; lastReadingS4 = s4;
  }

  if (millis() - lastDebounceTime > debounceDelay) {
    if (s1 == LOW) currentSpeedLevel = 1;
    else if (s4 == LOW) currentSpeedLevel = 4;
    else if (s2 == LOW && s3 == LOW) currentSpeedLevel = 3;
    else if (s2 == LOW && s3 == HIGH) currentSpeedLevel = 2;
    else currentSpeedLevel = 0;

    if (currentSpeedLevel != lastSpeedLevel) {
      lastSpeedLevel = currentSpeedLevel;
      changeFanSpeed(currentSpeedLevel);
    }
  }
}

// RESTORED: Speed 3 intentionally runs clearSpeed() and sets no winding pins (matching hardware design)
void changeFanSpeed(int speed) {
  clearSpeed();
  if (speed == 0) { relayState[3] = 0; relayState[4] = 0; }
  else if (speed == 1) { relayState[4] = 0; }
  else if (speed == 2) { relayState[3] = 0; }
  else if (speed == 3) { /* Intentionally empty */ } 
  else if (speed == 4) { relayState[5] = 0; }
  
  updateShiftRegister();
  changeInterval();
}

void clearSpeed() {
  relayState[3] = 1;
  relayState[4] = 1;
  relayState[5] = 1;
  updateShiftRegister();
}