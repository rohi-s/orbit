//! ESP8266 home-automation bridge — T15, PROJECT_PLAN §6 / RECON §6.2.
//!
//! The NodeMCU at `192.168.1.20` terminates HTTP/IR/voice/schedule input and emits JSON
//! command lines over SoftwareSerial to an Arduino, which drives the hardware through a
//! shift register.
//!
//! ## Three constraints, all of them load-bearing
//!
//! **1. The device has no authentication whatsoever.** `guard()` checks only the `Host`
//! header, as a DNS-rebinding defence. Anything on the LAN can `curl
//! /toggleRelay?relay=1`. The daemon is therefore the **auth boundary**: the automation API
//! binds to loopback, and this module is the only thing that talks to the ESP. Nothing here
//! may ever be exposed to a network listener without authentication in front of it.
//!
//! **2. Relays must not latch simultaneously.** The firmware's own comment: *"several
//! relays latching on the same millisecond is a real inrush/brownout risk on a shared
//! supply."* The ESP staggers its own chained schedule actions by `staggerDs` deciseconds
//! (default 1.5 s). This module enforces the same spacing on its side, because the ESP's
//! stagger applies to *its* queue and nothing stops a caller firing four separate HTTP
//! requests in the same millisecond.
//!
//! **3. State feedback exists now, and it changes what is expressible.** This was the sharpest
//! limitation in the original design: `/api/status` reports clock, uptime, heap, rssi, stagger, boot
//! count, reset reason, queue depth and a log ring, but no relay state — so `/toggleRelay` was the only
//! relay verb, "turn the light on" could not be said, and no profile touching a light could be
//! idempotent.
//!
//! With the Arduino's TX wired back to the NodeMCU's D1 and v1.5 flashed, `/api/state` answers
//! `{"src":"measured","relays":[1,0,1],"fan":3,"fan_src":"intended"}` and `/api/setRelay?relay=N&on=0|1`
//! is absolute. So:
//!
//! * "Turn the light on" **is** expressible, via [`Command::SetRelay`].
//! * Profiles **are** idempotent for lights, and self-correct after someone uses the wall switch,
//!   because the comparison is against the measured line rather than a remembered command.
//! * Fan speed, dimmer mode and AC buttons were always absolute and remain safe to set. Note that fan
//!   state is reported as `intended`, not `measured` — there is no return line for it.
//!
//! [`limitations`](Esp::limitations) is checked live rather than snapshotted, so it stops claiming the
//! gap the moment the device closes it. Nothing here assumes v1.5: `state()` still treats a 404 as
//! "expected on older firmware".
//!
//! ## Scheduling lives on the device after all
//!
//! RECON §6.2 argued the opposite and this module followed it: alarms were **read-only**, because "the
//! daemon has a real clock and no EEPROM to wear out". The user overturned that on 2026-08-26 and the
//! reasoning is better than the reasoning it replaced — see `BACKLOG.md` §0c:
//!
//! * *EEPROM wear* — `saveAlarms()` writes 100 bytes per edit. Reaching a flash endurance limit would
//!   take hundreds of edits a day for years. Not a real constraint.
//! * *The daemon has a real clock* — true, and beside the point, because **the ESP fires with the laptop
//!   off**. That is the whole argument: a schedule that needs this machine awake is not a schedule.
//!
//! So the split is now *clock versus condition*. Time-of-day schedules for relays, fan and AC live on
//! the device, in these ten slots. The profiles engine keeps conditional rules — presence, sunset — and
//! anything the ESP cannot reach, such as the strip. It never gets a clock field, so the two cannot
//! disagree about when something should happen.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, Mutex};

use super::http;

/// Static IP from the firmware. Overridable so a second unit or a test stub can be used.
///
/// The port is appended by [`normalise_host`] if absent. It has to be present by the time
/// this reaches `TcpStream::connect`, which rejects a bare IP with "invalid socket address" —
/// an error that reads like a network problem and is not one. That cost a wrong diagnosis
/// once; the ESP looked unreachable on every network.
const DEFAULT_HOST: &str = "192.168.1.20";
/// The firmware serves on port 80 (`ESP8266WebServer`), and mDNS advertises `_http._tcp:80`.
const DEFAULT_PORT: u16 = 80;

/// Ensure `host` carries a port, since every consumer passes it straight to `connect`.
///
/// Handles the bracketed IPv6 form too — not because the ESP has an IPv6 address, but because
/// `ORBIT_ESP_HOST` is user-supplied and silently mangling `[::1]:80` into `[::1]:80:80`
/// would be a confusing way to fail.
fn normalise_host(h: &str) -> String {
    let has_port = if let Some(rest) = h.strip_prefix('[') {
        // [addr]:port — a colon only counts after the closing bracket.
        rest.split_once(']').is_some_and(|(_, tail)| tail.starts_with(':'))
    } else {
        // Bare IPv6 has many colons and no port; only one colon means host:port.
        h.matches(':').count() == 1
    };
    if has_port { h.to_string() } else { format!("{h}:{DEFAULT_PORT}") }
}
/// Floor for the gap between relay-actuating commands, whatever the device reports.
/// The firmware default is 15 deciseconds; this never goes below it.
const MIN_RELAY_GAP: Duration = Duration::from_millis(1500);
/// The ESP's action queue is 12 deep. Staying under it means a burst is refused here, with
/// a reason, rather than silently dropped on the device.
const MAX_PENDING: usize = 8;

/// What a command physically does. The distinction exists solely to decide whether the
/// inrush stagger applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Actuation {
    /// Latches a relay. Must be staggered.
    Relay,
    /// Infrared only — no relay, no inrush. Safe to send back to back, and rate-limited
    /// only by the handset's own 500 ms debounce.
    Infrared,
    /// Neither: a Wake-on-LAN packet or a read.
    None,
}

/// One command the ESP can actually perform *over HTTP*.
///
/// Deliberately modelled on the endpoints, not on the firmware's internal `runAction(id)`
/// vocabulary. Those 27 action ids are reachable from IR, voice and schedules but are
/// **not** exposed as an HTTP endpoint, so a client-side "action id" API would be inventing
/// a capability the device does not offer. The ids are still accepted by
/// [`Command::from_action_id`] for automation that wants to speak that vocabulary.
/// Where a relay-state reading came from, because the two are worth very different amounts.
///
/// **On this installation the hardware for `Measured` is already fitted**: optocouplers on
/// the Arduino sense the actual line state, so a physical two-way switch changing the load
/// is visible to the firmware. Exposing it is therefore a firmware change only — the Arduino
/// reports its optocoupler readings over SoftwareSerial and the NodeMCU serves them as
/// `/api/state`. No hardware work is required.
///
/// The distinction is kept anyway, because a reading that merely echoes the last command is
/// a different fact from one that observed the circuit, and a caller must never be able to
/// confuse them by accident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateSource {
    /// Only what the Arduino last wrote to the shift register.
    ///
    /// Enough to make profiles idempotent. Not enough to notice that someone flipped a wall
    /// switch, that a relay failed, or that the Arduino rebooted — in all three the intended
    /// state is a confident lie.
    ///
    /// Not what this installation will report; it is the conservative reading applied when
    /// the firmware sends state *without* saying it measured it. Under-claiming is the safe
    /// direction: it costs a redundant toggle, where over-claiming skips a needed one.
    Intended,
    /// Observed from the circuit. Here that means the **optocouplers already wired to the
    /// Arduino**, which read the real line state.
    ///
    /// This is the one that makes a two-way switch work properly. With relays wired in a
    /// two-way configuration the physical switch can change the load independently of the
    /// relay position, so the relay's own position is not the answer — the optocoupler is.
    Measured,
}

/// Relay/fan/dimmer state as reported by the device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EspState {
    pub source: StateSource,
    /// Relay 1-3 → on/off.
    pub relays: std::collections::HashMap<u8, bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fan_speed: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dim_mode: Option<u8>,
    pub read_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "cmd")]
pub enum Command {
    /// Flip relay 1–3. A *toggle* — see constraint 3.
    ToggleRelay { relay: u8 },
    /// Absolute fan speed 0–4.
    FanSpeed { speed: u8 },
    /// Absolute dimmer mode 0–2.
    DimMode { mode: u8 },
    /// AC remote button 0–11, sent over IR.
    AcButton { button: u8 },
    /// Wake-on-LAN magic packet to the laptop.
    WakeLaptop,
    /// **Absolute** relay state. Not usable yet.
    ///
    /// Kept in the vocabulary deliberately rather than added later: every caller that wants
    /// "turn the light on" should be written against this, and get a clear reason for why it
    /// cannot run, instead of being quietly steered into a toggle that means something else.
    /// [`Esp::send`] refuses it with an actionable message until the device reports state.
    SetRelay { relay: u8, on: bool },
}

impl Command {
    pub fn actuation(&self) -> Actuation {
        match self {
            // Relays and the dimmer both switch mains through the shift register.
            Command::ToggleRelay { .. }
            | Command::SetRelay { .. }
            | Command::FanSpeed { .. }
            | Command::DimMode { .. } => Actuation::Relay,
            Command::AcButton { .. } => Actuation::Infrared,
            Command::WakeLaptop => Actuation::None,
        }
    }

    /// Which relays (1–3) this command can change the state of.
    ///
    /// Used only by the false-off filter in [`Esp::state`], to tell "the light we just switched
    /// off is off" from "the measurement glitched again". Deliberately conservative in one
    /// direction and deliberately *empty* in another:
    ///
    /// * [`Command::DimMode`] returns all three, because `dimPower()` on the Arduino flips
    ///   whichever relays are live and the daemon cannot predict which.
    /// * [`Command::FanSpeed`] returns **nothing**, even though it is `Actuation::Relay`. It
    ///   drives the winding-selection relays (`relayState[3..5]`), never the three measured
    ///   ones — and a fan change is precisely when the false-off bursts, so granting it trust
    ///   would whitelist the worst case.
    pub fn relays_touched(&self) -> &'static [u8] {
        match self {
            Command::SetRelay { relay, .. } | Command::ToggleRelay { relay } => match relay {
                1 => &[1],
                2 => &[2],
                3 => &[3],
                _ => &[],
            },
            Command::DimMode { .. } => &[1, 2, 3],
            Command::FanSpeed { .. } | Command::AcButton { .. } | Command::WakeLaptop => &[],
        }
    }

    /// A short phrase naming what this command does, for a caller that wants to report it.
    ///
    /// Written out rather than derived from `Debug`, because this is shown to a person: "relay 2 on"
    /// reads better than `SetRelay { relay: 2, on: true }`, and the automation API answering with a
    /// Rust struct literal would be leaking an implementation detail into a public surface.
    pub fn describe(&self) -> String {
        match self {
            Command::ToggleRelay { relay } => format!("flip relay {relay}"),
            Command::SetRelay { relay, on } => {
                format!("relay {relay} {}", if *on { "on" } else { "off" })
            }
            Command::FanSpeed { speed } => match speed {
                0 => "fan off".to_string(),
                s => format!("fan speed {s}"),
            },
            Command::DimMode { mode } => format!("dimmer mode {mode}"),
            Command::AcButton { button } => format!("AC button {button}"),
            Command::WakeLaptop => "wake the laptop".to_string(),
        }
    }

    /// Whether this command sets an exact state rather than nudging the current one.
    ///
    /// The distinction is what tells a caller whether repeating the command is safe. Only the relay
    /// toggle is non-absolute; everything else names the state it wants.
    pub fn is_absolute(&self) -> bool {
        !matches!(self, Command::ToggleRelay { .. })
    }

    /// Validate here rather than relying on the ESP's 400.
    ///
    /// The device does validate every range and answers `400 Bad Request`, which is good
    /// behaviour — but a rejected command has still travelled the network and occupied the
    /// queue slot. Checking locally makes the error immediate and the reason specific.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Command::ToggleRelay { relay } if !(1..=3).contains(relay) => {
                Err(format!("relay must be 1-3, got {relay}"))
            }
            Command::FanSpeed { speed } if *speed > 4 => {
                Err(format!("fan speed must be 0-4, got {speed}"))
            }
            Command::DimMode { mode } if *mode > 2 => {
                Err(format!("dimmer mode must be 0-2, got {mode}"))
            }
            Command::AcButton { button } if *button > 11 => {
                Err(format!("AC button must be 0-11, got {button}"))
            }
            Command::SetRelay { relay, .. } if !(1..=3).contains(relay) => {
                Err(format!("relay must be 1-3, got {relay}"))
            }
            _ => Ok(()),
        }
    }

    fn path(&self) -> String {
        match self {
            Command::ToggleRelay { relay } => format!("/toggleRelay?relay={relay}"),
            Command::FanSpeed { speed } => format!("/changeSpeed?speed={speed}"),
            Command::DimMode { mode } => format!("/dim?mode={mode}"),
            Command::AcButton { button } => format!("/ACcontrol?button={button}"),
            Command::WakeLaptop => "/wakeSystem".to_string(),
            // Live on this firmware. `/api/setRelay` is absolute: the Arduino compares against its
            // own optocoupler reading and flips only when the line disagrees, so this is idempotent
            // and needs no read-then-write window on our side.
            Command::SetRelay { relay, on } => {
                format!("/api/setRelay?relay={relay}&on={}", u8::from(*on))
            }
        }
    }

    /// Map the firmware's `runAction` id space onto the HTTP endpoints.
    ///
    /// Ids 1–3 mean `ON` and 5–7 mean `OFF`, and both are now **exact**. They used to collapse onto
    /// `ToggleRelay`, which made "turn relay 1 on" flip it off if it happened to be on already — the
    /// firmware exposed only a toggle over HTTP and reported no relay state, so nothing better was
    /// possible.
    ///
    /// `/api/setRelay` closed that gap, and the device confirms it: `/api/state` answers
    /// `{"src":"measured","relays":[…]}`, so the Arduino's optocoupler reading is what the comparison
    /// is made against. The result is idempotent, and it self-corrects after someone uses the wall
    /// switch — neither of which a toggle can claim.
    ///
    /// Verified against the unit at 192.168.1.20 on 2026-08-19: `/api/setRelay?relay=9` answers
    /// `400 Bad relay` (the endpoint exists and validates) while `/setRelay` is a 404.
    pub fn from_action_id(id: u8) -> Result<(Self, Option<&'static str>), String> {
        match id {
            0 => Ok((Command::WakeLaptop, None)),
            1..=3 => Ok((Command::SetRelay { relay: id, on: true }, None)),
            5..=7 => Ok((Command::SetRelay { relay: id - 4, on: false }, None)),
            4 => Ok((Command::DimMode { mode: 0 }, None)),
            8 => Ok((Command::DimMode { mode: 1 }, None)),
            9 => Ok((Command::DimMode { mode: 2 }, None)),
            10..=14 => Ok((Command::FanSpeed { speed: id - 10 }, None)),
            15..=26 => Ok((Command::AcButton { button: id - 15 }, None)),
            other => Err(format!(
                "action id {other} is outside the firmware's 0-26 vocabulary"
            )),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EspStatus {
    pub reachable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Verbatim from `/api/status`, so nothing is lost in translation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stagger_ds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_depth: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ntp_locked: Option<bool>,
}

struct Job {
    cmd: Command,
    done: tokio::sync::oneshot::Sender<Result<(), String>>,
}

pub struct Esp {
    host: String,
    tx: mpsc::Sender<Job>,
    /// Device-reported stagger, refreshed from `/api/status`. Preferring the device's own
    /// figure over a constant means a user who raises it via `/api/setStagger` is obeyed.
    stagger: Arc<Mutex<Duration>>,
    /// The last relay reading trustworthy enough to publish. See [`Esp::state`] — the
    /// Arduino emits a false all-off between 3% and 20% of the time depending on load, and
    /// this is what it is compared against.
    believed_relays: Mutex<Option<std::collections::HashMap<u8, bool>>>,
    /// An off-claiming reading waiting for a second, agreeing read before it is believed.
    pending_off: Mutex<Option<std::collections::HashMap<u8, bool>>>,
    /// Relays the daemon itself commanded recently, and when. An off for one of these needs
    /// no confirmation — we know why it is off. See [`COMMAND_TRUST`].
    commanded: Arc<Mutex<Vec<(u8, Instant)>>>,
    /// How many suspect readings have been dropped. Exposed rather than hidden: if the
    /// firmware is ever fixed this should fall to zero, and if it climbs, something changed.
    suppressed: std::sync::atomic::AtomicU64,
}

/// How long a relay we just commanded is allowed to report *off* without confirmation.
///
/// Covers the settle-and-read that `plugin::lights` does after an actuation (400 ms plus the
/// device's stagger, so ~1.9 s at the default 15 deciseconds) with room to spare. Without this
/// the user's own "turn the light off" would take an extra poll to appear, which is a worse
/// bug than the one being fixed.
const COMMAND_TRUST: Duration = Duration::from_secs(4);

/// Which relays `fresh` claims switched off, relative to `believed`.
///
/// The whole filter turns on this one asymmetry, so it is a named function with tests rather
/// than an inline condition: the Arduino's defect can only ever fabricate an *off*, never an
/// *on*. A relay appearing for the first time is not an off, and neither is a relay that was
/// already off — only a true→false transition counts. Returning the set rather than a bool
/// lets the caller ask the sharper question of whether *we* commanded exactly those.
fn claimed_offs(
    believed: Option<&std::collections::HashMap<u8, bool>>,
    fresh: &std::collections::HashMap<u8, bool>,
) -> Vec<u8> {
    let Some(prev) = believed else {
        // Nothing to compare against, so nothing can have flickered yet.
        return Vec::new();
    };
    let mut offs: Vec<u8> = fresh
        .iter()
        .filter(|(n, on)| !**on && prev.get(n) == Some(&true))
        .map(|(n, _)| *n)
        .collect();
    offs.sort_unstable();
    offs
}

impl Esp {
    pub fn new() -> Arc<Self> {
        Self::with_host(
            std::env::var("ORBIT_ESP_HOST").unwrap_or_else(|_| DEFAULT_HOST.to_string()),
        )
    }

    pub fn with_host(host: String) -> Arc<Self> {
        let host = normalise_host(&host);
        let (tx, mut rx) = mpsc::channel::<Job>(MAX_PENDING);
        let stagger = Arc::new(Mutex::new(MIN_RELAY_GAP));
        let commanded: Arc<Mutex<Vec<(u8, Instant)>>> = Arc::new(Mutex::new(Vec::new()));

        let worker_host = host.clone();
        let worker_stagger = stagger.clone();
        let worker_commanded = commanded.clone();
        // ONE worker, draining sequentially. This is the enforcement point for constraint
        // 2: with a single consumer there is no arrangement of callers that can make two
        // relay commands leave here at the same moment.
        tokio::spawn(async move {
            let mut last_relay: Option<Instant> = None;
            while let Some(job) = rx.recv().await {
                if job.cmd.actuation() == Actuation::Relay {
                    let gap = *worker_stagger.lock().await;
                    if let Some(prev) = last_relay {
                        let since = prev.elapsed();
                        if since < gap {
                            let wait = gap - since;
                            tracing::debug!(
                                ms = wait.as_millis(),
                                "holding back a relay command for the inrush stagger"
                            );
                            tokio::time::sleep(wait).await;
                        }
                    }
                    last_relay = Some(Instant::now());
                }
                let path = job.cmd.path();
                let result = match http::get(&worker_host, &path).await {
                    Ok(r) if r.status == 200 => {
                        tracing::info!(cmd = ?job.cmd, "esp command sent");
                        Ok(())
                    }
                    Ok(r) => Err(format!(
                        "the ESP refused {path} with HTTP {} — it validates argument \
                         ranges, so this is out of range or unsupported by this firmware \
                         generation. Body: {}",
                        r.status,
                        r.body.chars().take(200).collect::<String>()
                    )),
                    Err(e) => Err(format!("cannot reach the ESP at {worker_host}: {e}")),
                };
                // Record what we just touched, so the false-off filter in `state()` can tell a
                // light we switched off from a measurement glitch. Only on success: a command
                // the ESP refused changed nothing and must not excuse a later bad reading.
                if result.is_ok() {
                    let touched = job.cmd.relays_touched();
                    if !touched.is_empty() {
                        let now = Instant::now();
                        let mut log = worker_commanded.lock().await;
                        log.retain(|(_, at)| now.duration_since(*at) < COMMAND_TRUST);
                        log.extend(touched.iter().map(|r| (*r, now)));
                    }
                }
                let _ = job.done.send(result);
            }
        });

        Arc::new(Self {
            host,
            tx,
            stagger,
            believed_relays: Mutex::new(None),
            pending_off: Mutex::new(None),
            commanded,
            suppressed: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// How many suspect relay readings have been dropped since start-up.
    pub fn suppressed_readings(&self) -> u64 {
        self.suppressed.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// Queue one command and wait for its result.
    ///
    /// Refuses rather than blocks when the queue is full: a caller stuck behind eight
    /// staggered relay commands is 12 seconds from being served, and a timeout it cannot
    /// explain is worse than an immediate reason.
    pub async fn send(&self, cmd: Command) -> Result<(), String> {
        cmd.validate()?;
        // Refused here rather than in `validate`, because this is not a malformed command —
        // it is a well-formed one the *device* cannot honour yet. The distinction matters for
        // the day it can: only this check is removed.
        // An absolute set goes straight to the device, and the comparison happens *there*.
        //
        // The first version of this read /api/state and then issued a toggle only if the state
        // differed. That was a worse design, discovered by reading the firmware: the Arduino's
        // `{"ON":n}` and `{"OFF":n}` have always been absolute, because that board checks its own
        // optocouplers and flips the relay only when the line disagrees. NodeMCU v1.5 exposes that
        // as `/api/setRelay`, so the decision is made where the measurement is, in one round trip,
        // with no window between reading and acting.
        //
        // It is idempotent, and it self-corrects after someone uses the wall switch, because the
        // comparison is against the measured line rather than a remembered command.
        self.send_queued(cmd).await
    }

    /// Queue a command without the SetRelay pre-flight. Split out so `send`'s absolute-set
    /// path can reuse the queue — and so the inrush stagger applies to it identically.
    async fn send_queued(&self, cmd: Command) -> Result<(), String> {
        let (done, wait) = tokio::sync::oneshot::channel();
        self.tx.try_send(Job { cmd, done }).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => format!(
                "{MAX_PENDING} commands are already queued. Relay commands are spaced by \
                 the inrush stagger, so the queue drains slowly on purpose — this is the \
                 brownout guard working, not a fault."
            ),
            mpsc::error::TrySendError::Closed(_) => {
                "the ESP worker task has stopped".to_string()
            }
        })?;
        wait.await.map_err(|_| "the ESP worker dropped the command".to_string())?
    }

    /// Read-only. Safe to poll, and the only ESP call that is.
    pub async fn status(&self) -> EspStatus {
        match http::get(&self.host, "/api/status").await {
            Err(e) => EspStatus {
                reachable: false,
                reason: Some(format!(
                    "cannot reach the ESP at {}: {e}. It has a static IP, so this usually \
                     means the laptop is on a different subnet — the office network cannot \
                     route to the home LAN (RECON: 100% loss between office subnets).",
                    self.host
                )),
                ..Default::default()
            },
            Ok(r) if r.status != 200 => EspStatus {
                reachable: false,
                reason: Some(format!("/api/status answered HTTP {}", r.status)),
                ..Default::default()
            },
            Ok(r) => match serde_json::from_str::<serde_json::Value>(&r.body) {
                Err(e) => EspStatus {
                    reachable: true,
                    reason: Some(format!("/api/status was not JSON: {e}")),
                    ..Default::default()
                },
                Ok(v) => {
                    // Adopt the device's own stagger, never going below the firmware floor.
                    let ds = v["stag"].as_u64().map(|d| d as u32);
                    if let Some(d) = ds {
                        let dev = Duration::from_millis(u64::from(d) * 100);
                        *self.stagger.lock().await = dev.max(MIN_RELAY_GAP);
                    }
                    EspStatus {
                        reachable: true,
                        reason: None,
                        stagger_ds: ds,
                        queue_depth: v["q"].as_u64().map(|q| q as u32),
                        ntp_locked: v["sync"].as_i64().map(|s| s == 1),
                        raw: Some(v),
                    }
                }
            },
        }
    }

    /// Relay/fan/dimmer state, if this firmware reports any.
    ///
    /// Reporting only. It is deliberately *not* a precondition for absolute relay control any
    /// more — `/api/setRelay` compares against the optocouplers on the device, so control works
    /// even while this returns nothing.
    ///
    /// `None` means the endpoint does not exist, which is the case today. Deliberately not an
    /// error: "this firmware cannot tell me" is a normal, permanent answer for the current
    /// build, and treating it as a failure would put a scary line in the log every time
    /// anything asked.
    ///
    /// When `/api/state` does land it is expected to answer something like
    /// `{"src":"intended","relays":[1,0,1],"fan":2,"dim":0}`. `src` is what decides
    /// [`StateSource`]; an absent `src` is read as `intended`, since a firmware that reports
    /// state without saying it measured it has almost certainly reported what it last wrote.
    /// The device's state, with a false all-off filtered out.
    ///
    /// ## Why this is not just a parse
    ///
    /// The Arduino reports relays as *measured* from optocouplers, which is what makes
    /// "turn the light on" idempotent and lets a wall switch be noticed. But the measurement
    /// has a defect, found by polling `/api/state` at 12 Hz for 28 s while the room was
    /// untouched: **9 of 293 readings (3.1%) came back `[0,0,0]` — every relay off at once —
    /// while the true state was `[1,0,1]` throughout.**
    ///
    /// The cause is in `ARDUINO_v1.5.ino` and worth stating, because it decides the shape of
    /// this filter. `optoStates[i]` is not a level, it is "did I see a LOW pulse from this
    /// optocoupler within the last `OFF_THRESHOLD` (100 ms)" — the optocoupler pulses at
    /// twice mains frequency while the line is live. `getOptoState()` is called inside a
    /// `loopIntervalTime` (50 ms) gate, so there are only **two** sampling opportunities per
    /// threshold window, and all three relays are tested against the same `now`. Starve the
    /// sampler for one extra cycle and *every* relay that was on flips to false together.
    /// Plenty starves it: a 96-byte state line at 9600 baud blocks ~33 ms once the AVR's
    /// 64-byte TX buffer fills, `Serial.readStringUntil('\n')` can block for its default
    /// 1000 ms timeout, and an IR send blocks for tens of ms. Which is why the burst is worst
    /// around a fan change — that generates all three at once.
    ///
    /// ## The rate is not fixed, and that ruled out the obvious filter
    ///
    /// The first attempt here re-read after 400 ms and required the two reads to agree, sized
    /// against an observed glitch length of 90–190 ms. A/B measurement killed it: with a
    /// second poller running the raw rate rose to **67 of 327 reads (20.5%)** and individual
    /// glitches lasted **1.2–2.3 seconds**, so the confirming read landed *inside* the same
    /// glitch and agreed with it. That filter only cut the rate 3.4× (20.5% → 6.1%).
    ///
    /// The reason is a feedback loop worth naming: **reading the state is what corrupts the
    /// state.** Every `/api/state` makes the NodeMCU talk to the Arduino over the same 9600
    /// baud line that starves the sampler, so polling harder makes it worse — and a filter
    /// that answers a suspect read by immediately issuing another read feeds the thing it is
    /// trying to survive.
    ///
    /// ## What it does instead
    ///
    /// The mechanism is one-directional: a stalled sampler can only ever fabricate an **off**,
    /// because an "on" requires actually observing a LOW pulse and no amount of stalling
    /// invents one. So:
    ///
    /// * A reading that turns a relay **on** is published immediately — it cannot be this bug,
    ///   and it retires any pending candidate, since a relay reading on again proves the off
    ///   before it was false.
    /// * A relay **we commanded** off within [`COMMAND_TRUST`] is published immediately. We
    ///   know why it is off, and making the user wait for confirmation of their own button
    ///   press would be a worse bug than the one being fixed. Note [`Command::relays_touched`]
    ///   deliberately grants a fan command *nothing*: it does not touch the measured relays,
    ///   and a fan change is exactly when the false-off bursts.
    /// * Any other off is held until the **next scheduled read agrees** — no extra request, so
    ///   the feedback loop is not fed. Costs one poll interval (~2 s) of latency on an
    ///   uncommanded off, e.g. someone using the wall switch. A late truth beats a fast lie.
    ///
    /// `fan` and `dim` are always passed straight through and never delayed: they are derived
    /// from `relayState[]` rather than the optocouplers, and the measurement confirms it — the
    /// fan read correctly through every single glitch.
    ///
    /// This is mitigation, not a cure, and the honest bound is that a glitch spanning two
    /// consecutive polls still surfaces. **The real fix is the firmware**, and it is written:
    /// `ARDUINO_v1.6` hoists `getOptoState()` out of the 50 ms gate, which makes it free and
    /// removes the starvation entirely. The Arduino is flashed over USB by hand, so this keeps
    /// the UI honest until then, and [`Esp::suppressed_readings`] is how to tell whether it is
    /// still needed — after v1.6 it should stop climbing. See `docs/WORK_IN_PROGRESS.md`.
    pub async fn state(&self) -> Option<EspState> {
        let fresh = self.read_state_once().await?;

        let mut believed = self.believed_relays.lock().await;
        let mut pending = self.pending_off.lock().await;

        let offs = claimed_offs(believed.as_ref(), &fresh.relays);
        if offs.is_empty() {
            // Nothing went off, so this cannot be the bug. Publish, and drop any candidate —
            // a relay reading as on again is proof the off that produced it was never real.
            *believed = Some(fresh.relays.clone());
            *pending = None;
            return Some(fresh);
        }

        // Did we ask for these? Then we already know why they are off, and making the user
        // wait for confirmation of their own button press would be its own bug.
        let now = Instant::now();
        {
            let mut commanded = self.commanded.lock().await;
            commanded.retain(|(_, at)| now.duration_since(*at) < COMMAND_TRUST);
            if offs.iter().all(|r| commanded.iter().any(|(c, _)| c == r)) {
                *believed = Some(fresh.relays.clone());
                *pending = None;
                return Some(fresh);
            }
        }

        // An uncommanded off. Believe it only once a second, separate read agrees.
        if pending.as_ref() == Some(&fresh.relays) {
            *believed = Some(fresh.relays.clone());
            *pending = None;
            return Some(fresh);
        }

        *pending = Some(fresh.relays.clone());
        let n = self.suppressed.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        tracing::debug!(
            suppressed = n,
            relays = ?offs,
            "held back an unconfirmed relay off; waiting for the next read to agree"
        );
        // Hold the relays, take everything else from the fresh read. `fan` and `dim` come from
        // `relayState[]` rather than the optocouplers and are unaffected by this bug — the
        // measurement confirmed it, the fan read correctly through all 9 glitches — so a fan
        // change must never be delayed by a relay glitch that landed in the same reading.
        Some(EspState {
            relays: believed.clone().unwrap_or_else(|| fresh.relays.clone()),
            ..fresh
        })
    }

    /// One raw `/api/state` read, with no flicker filtering. See [`Esp::state`].
    async fn read_state_once(&self) -> Option<EspState> {
        let r = http::get(&self.host, "/api/state").await.ok()?;
        if r.status == 404 {
            return None; // expected on current firmware
        }
        if r.status != 200 {
            tracing::debug!(status = r.status, "/api/state answered unexpectedly");
            return None;
        }
        let v: serde_json::Value = serde_json::from_str(&r.body).ok()?;
        let source = match v["src"].as_str() {
            Some("measured") => StateSource::Measured,
            _ => StateSource::Intended,
        };
        let mut relays = std::collections::HashMap::new();
        if let Some(arr) = v["relays"].as_array() {
            for (i, x) in arr.iter().enumerate() {
                // 1-indexed on the wire and in every endpoint, so keep that here rather than
                // introducing a second convention nobody would remember.
                relays.insert((i + 1) as u8, x.as_i64().unwrap_or(0) != 0);
            }
        }
        Some(EspState {
            source,
            relays,
            fan_speed: v["fan"].as_u64().map(|x| x as u8),
            dim_mode: v["dim"].as_u64().map(|x| x as u8),
            read_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        })
    }

    /// Write one schedule slot.
    ///
    /// `slot` is 0-9, the ten EEPROM records the firmware keeps. `days` is a bitmask the firmware masks
    /// with `0x7F`, and `actions` is its own action vocabulary — 0-14 for relays, dim modes and fan
    /// speeds, 15-26 for the AC buttons, chained up to four deep.
    ///
    /// Sent as a query string because that is the interface the firmware exposes (`/api/saveAlarm`), and
    /// the actions travel comma-separated because that is what its parser reads. Nothing is validated
    /// twice: the firmware clamps hour, minute and every action id itself, and a second set of limits
    /// here would be a second thing to keep in step with a device that is the authority on its own
    /// vocabulary.
    ///
    /// **Writing a slot clears its fire record on the device**, so a schedule edited after today's time
    /// has passed still runs today. That is the firmware's behaviour and it is the right one; it is
    /// mentioned here because it is invisible from this side.
    pub async fn save_alarm(
        &self,
        slot: u8,
        enabled: bool,
        hour: u8,
        minute: u8,
        days: u8,
        one_time: bool,
        actions: &[u8],
    ) -> Result<(), String> {
        if slot > 9 {
            return Err("there are ten slots, 0-9".into());
        }
        if actions.is_empty() || actions.len() > 4 {
            return Err("a schedule needs between one and four actions".into());
        }
        let list = actions
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let path = format!(
            "/api/saveAlarm?id={slot}&en={}&h={hour}&m={minute}&d={days}&ot={}&a={list}",
            if enabled { 1 } else { 0 },
            if one_time { 1 } else { 0 },
        );
        match http::get(&self.host, &path).await {
            Err(e) => Err(format!("cannot reach the ESP: {e}")),
            Ok(r) if r.status != 200 => {
                Err(format!("/api/saveAlarm answered HTTP {}: {}", r.status, r.body.trim()))
            }
            Ok(_) => Ok(()),
        }
    }

    /// Clear one slot, or every slot when `slot` is `None`.
    pub async fn clear_alarm(&self, slot: Option<u8>) -> Result<(), String> {
        let path = match slot {
            Some(s) if s > 9 => return Err("there are ten slots, 0-9".into()),
            Some(s) => format!("/api/clearAlarm?id={s}"),
            None => "/api/clearAlarms".to_string(),
        };
        match http::get(&self.host, &path).await {
            Err(e) => Err(format!("cannot reach the ESP: {e}")),
            Ok(r) if r.status != 200 => {
                Err(format!("{path} answered HTTP {}: {}", r.status, r.body.trim()))
            }
            Ok(_) => Ok(()),
        }
    }

    /// Existing on-device schedules. Writable since 2026-08-26 — see the module note.
    pub async fn alarms(&self) -> Result<serde_json::Value, String> {
        match http::get(&self.host, "/api/getAlarms").await {
            Err(e) => Err(format!("cannot reach the ESP: {e}")),
            Ok(r) if r.status != 200 => Err(format!("/api/getAlarms answered HTTP {}", r.status)),
            Ok(r) => serde_json::from_str(&r.body)
                .map_err(|e| format!("/api/getAlarms was not JSON: {e}")),
        }
    }

    /// What this integration cannot do, in words, for the limitations list.
    ///
    /// Async because the reporting gap is checked **live**. It closes the moment the Arduino's
    /// return wire is connected and v1.5 is flashed, and a startup snapshot would keep claiming it
    /// for the rest of the session — the same stale-reason problem that made `plugin-cost` insist
    /// no phone had reported while the report sat in memory.
    pub async fn limitations(&self) -> Vec<String> {
        let mut v = Vec::new();
        // Unreachable and unwired are different problems, and saying the wrong one sends someone to
        // the wrong place.
        //
        // This used to report "does not report relay state yet … one wire and the Arduino v1.5 flash"
        // whenever `/api/state` came back empty — including when the ESP was simply on another network.
        // That wire *is* connected and v1.5 *is* flashed (verified: `{"src":"measured","relays":[1,0,1]}`),
        // so on a laptop away from home the message confidently described a hardware task that was
        // already done.
        if self.state().await.is_none() {
            let reachable = self.status().await.reachable;
            if !reachable {
                v.push(format!(
                    "home automation: the ESP at {} is not reachable from this network, so nothing \
                     about the room can be read or changed. This says nothing about the device — it \
                     is most likely on the home network and this laptop is not.",
                    self.host
                ));
            } else {
                v.push(format!(
                    "home automation: the ESP at {} answers but does not report relay state, so \
                     `orbitctl` cannot show what the lights are doing. Absolute control still works — \
                     /api/setRelay compares against the optocouplers on the device. What is missing is \
                     the reporting direction: one wire (Arduino D1 -> level shifter -> NodeMCU D1) and \
                     the Arduino v1.5 flash.",
                    self.host
                ));
            }
        }
        v.push(
            "home automation: the ESP has no authentication of any kind. The daemon is the \
             auth boundary; the automation API binds to loopback only and must never be \
             exposed without something authenticating in front of it."
                .to_string(),
        );
        v
    }

    /// Read-only reachability check.
    ///
    /// **Deliberately actuates nothing.** The firmware documents a real inrush/brownout
    /// risk from relays latching together, so there is no version of a self-test that
    /// toggles hardware in a loop. This reads `/api/status` and `/api/getAlarms` and stops.
    pub async fn self_test(&self) -> String {
        let s = self.status().await;
        if !s.reachable {
            return format!("FAIL — {}", s.reason.unwrap_or_default());
        }
        let alarms = match self.alarms().await {
            Ok(a) => format!(
                "{} schedule slot(s) readable",
                a.as_array().map(|x| x.len()).unwrap_or(0)
            ),
            Err(e) => format!("alarms unreadable: {e}"),
        };
        let state = match self.state().await {
            None => "no /api/state — absolute relay control unavailable (see limitations)"
                .to_string(),
            Some(st) => format!(
                "/api/state present, source={:?} — absolute relay control IS available{}",
                st.source,
                if st.source == StateSource::Intended {
                    ". Note: intended state cannot detect a manual wall-switch override"
                } else {
                    ""
                }
            ),
        };
        format!(
            "PASS (read-only) — ESP reachable at {}. NTP {}, stagger {} ds, queue depth {}. \
             {alarms}.\n{state}\nNothing was actuated: the firmware documents an \
             inrush/brownout risk, so no self-test toggles hardware.",
            self.host,
            match s.ntp_locked {
                Some(true) => "locked",
                Some(false) => "NOT locked (schedules are frozen until it is)",
                None => "unknown",
            },
            s.stagger_ds.map(|d| d.to_string()).unwrap_or_else(|| "?".into()),
            s.queue_depth.map(|q| q.to_string()).unwrap_or_else(|| "?".into()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relays(v: [bool; 3]) -> std::collections::HashMap<u8, bool> {
        (1u8..=3).zip(v).collect()
    }

    /// The exact reading that made the phone's light indicators flicker.
    ///
    /// Measured on the real board: 9 of 293 reads at 12 Hz came back `[0,0,0]` while the truth
    /// was `[1,0,1]`. If this stops being treated as suspect, that flicker is back.
    #[test]
    fn the_false_all_off_is_treated_as_suspect() {
        let believed = relays([true, false, true]);
        assert_eq!(claimed_offs(Some(&believed), &relays([false, false, false])), vec![1, 3]);
    }

    /// A fan command must grant no relay trust at all.
    ///
    /// This is the user-reported bug in one test. Fan speed drives the winding-selection
    /// relays (`relayState[3..5]`), never the three measured ones — and a fan change is
    /// exactly when the false-off bursts, so whitelisting it would whitelist the worst case.
    #[test]
    fn a_fan_command_excuses_no_relay_off() {
        assert!(Command::FanSpeed { speed: 2 }.relays_touched().is_empty());
        assert!(Command::FanSpeed { speed: 0 }.relays_touched().is_empty());
        assert!(Command::AcButton { button: 3 }.relays_touched().is_empty());
        assert!(Command::WakeLaptop.relays_touched().is_empty());
    }

    /// A relay command excuses an off for exactly that relay, so the user's own button press
    /// appears at once instead of waiting a poll for confirmation.
    #[test]
    fn a_relay_command_excuses_its_own_relay_only() {
        assert_eq!(Command::SetRelay { relay: 2, on: false }.relays_touched(), &[2]);
        assert_eq!(Command::ToggleRelay { relay: 3 }.relays_touched(), &[3]);
        // The dimmer flips whichever relays are live and the daemon cannot predict which, so
        // it must excuse all three or it would fight its own command.
        assert_eq!(Command::DimMode { mode: 0 }.relays_touched(), &[1, 2, 3]);
    }

    /// A relay coming *on* is published without waiting, because a starved sampler cannot
    /// invent an "on" — that needs a real optocoupler pulse. Delaying these would add latency
    /// for nothing.
    #[test]
    fn a_relay_switching_on_is_never_suspect() {
        let believed = relays([false, false, false]);
        assert!(claimed_offs(Some(&believed), &relays([true, false, false])).is_empty());
        let believed = relays([true, false, false]);
        assert!(claimed_offs(Some(&believed), &relays([true, true, true])).is_empty());
    }

    /// An unchanged reading is not an off, however many relays are off in it. Otherwise every
    /// poll of a dark room would pay the confirmation delay.
    #[test]
    fn an_unchanged_reading_is_not_an_off() {
        for state in [[false, false, false], [true, false, true], [true, true, true]] {
            let believed = relays(state);
            assert!(claimed_offs(Some(&believed), &relays(state)).is_empty());
        }
    }

    /// The first read after start-up has nothing to compare against, so it must be believed
    /// rather than held back — otherwise the first thing the UI ever shows is stale by 400 ms
    /// for no reason.
    #[test]
    fn the_first_reading_is_taken_at_face_value() {
        assert!(claimed_offs(None, &relays([false, false, false])).is_empty());
    }

    /// One relay going off while another comes on still counts, because the mechanism turns off
    /// every relay that *was* on and says nothing about the others. Being conservative here
    /// costs one re-read; being permissive costs a visible flicker.
    #[test]
    fn a_mixed_transition_containing_an_off_is_suspect() {
        let believed = relays([true, false, false]);
        assert_eq!(claimed_offs(Some(&believed), &relays([false, true, false])), vec![1]);
    }

    /// The firmware's ON and OFF ids must produce an absolute set, not a flip.
    ///
    /// This is the behaviour that changed when the Arduino's TX was wired back to the NodeMCU's D1 and
    /// v1.5 was flashed. Before that, "turn relay 1 on" was compiled down to `/toggleRelay?relay=1`, so
    /// asking for ON twice turned the light off — and any profile that touched a light could not be run
    /// twice. If someone reintroduces the toggle mapping, this fails.
    #[test]
    fn on_and_off_action_ids_are_absolute_not_toggles() {
        for (id, relay) in [(1u8, 1u8), (2, 2), (3, 3)] {
            let (cmd, caveat) = Command::from_action_id(id).expect("valid id");
            assert_eq!(cmd, Command::SetRelay { relay, on: true }, "id {id} should be ON");
            assert!(caveat.is_none(), "id {id} should carry no lossiness caveat");
        }
        for (id, relay) in [(5u8, 1u8), (6, 2), (7, 3)] {
            let (cmd, caveat) = Command::from_action_id(id).expect("valid id");
            assert_eq!(cmd, Command::SetRelay { relay, on: false }, "id {id} should be OFF");
            assert!(caveat.is_none(), "id {id} should carry no lossiness caveat");
        }
    }

    /// An absolute set must reach `/api/setRelay`, which is what makes it idempotent.
    #[test]
    fn set_relay_uses_the_absolute_endpoint() {
        assert_eq!(
            Command::SetRelay { relay: 2, on: true }.path(),
            "/api/setRelay?relay=2&on=1"
        );
        assert_eq!(
            Command::SetRelay { relay: 3, on: false }.path(),
            "/api/setRelay?relay=3&on=0"
        );
        // The toggle is still reachable for callers that genuinely want a flip.
        assert_eq!(Command::ToggleRelay { relay: 1 }.path(), "/toggleRelay?relay=1");
    }

    /// Every relay-latching command must be classified as such, or the inrush stagger is skipped.
    ///
    /// `SetRelay` is the one most easily forgotten here, being newer than the rest. The firmware's own
    /// comment warns that several relays latching in the same millisecond is a brownout risk on a shared
    /// supply, so a command that bypasses the stagger is a hardware problem, not a style one.
    #[test]
    fn an_absolute_set_is_still_staggered_like_a_relay() {
        assert_eq!(
            Command::SetRelay { relay: 1, on: true }.actuation(),
            Actuation::Relay
        );
        assert_eq!(Command::ToggleRelay { relay: 1 }.actuation(), Actuation::Relay);
        // Infrared has no relay and no inrush, so it is deliberately not staggered.
        assert_eq!(Command::AcButton { button: 0 }.actuation(), Actuation::Infrared);
    }

    #[test]
    fn a_bad_relay_number_is_refused_before_it_reaches_the_network() {
        assert!(Command::SetRelay { relay: 0, on: true }.validate().is_err());
        assert!(Command::SetRelay { relay: 9, on: true }.validate().is_err());
        assert!(Command::SetRelay { relay: 2, on: true }.validate().is_ok());
    }
}
