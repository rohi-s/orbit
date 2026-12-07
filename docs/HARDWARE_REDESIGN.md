# If the room's ESP hardware were rebuilt

Asked for on 2026-09-12: *"if i were to redo my entire hardware of both esp for my entire room, what
all to consider"*.

Written from what this project has actually been bitten by rather than from a parts catalogue. Every
numbered item below traces to something in `GOTCHAS.md`, `CHANGELOG.md`, or a firmware comment — the
list is short on theory and long on scars.

**What is not assessed here:** the physical build. Nobody has described the enclosure, the wiring, the
fan's motor type or the supply's actual make. Anything about those is a question below, not a
recommendation.

---

## 1. One MCU family, and make it one with a radio you are not fighting

The current split is an **ESP8266** on mains and an **ESP32-C3** on the strip, and the 8266 is the
constraint that keeps costing:

* **No Bluetooth at all.** That is what killed "control the room with the phone's Wi-Fi off"
  (`#81`) — not firmware, not effort, the silicon.
* **Pin poverty of a specific, vicious kind.** The `SoftwareSerial` note in `NODEMCU_v1.6.ino` is a
  paragraph long because D0 has no interrupt so RX cannot work there at all, D8 must be low at boot
  and a UART line idles high, and D3/D4 are boot-mode pins. Two usable pins remained.
* **One hardware UART**, which is why the Arduino's state channel had to be a second software serial
  — and why the VC-02 voice module sharing a line was a real risk of "executing relay commands out of
  thin air".

**Consider ESP32-C6 or ESP32-S3** for both boards. Both bring BLE, far more GPIO, real hardware UARTs,
and enough flash and RAM that the Matter image which fits at 74 % on the C3 stops being a squeeze.
The C6 also has 802.15.4 (Thread/Zigbee) — worth knowing, but **do not buy it for Matter-over-Thread
expecting Google Home to work: that still needs a hub**, which is the wall this project already hit.

One caveat on the C3 being replaced: it has **no PCNT peripheral**, so the rotary encoder is a GPIO
interrupt table. The S3 and the classic ESP32 do have PCNT. A small thing, but it is the difference
between an encoder that cannot miss a detent and one that relies on the ISR keeping up.

## 2. Collapse the Arduino into the ESP, but keep what it knows

The AVR exists to switch relays and to *measure* them on optocouplers, reporting back over serial.
**The measurement is the valuable part and must survive** — it is why `/api/state` can say
`"src":"measured"`, why `/api/setRelay` is idempotent, and why the system self-corrects after someone
uses the wall switch. Almost nothing else in this project knows the truth about the physical world.

The *second processor* is the part worth losing. It buys a 5 V I/O domain and costs a serial bridge,
a framing protocol, a staleness timeout, and an entire class of "the return wire is loose" faults that
`/api/state` has a bespoke 503 message for. An ESP32 with enough pins can read the optocouplers
directly.

Keep, in whatever shape: measured relay state, the boot counter, and the reset reason. Those three are
what make a brownout distinguishable from a watchdog reset from the outside.

## 3. Mechanical relays stay — this section was wrong, and the reason is worth keeping

**Corrected 2026-09-12, by the user:** *"i choose traditional relay because i wanted the two way switch
system, as i want it to be compatible with my main board switches even if system is off."*

That settles it, and it is not a preference — it is a requirement the alternative cannot meet. A
changeover relay wired into a two-way circuit leaves the **wall switch in full control when Orbit is
dead**: no power to the board, no firmware, no network, and the light still works from the wall. An SSR
is a semiconductor in series with the load; with the system off it is off, and the wall switch is
switching nothing.

So: **keep mechanical relays, keep the stagger, and keep it in one place.** The inrush constraint is
the price of a room that still works when the automation does not, which is the right way round.

The rest of this section is left only as a record of what was considered and rejected.

The inrush stagger exists because *"several relays latching on the same millisecond is a real
inrush/brownout risk on a shared supply"*, and it has propagated everywhere: the firmware queue, the
daemon, the Android app's own 1.5 s floor, and a standing rule not to add a second one.

**Zero-cross SSRs would remove the cause rather than pace it.** No inrush at switch-on, silent, no
contact wear, no coil current.

The costs, which were already reasons for caution before the two-way requirement ruled it out
entirely:

* **Leakage.** An SSR passes a small current when off — enough to make some LED lamps glow faintly or
  flicker. With LED room lighting this is a real risk, and the fix is a bleeder resistor or an RC
  snubber across the load.
* **Heat.** They dissipate roughly a watt per amp and need metal to sit on.
* **They fail closed.** A dead mechanical relay usually means the light stops working; a dead triac
  can mean the light cannot be turned *off*. That deserves thought on a fan.

**The deciding fault, missed at first:** an SSR cannot be wired as a two-way changeover, so the wall
switch stops being an independent path. That was the whole point of choosing relays.

## 4. Level-shift the LED data line

The strip has *"a documented flicker history — an entire section"*. WS2812s want a data high of about
0.7 × VDD; a 3.3 V ESP driving a 5 V strip sits right on the edge, and it is the single most common
cause of exactly that symptom.

**A 74AHCT125 buffer on the data line** shifts 3.3 V to a clean 5 V and costs almost nothing. Put it
at the ESP end, keep the lead to the first LED short, and add the usual 300–500 Ω series resistor and
a 1000 µF cap across the strip's supply at the injection point.

If the flicker survives that, it is timing rather than levels, and the RMT driver is where to look.

## 5. Size the LED supply for the worst case, not the usual one

99 LEDs at full white is about **5.9 A** at 60 mA each. The firmware budgets 4.5 A and the power
limiter exists precisely because exceeding it *"does not merely dim the strip — it browns out the C3
that is holding the Wi-Fi link"*, so the failure presents as a network fault.

Either specify a supply that can actually deliver the worst case with headroom, or keep the limiter and
accept that white is capped. **What is not acceptable is a supply that sags into the MCU**, and the
clean fix is to stop sharing: one supply for the strip, one for the logic, grounds tied at a single
point. Inject 5 V at both ends of a 99-LED run.

## 6. Make the boards serviceable without dismantling anything

Today's flashing session is the argument. `esptool`'s "hard reset via RTS" is a no-op on a native-USB
board, so every flash needed a physical **RESET** press, and entering download mode needed **BOOT**
held at exactly the right moment — with the board wherever it currently lives.

So: bring USB to the enclosure edge, make BOOT and RESET reachable without opening anything, and label
them. `--after watchdog-reset` removes the need for the reset press once discovered, but nothing
removes the need for BOOT when the firmware has wedged.

## 7. Give each board a fixed address, and say so in one place

The relay node has a static IP; the strip took a DHCP lease and the sunrise action ended up with
`192.168.1.30` written into the relay node's firmware. That works until the lease moves.

**Either static IPs on both, or DHCP reservations in the router** — and whichever it is, one file
should be the place where an address is written down.

## 8. While the walls are open: the sensors that unlock what keeps being asked for

Presence-based automation has come up repeatedly and there is no presence plugin because there is
nothing to sense with. Worth fitting now rather than reopening later:

* **A presence sensor** — mmWave (LD2410 or similar) rather than PIR. PIR sees motion and decides an
  unmoving reader has left; mmWave sees a person sitting still, which is the case that matters in a
  room you work in.
* **Ambient light** — the keyboard light and the strip's brightness are both set by hand today. A
  photodiode makes "bright enough already" answerable.
* **Temperature and humidity** — the fan is switched by schedule and by hand. A thermometer makes it
  switchable by the reason you actually wanted it.

Each is a few rupees and a couple of pins, and each is nearly impossible to retrofit once the
enclosure is closed and mounted.

## 9. Keep the two boards separate

Not everything should be collapsed. The strip controller wants tight, uninterrupted timing and lives
at low voltage; the mains board wants isolation, creepage distance, and a fuse. Putting them on one
board mixes a safety domain with a timing domain and makes both worse.

Two boards, two supplies, one network.

---

## Questions that would change the above

1. **What switches the fan's speed today** — a triac, a capacitor bank, or tapped windings? Still
   worth knowing for the wiring, though no longer for the SSR question, which is closed.
2. **Is the strip a single 99-LED run**, or already split? Injection points depend on it.
3. **How is the enclosure mounted**, and can USB reach an edge?
4. **Is the VC-02 voice module staying?** Voice is halted, and it is the reason the second software
   serial exists at all. If it goes, a whole class of pin pressure goes with it.
5. **Does the AC IR control need line of sight from the same box**, or could an emitter be remoted?
