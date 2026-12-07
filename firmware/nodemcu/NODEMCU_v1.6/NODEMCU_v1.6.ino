// ─────────────────────────────────────────────────────────────────────────────
// IR RECEIVE — DISABLED (v1.5)
//
// Set to 1 to bring it back. Everything it touched is guarded by this one symbol.
//
// Why it is off: the receiver is not used in practice, and it was actively harmful. Measured on the
// real device, it filled 13 of the 14 log slots with "Noise rejected" inside a single minute,
// pushing genuine events out of the only diagnostic surface this board has. Something in the room
// emits enough infrared to keep it busy permanently.
//
// What is genuinely lost, so the decision is reversible on purpose:
//
//   * `{"ACremote":n}` is no longer sent when the PHYSICAL AC handset is pressed. That message
//     exists to keep the AC's rolling-code index in step with the real remote. So if the physical
//     handset is ever used again, the index can drift and /ACcontrol may send a code the AC
//     ignores. Sending AC commands from Orbit or the web UI is unaffected — those go through
//     `{"ACcontrol":n}`, which advances the index itself.
//   * D7 (GPIO13) is freed.
//
// IR *sending* is unaffected. That lives on the Arduino (IR_SEND_PIN = A5), not here.
// ─────────────────────────────────────────────────────────────────────────────
#define IR_RECEIVE_ENABLED 0

#if __has_include("secrets.h")
#include "secrets.h"
#else
#error "secrets.h is missing: copy secrets.h.example to secrets.h and set OTA_PASSWORD"
#endif
#include <ESP8266WiFi.h>
#include <ESP8266WebServer.h>
#include <ESP8266mDNS.h>
#include <ArduinoOTA.h>
#include <SoftwareSerial.h>
#if IR_RECEIVE_ENABLED
#include <IRremoteESP8266.h>
#include <IRrecv.h>
#include <IRutils.h>
#endif
#include <WiFiUdp.h>
#include <NTPClient.h>
#include <EEPROM.h>

// =========================================================================
// EXPLICIT FUNCTION PROTOTYPES (Fixes the 'not declared in this scope' bug)
// =========================================================================
void saveAlarms();
void loadAlarms();
void sendWakeOnLan(const char* macStr);
void checkAlarms();
void setupOTA();
void handleRelayToggle();
void handleFanSpeed();
void handleDim();
void handleACcontrol();
void handleWakeSystem();
void handleGetAlarms();
void handleSaveAlarm();
void handleVC();
void handleVCCommand(byte cmd);
#if IR_RECEIVE_ENABLED
void handleIRcodes();
#endif
void handleClearAlarms();
void handleClearAlarm();
void handleStatus();
void clearAllAlarms();
void clearAlarm(int id);
void pokeStrip(const char* query);
void runAction(uint8_t action);
void enqueueAction(uint8_t action);
void processActionQueue();
void handleSetStagger();
void handleState();
void handleSetRelay();
void pollArduinoState();
void requestArduinoState();
void addLog(const char* src, const char* msg);
void handleAvrReset();
void handleAvrBridge();
bool guard();
int findButtonByCode(uint32_t code);

// Environment Configurations
const char* ssid = WIFI_SSID;      // from secrets.h (gitignored)
const char* password = WIFI_PASSWORD;  // from secrets.h (gitignored)
#if IR_RECEIVE_ENABLED
const uint16_t recv_pin = D7;
IRrecv irrecv(recv_pin);
decode_results results;
#endif

unsigned long lastIRTime = 0;
uint32_t lastCode = 0;
const uint16_t irDebounce = 500;

// Voice Assistant Tracking Variables
bool voiceListening = false;
unsigned long voiceListeningStart = 0;

// Wake-on-LAN Targets
const char* targetMac = "de:ad:be:ef:00:09"; 
IPAddress broadcastIP(192, 168, 1, 255);
// Network Hardware Parameters
IPAddress local_IP(192, 168, 1, 111);
IPAddress gateway(192, 168, 1, 1);
IPAddress subnet(255, 255, 255, 0);
IPAddress dns(8, 8, 8, 8);

unsigned long lastWiFiCheck = 0;
const unsigned long wifiCheckInterval = 10000;
bool wasConnected = false;
ESP8266WebServer server(80);
WiFiUDP udpClient;
WiFiUDP ntpUDP;

// NTP Throttling / Sync Gate
unsigned long lastNTPUpdateTime = 0;
bool timeSynced = false;          // Alarms are frozen until real wall-clock time exists
const unsigned long ntpRetryInterval = 15000;   // Aggressive retry while unsynced
const unsigned long ntpUpdateInterval = 300000; // Relaxed re-sync once locked
const unsigned long MIN_VALID_EPOCH = 1767225600UL; // 2026-01-01, rejects the 1970 fallback clock

const uint8_t MAX_ACTIONS = 4; // Actions a single schedule may chain

// EEPROM layout signature. Any foreign flash image (e.g. a WLED install) leaves
// arbitrary bytes here; without this guard those bytes load as live alarms.
// Magic bumped to 0xA51D for the multi-action slot layout: an old-format table would
// otherwise be read with the wrong stride and produce nonsense schedules.
const uint16_t EEPROM_MAGIC = 0xA51D;
const int EEPROM_ADDR_MAGIC   = 0;   // 2 bytes
const int EEPROM_ADDR_STAGGER = 2;   // 1 byte, deciseconds between chained actions
const int EEPROM_ADDR_BOOTS   = 4;   // 2 bytes, persistent boot counter
const int EEPROM_ADDR_ALARMS  = 8;   // 10 slots x 10 bytes = 100
const int ALARM_RECORD_SIZE   = 6 + MAX_ACTIONS;

// Chained actions are spaced out rather than fired together - several relays latching
// on the same millisecond is a real inrush/brownout risk on a shared supply.
uint8_t staggerDs = 15;              // deciseconds (1.5s default), 1-50
uint16_t bootCount = 0;
String resetReason = "";

// Pending action queue. Runs from loop() so the stagger never blocks OTA or the
// web server the way a delay() would.
const int QUEUE_SIZE = 12;
uint8_t actQueue[QUEUE_SIZE];
int qHead = 0, qCount = 0;
unsigned long nextActionAt = 0;

// VC-02 serial frame reassembly state
bool vcHeaderSeen = false;
unsigned long vcHeaderTime = 0;
const unsigned long vcFrameTimeout = 150;
const byte VC_HEADER = 0x20;

NTPClient timeClient(ntpUDP, "pool.ntp.org", 19800, 60000); // IST Offset (+5:30)

SoftwareSerial Serial2(D6, D5); // RX, TX

// ── Arduino state channel (v1.5) ─────────────────────────────────────────────
//
// A SECOND, receive-only serial, because D6 is already taken. Serial2's RX is where the VC-02
// voice module speaks, and handleVC() treats the byte after 0x20 as a command — so putting the
// Arduino's chatter on that line would not merely interleave, it would occasionally execute
// relay commands out of thin air.
//
// D1 (GPIO5) is the right pin and most of the alternatives are not:
//   D0 (GPIO16) has no interrupt capability, so SoftwareSerial RX cannot work on it at all.
//   D8 (GPIO15) must be LOW at boot; a UART line idles HIGH and would stop the ESP booting.
//   D3 (GPIO0) and D4 (GPIO2) are boot-mode pins, and GPIO2 is also driven by the boot ROM.
// D1 and D2 are the only pins with no boot-time role. Nothing here uses I2C, so both are free.
//
// EspSoftwareSerial 8.0.1 states several instances may be active at once, which is what makes a
// second receiver alongside the VC-02 legitimate. Both are 9600 baud and low traffic.
SoftwareSerial stateSerial(D1, -1);  // RX only; -1 means no TX pin is claimed

// Cached state from the Arduino. Everything here is "what the Arduino last said", never a guess.
bool  relayMeasured[3] = { false, false, false };
int   arduinoFan = -1;              // -1 = the Arduino could not infer it
unsigned long lastStateRx = 0;      // 0 = nothing has ever arrived
char  stateLine[128];
uint8_t stateLineLen = 0;
// Three missed heartbeats. The Arduino sends every 5 s, so this distinguishes "quiet" from
// "the wire is not connected" or "that board has stopped".
const unsigned long STATE_STALE_MS = 16000;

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

struct AlarmSlot {
  bool enabled;
  uint8_t hour;
  uint8_t minute;
  uint8_t days;
  bool oneTime;
  uint8_t count;                  // How many entries of actions[] are in use
  uint8_t actions[MAX_ACTIONS];
};
AlarmSlot alarms[10];
int lastCheckedMinute = -1;

// Highest valid action id. Actions 0-4 keep their original meaning so previously
// saved schedules survive; 5-14 are the OFF / scene / fan-speed additions;
// 15-26 map onto the 12 AC remote buttons; 27-28 drive the LED strip on the other board.
const uint8_t MAX_ACTION = 28;
const uint8_t ACTION_AC_BASE = 15;

// Last id that means "an AC remote button". Previously the AC branch was bounded by
// MAX_ACTION, which was the same number — so raising MAX_ACTION to make room for the strip
// actions would silently have turned action 27 into AC button 12, which does not exist.
// Bounding the AC range by its own size instead makes the two independent.
const uint8_t ACTION_AC_LAST = ACTION_AC_BASE + NUM_BUTTONS - 1;   // 26

// ── Strip actions (27, 28) ───────────────────────────────────────────────────
//
// The LED strip is on the ESP32-C3, not this board, so these are HTTP requests rather than
// serial lines to the Arduino. They exist so a **sunrise alarm works with the laptop asleep
// and the phone face down**: this board already has NTP and a ten-slot schedule table that
// have been running for months, and the C3 already has the ramp as an effect. Neither needed
// anything new; they only needed to be introduced to each other.
//
// `/win` rather than `/json/state`: it is a GET with query parameters, so it needs no JSON
// writer here, and api.h on the C3 documents it as answering "in milliseconds" — which is the
// difference between a schedule action and a stalled loop().
const char* STRIP_HOST = "192.168.1.30";

// **SX=0, and this is not a detail.** `fxSunrise` computes its duration as
// `900000 / (1 + sx / 16)`, so the fifteen minutes only happen at sx = 0. Its own comment
// claims "at sx=128 it is ~15 minutes"; at 128 the divisor is 9 and the whole dawn is over in
// 100 seconds. Left at the default the alarm would look like a glitch rather than a sunrise.
// The comment in effects.h is wrong; the arithmetic is what ships.
const char* STRIP_SUNRISE_QUERY = "/win&FX=102&SX=0&A=255&T=1";
const char* STRIP_OFF_QUERY     = "/win&T=0";

// Per-slot fire bookkeeping (RAM only). Lets an alarm survive a skipped minute
// without ever firing twice for the same scheduled instant.
int alarmFiredDay[10];
int alarmFiredMin[10];

// Rolling activity log surfaced at /api/status, so a stray relay flip can be traced
// to its actual source (web / voice / IR / schedule) instead of guessed at.
struct LogEntry {
  char t[6];
  char s[5];
  char m[26];
};
const int LOG_SIZE = 14;
#if IR_RECEIVE_ENABLED
// IR noise coalescing — see handleIRcodes(). One slot per minute rather than all fourteen.
// Retained for the case where IR is switched back on: without it the log is unusable.
unsigned int noiseCount = 0;
unsigned long lastNoiseLog = 0;
const unsigned long NOISE_LOG_INTERVAL_MS = 60000;
#endif
LogEntry eventLog[LOG_SIZE];
int logCount = 0;
int logNext = 0;

// =========================================================================
// ASYNC WEB UI DATA LAYER LITERAL
// =========================================================================
#include "webpage.h"
#include "avrbridge.h"

void saveAlarms() {
  EEPROM.write(EEPROM_ADDR_MAGIC, (byte)(EEPROM_MAGIC & 0xFF));
  EEPROM.write(EEPROM_ADDR_MAGIC + 1, (byte)(EEPROM_MAGIC >> 8));
  EEPROM.write(EEPROM_ADDR_STAGGER, staggerDs);

  int addr = EEPROM_ADDR_ALARMS;
  for (int i = 0; i < 10; i++) {
    EEPROM.write(addr++, alarms[i].enabled ? 1 : 0);
    EEPROM.write(addr++, alarms[i].hour);
    EEPROM.write(addr++, alarms[i].minute);
    EEPROM.write(addr++, alarms[i].days);
    EEPROM.write(addr++, alarms[i].oneTime ? 1 : 0);
    EEPROM.write(addr++, alarms[i].count);
    for (int k = 0; k < MAX_ACTIONS; k++) EEPROM.write(addr++, alarms[i].actions[k]);
  }
  EEPROM.commit();
}

void addLog(const char* src, const char* msg) {
  LogEntry &e = eventLog[logNext];
  if (timeSynced) {
    snprintf(e.t, sizeof(e.t), "%02d:%02d", timeClient.getHours(), timeClient.getMinutes());
  } else {
    strncpy(e.t, "--:--", sizeof(e.t));
  }
  e.t[sizeof(e.t) - 1] = 0;
  strncpy(e.s, src, sizeof(e.s) - 1); e.s[sizeof(e.s) - 1] = 0;
  strncpy(e.m, msg, sizeof(e.m) - 1); e.m[sizeof(e.m) - 1] = 0;

  logNext = (logNext + 1) % LOG_SIZE;
  if (logCount < LOG_SIZE) logCount++;
  Serial.printf("[%s] %-4s %s\n", e.t, e.s, e.m);
}

// Every state-changing endpoint here is a GET, so a page open in any browser on this
// network - or a DNS-rebinding attack from the internet - could fire relay commands
// blind. Requiring the Host header to name this device by IP or an mDNS .local name
// blocks that, while leaving normal LAN access untouched.
bool guard() {
  String h = server.hostHeader();
  if (h.length() == 0) return true;

  int colon = h.indexOf(':');
  if (colon >= 0) h = h.substring(0, colon);
  h.toLowerCase();

  bool ipLiteral = true;
  bool hasDot = false;
  for (unsigned int i = 0; i < h.length(); i++) {
    if (h[i] == '.') hasDot = true;
    if (!isDigit(h[i]) && h[i] != '.') ipLiteral = false;
  }

  // A rebinding attacker must use a domain they own, which is always multi-label
  // (evil.example.com). Bare single-label names like "esp8266" or a router-assigned
  // hostname cannot be one, so rejecting them only locked out legitimate access.
  if (ipLiteral || !hasDot || h.endsWith(".local")) return true;

  addLog("SEC", "Bad Host blocked");
  server.send(403, "text/plain", "Forbidden");
  return false;
}

// Single dispatch point for scheduled actions. 0-4 are the original set; the rest add
// the OFF direction and fan speeds, which the schedule UI previously could not reach.
// Fire a GET at the strip and walk away.
//
// **Deliberately does not read the response.** This runs from `processActionQueue()` in
// loop(), which is the one place this firmware must never block: the note on the action queue
// says the stagger runs there precisely "so the stagger never blocks OTA or the web server the
// way delay() would". Waiting for the C3 to answer would hand that property back. We do not
// need the answer either — nothing here can usefully react to a failed sunrise, and the next
// schedule is not owed an apology.
//
// A 200 ms connect budget on a LAN where the other board answers in single-digit milliseconds.
// If it is asleep or has moved address, this costs one fifth of a second once and gives up.
void pokeStrip(const char* query) {
  WiFiClient client;
  client.setTimeout(200);
  if (!client.connect(STRIP_HOST, 80)) {
    addLog("STRIP", "unreachable");
    return;
  }
  // HTTP/1.0 with an explicit Connection: close, so the far end does not hold the socket open
  // waiting for a second request that is never coming.
  client.print(String("GET ") + query + " HTTP/1.0\r\nHost: " + STRIP_HOST +
               "\r\nConnection: close\r\n\r\n");
  client.stop();
  addLog("STRIP", "poked");
}

void runAction(uint8_t action) {
  switch (action) {
    case 0:  sendWakeOnLan(targetMac); break;
    case 1:  Serial2.println("{\"ON\":0}"); break;
    case 2:  Serial2.println("{\"ON\":1}"); break;
    case 3:  Serial2.println("{\"ON\":2}"); break;
    case 4:  Serial2.println("{\"dim\":0}"); break;
    case 5:  Serial2.println("{\"OFF\":0}"); break;
    case 6:  Serial2.println("{\"OFF\":1}"); break;
    case 7:  Serial2.println("{\"OFF\":2}"); break;
    case 8:  Serial2.println("{\"dim\":1}"); break;
    case 9:  Serial2.println("{\"dim\":2}"); break;
    case 10: Serial2.println("{\"fanSpeed\":0}"); break;
    case 11: Serial2.println("{\"fanSpeed\":1}"); break;
    case 12: Serial2.println("{\"fanSpeed\":2}"); break;
    case 13: Serial2.println("{\"fanSpeed\":3}"); break;
    case 14: Serial2.println("{\"fanSpeed\":4}"); break;
    // The strip lives on the other board; see STRIP_HOST above.
    case 27: pokeStrip(STRIP_SUNRISE_QUERY); break;
    case 28: pokeStrip(STRIP_OFF_QUERY); break;
    default:
      // 15..26 are the AC remote buttons 0..11. Routed through the same
      // {"ACcontrol":n} path the web and voice handlers use, so the Arduino keeps
      // its rolling-code index in step with the real handset.
      //
      // Bounded by ACTION_AC_LAST, not MAX_ACTION: those were equal until the strip actions
      // were added, and leaving MAX_ACTION here would have made every future action id an
      // imaginary AC button.
      if (action >= ACTION_AC_BASE && action <= ACTION_AC_LAST) {
        Serial2.println("{\"ACcontrol\":" + String(action - ACTION_AC_BASE) + "}");
      }
      break;
  }
}

void clearAlarm(int id) {
  alarms[id].enabled = false;
  alarms[id].hour = 0;
  alarms[id].minute = 0;
  alarms[id].days = 0;
  alarms[id].oneTime = false;
  alarms[id].count = 1;
  for (int k = 0; k < MAX_ACTIONS; k++) alarms[id].actions[k] = 0;
  alarmFiredDay[id] = -1;
  alarmFiredMin[id] = -1;
}

void enqueueAction(uint8_t action) {
  if (qCount >= QUEUE_SIZE) {
    addLog("SCHD", "Queue full, dropped");
    return;
  }
  actQueue[(qHead + qCount) % QUEUE_SIZE] = action;
  qCount++;
}

// One action per pass, never closer together than the configured stagger. Spacing is
// enforced from the moment an action actually runs, so even if the loop stalls the
// queue drains paced rather than dumping everything at once.
void processActionQueue() {
  // The Arduino's serial line belongs to avrdude while a flash is in flight, and a relay
  // command arriving mid-upload is garbage to the bootloader. Actions are *held*, not dropped:
  // qCount is untouched, so a schedule that fires during a flash runs when the bridge closes.
  if (avrBridgeBusy()) return;
  if (qCount == 0) return;
  unsigned long now = millis();
  if ((long)(now - nextActionAt) < 0) return;

  uint8_t action = actQueue[qHead];
  qHead = (qHead + 1) % QUEUE_SIZE;
  qCount--;

  runAction(action);
  nextActionAt = now + (unsigned long)staggerDs * 100UL;
}

void clearAllAlarms() {
  for (int i = 0; i < 10; i++) clearAlarm(i);
}

void loadAlarms() {
  uint16_t magic = EEPROM.read(EEPROM_ADDR_MAGIC) | ((uint16_t)EEPROM.read(EEPROM_ADDR_MAGIC + 1) << 8);

  // No valid signature => the EEPROM region holds leftovers from another firmware
  // (or a virgin chip). Treat every byte as untrusted and start from a blank table
  // instead of resurrecting garbage as enabled schedules.
  if (magic != EEPROM_MAGIC) {
    Serial.println("EEPROM signature missing - wiping stale alarm region");
    clearAllAlarms();
    staggerDs = 15;
    saveAlarms();
    return;
  }

  staggerDs = EEPROM.read(EEPROM_ADDR_STAGGER);
  if (staggerDs < 1 || staggerDs > 50) staggerDs = 15;

  int addr = EEPROM_ADDR_ALARMS;
  for (int i = 0; i < 10; i++) {
    byte en     = EEPROM.read(addr++);
    byte hour   = EEPROM.read(addr++);
    byte minute = EEPROM.read(addr++);
    byte days   = EEPROM.read(addr++);
    byte ot     = EEPROM.read(addr++);
    byte count  = EEPROM.read(addr++);
    byte acts[MAX_ACTIONS];
    for (int k = 0; k < MAX_ACTIONS; k++) acts[k] = EEPROM.read(addr++);

    // Reject the whole record if any field is out of range rather than clamping a
    // corrupt slot into a valid-looking (and firing) alarm.
    bool sane = (en <= 1) && (ot <= 1) && (hour <= 23) && (minute <= 59) &&
                (count >= 1) && (count <= MAX_ACTIONS) && ((days & 0x80) == 0);
    if (sane) {
      for (int k = 0; k < count; k++) {
        if (acts[k] > MAX_ACTION) { sane = false; break; }
      }
    }

    if (!sane) {
      clearAlarm(i);
      continue;
    }

    alarms[i].enabled = (en == 1);
    alarms[i].hour = hour;
    alarms[i].minute = minute;
    alarms[i].days = days & 0x7F;
    alarms[i].oneTime = (ot == 1);
    alarms[i].count = count;
    for (int k = 0; k < MAX_ACTIONS; k++) alarms[i].actions[k] = (k < count) ? acts[k] : 0;

    // A repeating alarm with no weekdays selected can never fire; disable it so it
    // cannot be misread as active.
    if (!alarms[i].oneTime && alarms[i].days == 0) alarms[i].enabled = false;
  }
}

void sendWakeOnLan(const char* macStr) {
  unsigned int imac[6]; 
  sscanf(macStr, "%x:%x:%x:%x:%x:%x", &imac[0], &imac[1], &imac[2], &imac[3], &imac[4], &imac[5]);
  
  byte mac[6];
  for (int i = 0; i < 6; i++) {
    mac[i] = (byte)imac[i];
  }
  
  byte packet[102];
  for (int i = 0; i < 6; i++) packet[i] = 0xFF;
  for (int i = 1; i <= 16; i++) memcpy(&packet[i * 6], mac, 6);
  
  // FIX: Force the router to broadcast the packet even if the laptop is off the client list
  IPAddress universalBroadcast(255, 255, 255, 255);
  
  udpClient.beginPacket(universalBroadcast, 9);
  udpClient.write(packet, sizeof(packet));
  udpClient.endPacket();
  
  Serial.println("WoL Magic Packet fired via Universal Broadcast!");
}

void checkAlarms() {
  unsigned long currentMillis = millis();
  unsigned long interval = timeSynced ? ntpUpdateInterval : ntpRetryInterval;

  if (lastNTPUpdateTime == 0 || currentMillis - lastNTPUpdateTime >= interval) {
    lastNTPUpdateTime = currentMillis;
    timeClient.update();
    if (timeClient.getEpochTime() >= MIN_VALID_EPOCH) {
      if (!timeSynced) {
        timeSynced = true;
        lastCheckedMinute = timeClient.getMinutes();
        // Mark anything already due as handled, so the moment we learn the real time
        // is never itself the trigger for a backlog of alarms.
        int nowMin = timeClient.getHours() * 60 + timeClient.getMinutes();
        int today = timeClient.getDay();
        for (int i = 0; i < 10; i++) {
          int slot = alarms[i].hour * 60 + alarms[i].minute;
          int late = nowMin - slot;
          if (late >= 0 && late <= 1) { alarmFiredDay[i] = today; alarmFiredMin[i] = slot; }
        }
        addLog("SYS", "NTP locked, armed");
      }
    }
  }

  // Until a real timestamp exists the library reports the 1970 epoch (05:30 IST and
  // counting), which would march straight through every configured alarm time.
  if (!timeSynced) return;

  int currentMinute = timeClient.getMinutes();
  int currentHour = timeClient.getHours();
  int currentDay = timeClient.getDay();

  if (currentMinute == lastCheckedMinute) return;
  lastCheckedMinute = currentMinute;

  int nowMin = currentHour * 60 + currentMinute;

  for (int i = 0; i < 10; i++) {
    if (!alarms[i].enabled) continue;

    int slot = alarms[i].hour * 60 + alarms[i].minute;
    int late = nowMin - slot;

    // Accept the scheduled minute and one minute late: a busy loop or a slow NTP
    // round-trip used to make a schedule silently miss its window entirely.
    if (late < 0 || late > 1) continue;

    // Per-slot record of the instant already serviced, so the widened window cannot
    // fire the same schedule twice.
    if (alarmFiredDay[i] == currentDay && alarmFiredMin[i] == slot) continue;

    if (!alarms[i].oneTime && (alarms[i].days & (1 << currentDay)) == 0) continue;

    alarmFiredDay[i] = currentDay;
    alarmFiredMin[i] = slot;

    if (alarms[i].oneTime) {
      alarms[i].enabled = false;
      saveAlarms();
    }

    char msg[26];
    snprintf(msg, sizeof(msg), "Slot %d, %d action%s", i + 1, alarms[i].count,
             alarms[i].count == 1 ? "" : "s");
    addLog("SCHD", msg);
    for (int k = 0; k < alarms[i].count; k++) enqueueAction(alarms[i].actions[k]);
  }
}

void setup() {
  Serial.begin(115200);
  Serial2.begin(9600);
  // Receive-only, so it costs a pin and an ISR and claims no TX.
  stateSerial.begin(9600);
  // Ask once at boot rather than waiting up to a full heartbeat for the first report.
  requestArduinoState();
  EEPROM.begin(512);
  for (int i = 0; i < 10; i++) { alarmFiredDay[i] = -1; alarmFiredMin[i] = -1; }
  loadAlarms();

  // A silent watchdog/exception reboot looks exactly like "the relays went weird on
  // their own", so make resets countable and visible instead of invisible.
  resetReason = ESP.getResetReason();
  bootCount = EEPROM.read(EEPROM_ADDR_BOOTS) | ((uint16_t)EEPROM.read(EEPROM_ADDR_BOOTS + 1) << 8);
  if (bootCount == 0xFFFF) bootCount = 0;
  bootCount++;
  EEPROM.write(EEPROM_ADDR_BOOTS, (byte)(bootCount & 0xFF));
  EEPROM.write(EEPROM_ADDR_BOOTS + 1, (byte)(bootCount >> 8));
  EEPROM.commit();

  delay(3000);
  WiFi.config(local_IP, gateway, subnet, dns);
  WiFi.begin(ssid, password);
  
  // Discard anything the VC-02 emitted while we were booting, so the frame parser
  // starts on a known boundary instead of mid-packet.
  while (Serial2.available()) Serial2.read();
  vcHeaderSeen = false;

#if IR_RECEIVE_ENABLED
  irrecv.enableIRIn();
#endif
  timeClient.begin();

  // send_P streams straight out of flash. server.send() with a PROGMEM pointer copied
  // the whole ~11KB page into a heap String on every request, which is real
  // fragmentation pressure on a device with this little free heap.
  server.on("/", HTTP_GET, []() {
    if (!guard()) return;
    server.send_P(200, PSTR("text/html"), webpageUI);
  });
  server.on("/toggleRelay", HTTP_GET, handleRelayToggle);
  server.on("/changeSpeed", HTTP_GET, handleFanSpeed);
  server.on("/dim", HTTP_GET, handleDim);
  server.on("/ACcontrol", HTTP_GET, handleACcontrol);
  server.on("/wakeSystem", HTTP_GET, handleWakeSystem);
  server.on("/api/getAlarms", HTTP_GET, handleGetAlarms);
  server.on("/api/saveAlarm", HTTP_GET, handleSaveAlarm);
  server.on("/api/clearAlarms", HTTP_GET, handleClearAlarms);
  server.on("/api/clearAlarm", HTTP_GET, handleClearAlarm);
  server.on("/api/status", HTTP_GET, handleStatus);
  server.on("/api/setStagger", HTTP_GET, handleSetStagger);
  server.on("/api/state", HTTP_GET, handleState);
  server.on("/api/setRelay", HTTP_GET, handleSetRelay);
  server.on("/api/avrReset", HTTP_GET, handleAvrReset);
  server.on("/api/avrBridge", HTTP_GET, handleAvrBridge);

  // This server serves ONE connection at a time. With keep-alive on, a browser
  // holds the page's socket open (it advertised timeout=2000) and any second
  // parallel fetch has nowhere to land, so the UI hangs on "connecting...".
  // Closing each response frees the socket immediately.
  server.keepAlive(false);
  server.begin();

  setupOTA();
  // ArduinoOTA.begin() already started mDNS; advertise the web UI on it too so the
  // device is discoverable by name instead of a memorised IP.
  MDNS.addService("http", "tcp", 80);

  char msg[26];
  snprintf(msg, sizeof(msg), "Boot #%u", bootCount);
  addLog("SYS", msg);
  strncpy(msg, resetReason.c_str(), sizeof(msg) - 1);
  msg[sizeof(msg) - 1] = 0;
  addLog("SYS", msg);
}

void loop() {
  // Clear the local tracking flag if 7 seconds pass without an active voice command
  if (voiceListening && (millis() - voiceListeningStart >= 7000)) {
    voiceListening = false;
  }

  if (WiFi.status() != WL_CONNECTED) {
    if (wasConnected) addLog("SYS", "WiFi lost");
    wasConnected = false;
    unsigned long now = millis();
    if (now - lastWiFiCheck > wifiCheckInterval) {
      Serial2.println("{\"connection\":1}");
      WiFi.begin(ssid, password);
      lastWiFiCheck = now;
    }
  } else {
    if (!wasConnected) {
      Serial2.println("{\"connection\":2}");
      wasConnected = true;
      addLog("SYS", "WiFi connected");
    }
    server.handleClient();
    ArduinoOTA.handle();
    avrBridgePoll();
    checkAlarms(); 
  }

  processActionQueue();
  // Drained unconditionally, alongside handleVC(), NOT inside the WiFi-connected branch.
  // The Arduino keeps reporting whether or not this board has WiFi, and a receive buffer that is
  // only emptied while online would overflow during an outage and lose the state that matters
  // most — the state the room ended up in while nobody could see it.
  pollArduinoState();
  handleVC();
#if IR_RECEIVE_ENABLED
  handleIRcodes();
#endif
  if (Serial.available() > 0) {
    String msg = Serial.readStringUntil('\n');
    msg.trim();
    if (msg == "WAKE_PC") {
      sendWakeOnLan(targetMac);
    }
  }
}

void handleGetAlarms() {
  if (!guard()) return;
  static char responseBuf[1024];  // static, not stack: keeps 1KB off a shallow stack
  int offset = 0;
  offset += snprintf(responseBuf + offset, sizeof(responseBuf) - offset, "[");
  for (int i = 0; i < 10; i++) {
    offset += snprintf(responseBuf + offset, sizeof(responseBuf) - offset,
      "{\"id\":%d,\"en\":%d,\"h\":%d,\"m\":%d,\"d\":%d,\"ot\":%d,\"a\":[",
      i, alarms[i].enabled ? 1 : 0, alarms[i].hour, alarms[i].minute,
      alarms[i].days, alarms[i].oneTime ? 1 : 0);
    for (int k = 0; k < alarms[i].count; k++) {
      offset += snprintf(responseBuf + offset, sizeof(responseBuf) - offset,
                         "%s%d", k ? "," : "", alarms[i].actions[k]);
    }
    offset += snprintf(responseBuf + offset, sizeof(responseBuf) - offset,
                       "]}%s", (i < 9) ? "," : "");
  }
  snprintf(responseBuf + offset, sizeof(responseBuf) - offset, "]");
  server.send(200, "application/json", responseBuf);
}

void handleSaveAlarm() {
  if (!guard()) return;
  if (server.hasArg("id")) {
    int id = server.arg("id").toInt();
    if (id >= 0 && id < 10) {
      if (server.hasArg("en")) alarms[id].enabled = (server.arg("en").toInt() == 1);
      if (server.hasArg("h")) alarms[id].hour = constrain(server.arg("h").toInt(), 0, 23);
      if (server.hasArg("m")) alarms[id].minute = constrain(server.arg("m").toInt(), 0, 59);
      if (server.hasArg("d")) alarms[id].days = server.arg("d").toInt() & 0x7F;
      if (server.hasArg("ot")) alarms[id].oneTime = (server.arg("ot").toInt() == 1);

      // "a" is a comma-separated action chain, e.g. a=1,12,0. A bare single value
      // still parses correctly, so older clients keep working.
      if (server.hasArg("a")) {
        String list = server.arg("a");
        uint8_t n = 0;
        int from = 0;
        while (from <= (int)list.length() && n < MAX_ACTIONS) {
          int comma = list.indexOf(',', from);
          String piece = (comma < 0) ? list.substring(from) : list.substring(from, comma);
          piece.trim();
          if (piece.length() > 0) {
            alarms[id].actions[n++] = constrain(piece.toInt(), 0, MAX_ACTION);
          }
          if (comma < 0) break;
          from = comma + 1;
        }
        if (n == 0) { alarms[id].actions[0] = 0; n = 1; }
        alarms[id].count = n;
        for (int k = n; k < MAX_ACTIONS; k++) alarms[id].actions[k] = 0;
      }

      // Editing a slot clears its fire record, so a rescheduled alarm can still run
      // today even if the old time had already been serviced.
      alarmFiredDay[id] = -1;
      alarmFiredMin[id] = -1;

      saveAlarms();
      char msg[26];
      snprintf(msg, sizeof(msg), "Slot %d saved", id + 1);
      addLog("WEB", msg);
      server.send(200, "text/plain", "OK");
      return;
    }
  }
  server.send(400, "text/plain", "Bad Request");
}

void handleClearAlarm() {
  if (!guard()) return;
  int id = server.arg("id").toInt();
  if (!server.hasArg("id") || id < 0 || id > 9) {
    server.send(400, "text/plain", "Bad id");
    return;
  }
  clearAlarm(id);
  saveAlarms();
  char msg[26];
  snprintf(msg, sizeof(msg), "Slot %d deleted", id + 1);
  addLog("WEB", msg);
  server.send(200, "text/plain", "OK");
}

// GET /api/avrReset — pulse the Arduino's reset line once.
//
// Exists to answer "is the DTR wire actually connected?" without involving avrdude. The proof is
// on the *other* side: the Arduino's state line reports `up` (its millis()/1000), so a successful
// reset makes that figure restart from zero. Nothing here can observe that, which is deliberate —
// this endpoint reports only that it pulsed, and the caller checks the consequence.
void handleAvrReset() {
  if (!guard()) return;
  if (avrBridgeBusy()) { server.send(409, "text/plain", "bridge is streaming"); return; }
  avrPulseReset();
  addLog("SYS", "AVR reset pulsed");
  server.send(200, "application/json",
              "{\"ok\":true,\"pulsed\":true,\"pin\":\"D2\","
              "\"note\":\"watch the Arduino's up field restart from 0 to confirm the wire\"}");
}

// GET /api/avrBridge?on=0|1 — open or close the TCP-to-serial bridge.
//
// Armed rather than always-listening. See avrbridge.h for why: the port resets the Arduino on
// connect, so leaving it open is a denial of service against the room's lights waiting to happen.
void handleAvrBridge() {
  if (!guard()) return;
  if (server.hasArg("on")) {
    String a = server.arg("on");
    bool on = (a == "1" || a == "true" || a == "on");
    avrBridgeArm(on);
  }
  static char buf[220];
  snprintf(buf, sizeof(buf),
           "{\"armed\":%s,\"streaming\":%s,\"port\":%d,\"baud\":%d,"
           "\"to_arduino\":%lu,\"to_client\":%lu,\"arm_window_ms\":%lu}",
           avrBridgeArmed ? "true" : "false",
           avrBridgeStreaming ? "true" : "false",
           AVR_BRIDGE_PORT, AVR_BRIDGE_BAUD,
           (unsigned long)avrBridgeToArduino, (unsigned long)avrBridgeToClient,
           AVR_BRIDGE_ARM_MS);
  server.send(200, "application/json", buf);
}

// GET /api/state — what the lights and fan are ACTUALLY doing.
//
// 503 rather than 200-with-a-flag when there is no fresh data, because the laptop treats any
// non-200 as "this firmware cannot tell me" and falls back to toggles. Answering 200 with stale
// numbers would make it act on them.
void handleState() {
  if (!guard()) return;
  unsigned long age = millis() - lastStateRx;
  if (lastStateRx == 0) {
    // Ask again, rate-limited, so a loose wire that gets reseated starts working without a
    // restart. Every 5 s at most: this is an error path and must not become traffic of its own.
    static unsigned long lastAsk = 0;
    if (millis() - lastAsk > 5000) { lastAsk = millis(); requestArduinoState(); }
    server.send(503, "application/json",
                "{\"error\":\"no state received from the Arduino yet. Check the return wire: "
                "Arduino D1 (TX) -> level shifter -> NodeMCU D1, common ground.\"}");
    return;
  }
  if (age > STATE_STALE_MS) {
    static char buf[160];
    snprintf(buf, sizeof(buf),
             "{\"error\":\"state is stale (%lu ms since the Arduino last spoke). It may have "
             "reset, or the return wire is loose.\"}", age);
    server.send(503, "application/json", buf);
    return;
  }
  static char buf[200];
  snprintf(buf, sizeof(buf),
           "{\"src\":\"measured\",\"relays\":[%d,%d,%d],\"fan\":%d,"
           "\"fan_src\":\"intended\",\"age_ms\":%lu}",
           relayMeasured[0] ? 1 : 0, relayMeasured[1] ? 1 : 0, relayMeasured[2] ? 1 : 0,
           arduinoFan, age);
  server.send(200, "application/json", buf);
}

// GET /api/setRelay?relay=1-3&on=0|1 — set a light ABSOLUTELY.
//
// This needed no new wiring and no Arduino change: `{"ON":n}` and `{"OFF":n}` have always been
// absolute on that side, because it checks its own optocouplers and only flips the relay when the
// state differs. The capability existed and was only reachable from schedules; the HTTP API only
// ever offered a toggle. This exposes what was already there.
//
// Consequences worth stating: it is idempotent, and it corrects itself after someone uses the
// wall switch, because the decision is made against the measured line rather than a remembered
// command.
void handleSetRelay() {
  if (!guard()) return;
  int relay = server.arg("relay").toInt();
  if (relay < 1 || relay > 3) { server.send(400, "text/plain", "Bad relay"); return; }
  String onArg = server.arg("on");
  bool on;
  if (onArg == "1" || onArg == "true" || onArg == "on") on = true;
  else if (onArg == "0" || onArg == "false" || onArg == "off") on = false;
  else { server.send(400, "text/plain", "Bad on: expected 0|1"); return; }

  // Through the queue, not straight down the wire: enqueueAction() applies the inrush stagger,
  // which is the whole reason relays are not allowed to latch together on a shared supply.
  // Action ids: 1-3 are ON for relays 0-2, 5-7 are OFF for the same.
  enqueueAction(on ? (uint8_t)(relay) : (uint8_t)(relay + 4));

  const char* names[] = { "Main light", "Night light", "Fan power" };
  char msg[26];
  snprintf(msg, sizeof(msg), "%s %s", names[relay - 1], on ? "on" : "off");
  addLog("WEB", msg);
  server.send(200, "application/json",
              on ? "{\"ok\":true,\"on\":true}" : "{\"ok\":true,\"on\":false}");
}

void handleSetStagger() {
  if (!guard()) return;
  if (!server.hasArg("ds")) { server.send(400, "text/plain", "Missing ds"); return; }
  staggerDs = constrain(server.arg("ds").toInt(), 1, 50);
  saveAlarms();
  char msg[26];
  snprintf(msg, sizeof(msg), "Stagger %d.%ds", staggerDs / 10, staggerDs % 10);
  addLog("WEB", msg);
  server.send(200, "text/plain", "OK");
}

void handleStatus() {
  if (!guard()) return;
  static char buf[1200];
  int o = 0;

  char clock[6];
  if (timeSynced) snprintf(clock, sizeof(clock), "%02d:%02d", timeClient.getHours(), timeClient.getMinutes());
  else strncpy(clock, "--:--", sizeof(clock));
  clock[sizeof(clock) - 1] = 0;

  o += snprintf(buf + o, sizeof(buf) - o,
    "{\"t\":\"%s\",\"sync\":%d,\"min\":%d,\"dow\":%d,\"up\":%lu,\"heap\":%u,\"rssi\":%d,"
    "\"ip\":\"%s\",\"stag\":%d,\"boots\":%u,\"rst\":\"%s\",\"q\":%d,\"log\":[",
    clock, timeSynced ? 1 : 0,
    timeSynced ? (timeClient.getHours() * 60 + timeClient.getMinutes()) : -1,
    timeSynced ? timeClient.getDay() : -1,
    millis() / 1000UL, ESP.getFreeHeap(), WiFi.RSSI(),
    WiFi.localIP().toString().c_str(), staggerDs, bootCount,
    resetReason.c_str(), qCount);

  // Newest first, so the capped view always shows the most recent activity.
  for (int i = 0; i < logCount && o < (int)sizeof(buf) - 80; i++) {
    int idx = (logNext - 1 - i + LOG_SIZE * 2) % LOG_SIZE;
    o += snprintf(buf + o, sizeof(buf) - o, "%s{\"t\":\"%s\",\"s\":\"%s\",\"m\":\"%s\"}",
                  i ? "," : "", eventLog[idx].t, eventLog[idx].s, eventLog[idx].m);
  }
  snprintf(buf + o, sizeof(buf) - o, "]}");

  server.send(200, "application/json", buf);
}

// Byte-oriented framing. The previous version read two bytes at a time and dropped
// the pair on a header mismatch, so a single noise byte on the line shifted the
// stream permanently out of phase - after which arbitrary bytes could land in the
// command position and execute real relay commands. Now anything that is not a
// header is skipped one byte at a time until the stream realigns.
// Drain the Arduino's state channel. Line-oriented, and deliberately tolerant: a half-line left
// over from a reset is discarded at the next newline rather than parsed.
void pollArduinoState() {
  // stateSerial is stopped while the bridge holds the pins, so this would read nothing anyway —
  // but returning early makes the ownership explicit rather than accidental.
  if (avrBridgeBusy()) return;
  while (stateSerial.available() > 0) {
    char c = (char)stateSerial.read();
    if (c == '\r') continue;
    if (c == '\n') {
      stateLine[stateLineLen] = 0;
      if (stateLineLen > 0) {
        // Hand-parsed rather than pulling ArduinoJson in on this side too. The shape is fixed and
        // known, the buffer is 128 bytes, and a parser here would cost heap on a part whose heap
        // is already the thing that decides whether the web server answers.
        char* r = strstr(stateLine, "\"relays\":[");
        if (r) {
          int a = 0, b = 0, cc = 0;
          if (sscanf(r + 10, "%d,%d,%d", &a, &b, &cc) == 3) {
            relayMeasured[0] = a != 0;
            relayMeasured[1] = b != 0;
            relayMeasured[2] = cc != 0;
            char* f = strstr(stateLine, "\"fan\":");
            arduinoFan = f ? atoi(f + 6) : -1;
            lastStateRx = millis();
          }
        }
      }
      stateLineLen = 0;
    } else if (stateLineLen < sizeof(stateLine) - 1) {
      stateLine[stateLineLen++] = c;
    } else {
      // Overlong line: drop it rather than truncating into something that might parse.
      stateLineLen = 0;
    }
  }
}

// Ask the Arduino to speak up. Used at boot, when nothing is cached yet.
void requestArduinoState() {
  Serial2.println("{\"getState\":1}");
}

void handleVC() {
  if (vcHeaderSeen && (millis() - vcHeaderTime > vcFrameTimeout)) {
    vcHeaderSeen = false; // Orphaned header: drop it instead of pairing it with a later byte
  }

  while (Serial2.available() > 0) {
    byte b = Serial2.read();

    if (!vcHeaderSeen) {
      if (b == VC_HEADER) {
        vcHeaderSeen = true;
        vcHeaderTime = millis();
      }
      continue; // Resync: discard exactly one junk byte and re-test the next
    }

    vcHeaderSeen = false;
    handleVCCommand(b);
  }
}

void handleVCCommand(byte firstByte) {
  char msg[26];
  snprintf(msg, sizeof(msg), "Cmd 0x%02X", firstByte);
  addLog("VC", msg);

  // OPTIMIZATION: If currently listening, any valid command registers as a active
  // activity hook, resetting the countdown clock and expanding the window.
  if (voiceListening) {
    voiceListeningStart = millis();
    Serial2.println("{\"fairyState\":2}");
  }

  switch (firstByte) {
        case 0xB0: Serial2.println("{\"OFF\":0}"); break;
        case 0xB1: Serial2.println("{\"ON\":0}"); break;
        case 0xB2: Serial2.println("{\"OFF\":1}"); break;
        case 0xB3: Serial2.println("{\"ON\":1}"); break;
        case 0xE0: Serial2.println("{\"OFF\":2}"); break;
        case 0xE1: Serial2.println("{\"ON\":2}"); break;
        case 0xF0: Serial2.println("{\"fanSpeed\":0}"); break;
        case 0xF1: Serial2.println("{\"fanSpeed\":1}"); break;
        case 0xF2: Serial2.println("{\"fanSpeed\":2}"); break;
        case 0xF3: Serial2.println("{\"fanSpeed\":3}"); break;
        case 0xF4: Serial2.println("{\"fanSpeed\":4}"); break;
        case 0xDA: Serial2.println("{\"dim\":0}"); break;
        case 0xDB: Serial2.println("{\"dim\":1}"); break;
        case 0xDC: Serial2.println("{\"dim\":2}"); break;
        
        case 0xD0: // Primary Voice wake-word signal packet detected
          Serial2.println("{\"fairyState\":2}"); 
          voiceListening = true;
          voiceListeningStart = millis();
          break;
          
        case 0xDD: sendWakeOnLan(targetMac); break;
        case 0xA0: Serial2.println("{\"ACcontrol\":0}"); break;
        case 0xA1: Serial2.println("{\"ACcontrol\":1}"); break;
        case 0xA2: Serial2.println("{\"ACcontrol\":2}"); break;
        case 0xA3: Serial2.println("{\"ACcontrol\":3}"); break;
        case 0xA4: Serial2.println("{\"ACcontrol\":4}"); break;
        case 0xA5: Serial2.println("{\"ACcontrol\":5}"); break;
        case 0xA6: Serial2.println("{\"ACcontrol\":6}"); break;
        case 0xA7: Serial2.println("{\"ACcontrol\":7}"); break;
        case 0xA8: Serial2.println("{\"ACcontrol\":8}"); break;
        case 0xA9: Serial2.println("{\"ACcontrol\":9}"); break;
        case 0xAA: Serial2.println("{\"ACcontrol\":10}"); break;
        case 0xAB: Serial2.println("{\"ACcontrol\":11}"); break;

        default:
          addLog("VC", "^ unmapped, ignored");
          break;
  }
}

#if IR_RECEIVE_ENABLED
void handleIRcodes() {
  if (irrecv.decode(&results)) {
    uint32_t decCode = (uint32_t)results.value;
    unsigned long now = millis();

    if (decCode == lastCode && (now - lastIRTime) < irDebounce) { irrecv.resume(); return; }
    if (results.repeat) { irrecv.resume(); return; }

    lastCode = decCode;
    lastIRTime = now;

    // A hash-decoded (UNKNOWN) frame is what electrical/optical noise produces, and
    // its value is a hash of the raw timings rather than a real remote payload. Those
    // must never be allowed to reach the relay/fan/dim commands. AC index tracking
    // below still accepts them, since the AC codes are not always cleanly decoded.
    bool trustedProtocol = (results.decode_type != UNKNOWN);

    bool consumed = false;

    if (trustedProtocol) {
      consumed = true;
      switch (decCode) {
        case 0x1FE807F: Serial2.println("{\"toToggle\":1}"); break;
        case 0x1FE40BF: Serial2.println("{\"toToggle\":2}"); break;
        case 0x1FE7887: Serial2.println("{\"toToggle\":3}"); break;
        case 0x1FEE01F: Serial2.println("{\"fanSpeed\":0}"); break;
        case 0x1FE50AF: Serial2.println("{\"fanSpeed\":1}"); break;
        case 0x1FED827: Serial2.println("{\"fanSpeed\":2}"); break;
        case 0x1FEF807: Serial2.println("{\"fanSpeed\":3}"); break;
        case 0x1FE30CF: Serial2.println("{\"fanSpeed\":4}"); break;
        case 0x1FE48B7: Serial2.println("{\"dim\":0}"); break;
        default: consumed = false; break;
      }
      if (consumed) {
        char msg[26];
        snprintf(msg, sizeof(msg), "Code %06X", (unsigned int)(decCode & 0xFFFFFF));
        addLog("IR", msg);
      }
    } else {
      // Coalesce rejected noise instead of logging every occurrence.
      //
      // Measured on the real device: 13 of the 14 log slots filled with "Noise rejected" inside a
      // single minute, which pushed a genuine "Main light on" entry to the edge of the ring. The
      // log is only 14 entries and is the main diagnostic surface — a rejection means *nothing
      // happened*, so spending the whole buffer on it destroys the one thing it is for.
      //
      // The count is still reported, so a burst of interference remains visible; it just occupies
      // one slot instead of all of them.
      noiseCount++;
      if (millis() - lastNoiseLog > NOISE_LOG_INTERVAL_MS) {
        lastNoiseLog = millis();
        char nmsg[26];
        snprintf(nmsg, sizeof(nmsg), "Noise rejected x%u", noiseCount);
        addLog("IR", nmsg);
        noiseCount = 0;
      }
    }

    if (!consumed) {
      int button = findButtonByCode(decCode);
      if (button != -1) Serial2.println("{\"ACremote\":" + String(button) + "}");
    }

    irrecv.resume();
  }
}
#endif  // IR_RECEIVE_ENABLED

// Kept even with IR receive off: the AC code table is still used to *send*, and this lookup is how
// a button number is resolved. Costs nothing when unused.
int findButtonByCode(uint32_t code) {
  for (int btn = 0; btn < NUM_BUTTONS; btn++) {
    for (int idx = 0; idx < CODES_PER_BUTTON; idx++) {
      if (irCodes[btn][idx] == code) return btn;
    }
  }
  return -1;
}

void setupOTA() {
  ArduinoOTA.setHostname("ESP8266-OTA");
  // From secrets.h (gitignored). Was the literal "admin" until 2026-09-26, which let anyone on the
  // Wi-Fi reflash the board that switches the room's mains. Shared with the C3 by design.
  ArduinoOTA.setPassword(OTA_PASSWORD);
  ArduinoOTA.begin();
}

// All four forwarders used to interpolate the raw query string straight into the JSON
// sent downstream. A missing or non-numeric arg produced malformed JSON, and an
// out-of-range number produced an out-of-bounds array index on the Arduino.
void handleRelayToggle() {
  if (!guard()) return;
  int relay = server.arg("relay").toInt();
  if (relay < 1 || relay > 3) { server.send(400, "text/plain", "Bad relay"); return; }
  Serial2.println("{\"toToggle\":" + String(relay) + "}");
  const char* names[] = { "Main light", "Night light", "Fan power" };
  char msg[26];
  snprintf(msg, sizeof(msg), "%s toggled", names[relay - 1]);
  addLog("WEB", msg);
  server.send(200, "text/plain", "OK");
}

void handleFanSpeed() {
  if (!guard()) return;
  int speed = server.arg("speed").toInt();
  if (speed < 0 || speed > 4) { server.send(400, "text/plain", "Bad speed"); return; }
  Serial2.println("{\"fanSpeed\":" + String(speed) + "}");
  char msg[26];
  snprintf(msg, sizeof(msg), "Fan speed %d", speed);
  addLog("WEB", msg);
  server.send(200, "text/plain", "OK");
}

void handleDim() {
  if (!guard()) return;
  int mode = server.arg("mode").toInt();
  if (mode < 0 || mode > 2) { server.send(400, "text/plain", "Bad mode"); return; }
  Serial2.println("{\"dim\":" + String(mode) + "}");
  const char* names[] = { "Dim everything", "Dim lights", "Undim" };
  addLog("WEB", names[mode]);
  server.send(200, "text/plain", "OK");
}

void handleACcontrol() {
  if (!guard()) return;
  int button = server.arg("button").toInt();
  if (button < 0 || button > 11) { server.send(400, "text/plain", "Bad button"); return; }
  Serial2.println("{\"ACcontrol\":" + String(button) + "}");
  char msg[26];
  snprintf(msg, sizeof(msg), "AC button %d", button);
  addLog("WEB", msg);
  server.send(200, "text/plain", "OK");
}

void handleClearAlarms() {
  if (!guard()) return;
  clearAllAlarms();
  saveAlarms();
  addLog("WEB", "All slots cleared");
  server.send(200, "text/plain", "OK");
}

void handleWakeSystem() {
  if (!guard()) return;
  sendWakeOnLan(targetMac);
  addLog("WEB", "Wake-on-LAN sent");
  server.send(200, "text/plain", "OK");
}