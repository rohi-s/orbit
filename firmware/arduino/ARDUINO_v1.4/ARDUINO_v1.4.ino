#include <ArduinoJson.h>
#include <Arduino.h>
#include <IRremote.hpp>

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
    getOptoState();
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

  updateShiftRegister();
  changeInterval();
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