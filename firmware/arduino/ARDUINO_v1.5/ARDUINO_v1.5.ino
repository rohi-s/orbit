#include <Wire.h>
#include <Adafruit_GFX.h>
#include <Adafruit_SSD1306.h>

// Set display dimensions for your 128x64 screen
#define SCREEN_WIDTH 128
#define SCREEN_HEIGHT 64

#define OLED_RESET -1
Adafruit_SSD1306 display(SCREEN_WIDTH, SCREEN_HEIGHT, &Wire, OLED_RESET);

void setup() {
  Serial.begin(115200);
  Serial.println(F("--- ARDUINO UNO READY ---"));
  Serial.println(F("Initializing I2C Bus..."));

  // Start I2C (Uno automatically selects pins A4 and A5)
  Wire.begin();

  // Initialize the OLED display (0x3C is standard)
  Serial.println(F("Testing OLED connection..."));
  if(!display.begin(SSD1306_SWITCHCAPVCC, 0x3C)) {
    Serial.println(F("ERROR: OLED not found! Check A4/A5 wiring."));
    for(;;); // Freeze here if screen fails
  }

  Serial.println(F("SUCCESS: OLED detected on Uno!"));

  // Clear display buffer and print test patterns
  display.clearDisplay();
  display.setTextSize(1);
  display.setTextColor(SSD1306_WHITE);
  
  display.setCursor(0, 0);
  display.println(F("Arduino Uno Test"));
  
  display.setCursor(0, 24);
  display.println(F("Screen: 128x64 OLED"));
  
  display.setCursor(0, 52);
  display.println(F("Status: Working perfectly"));
  
  display.display();
}

void loop() {
  // Check the I2C bus status continuously to ensure connection stability
  Serial.print(F("Bus Check: "));
  Wire.beginTransmission(0x3C);
  byte error = Wire.endTransmission();
  
  if (error == 0) {
    Serial.println(F("OLED Online"));
  } else {
    Serial.println(F("OLED Disconnected! Check wires."));
  }
  
  delay(2000); // Check status every 2 seconds
}
