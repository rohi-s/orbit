//! Profiles — T17, PROJECT_PLAN §6.
//!
//! A profile is an ordered list of steps applied to the things Orbit can drive. Work,
//! Movie, Away, Guest, Presentation ship as defaults; the file is user-editable and is the
//! intended way to add more, because a profile is configuration rather than code.
//!
//! ## Idempotence, and why the defaults avoid relays
//!
//! The ESP exposes `/toggleRelay`, a *toggle*, and reports no relay state (see
//! `integration/esp.rs`). So a step that flips a relay does something **different the
//! second time it runs** — apply "Movie" twice and the lights come back on.
//!
//! Rather than hide that, this module:
//!
//! * marks any profile containing a relay step as `idempotent: false`,
//! * says so in the run result, every time, not just the first,
//! * and ships **no default profile that toggles a relay**. The defaults use only controls
//!   that are genuinely absolute — HyperHDR colour and effects, fan speed, dimmer mode, AC
//!   buttons.
//!
//! Someone who wants a light in a profile can add it and will be told what they are
//! getting. That is a better trade than a profile that silently does the wrong thing on
//! every second invocation.
//!
//! ## The good ending
//!
//! `Step::SetRelay` is the way out, and it does **not** cost idempotence: it reads the true
//! line state and acts only if the state differs. It needs `/api/state`, which is a
//! firmware-only change on this installation — the optocouplers wired to the Arduino already
//! observe the real line, including changes made at the physical two-way switch, so the
//! reading is measured rather than merely remembered. Once that endpoint exists, the default
//! profiles below should gain their light steps and this caveat mostly goes away.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::integration::esp::{Command, Esp};
use crate::integration::hyperhdr::DEFAULT_PRIORITY;
use crate::integration::light::Light;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// Solid ambient colour, held until something clears it.
    LightColor { rgb: [u8; 3] },
    LightEffect { name: String },
    /// Hand the lights back to the screen grabber.
    LightClear,
    /// Absolute fan speed 0-4.
    FanSpeed { speed: u8 },
    /// Absolute dimmer mode 0-2.
    DimMode { mode: u8 },
    /// AC remote button 0-11 (infrared, no relay).
    AcButton { button: u8 },
    /// Flip a relay. Not idempotent — see the module note.
    ToggleRelay { relay: u8 },
    /// Set a light to an absolute state. **Idempotent**, and the preferred way to put a
    /// light in a profile.
    ///
    /// Live on this installation as of 2026-08-19: the Arduino's TX is wired to the NodeMCU's D1 and
    /// v1.5 is flashed, so `/api/state` answers `{"src":"measured",…}` and `/api/setRelay` is absolute.
    /// The optocouplers read the true line, so this also corrects the room after someone uses the
    /// physical two-way switch — a toggle would invert it instead.
    ///
    /// Older firmware is still handled: the step fails with that explanation and the rest of the profile
    /// still runs.
    SetRelay { relay: u8, on: bool },
    /// Wake-on-LAN to the laptop.
    WakeLaptop,
    /// Pause between steps. Rarely needed: relay spacing is enforced by the ESP client
    /// itself, so this is for deliberate theatre (lights, then AC a beat later), not safety.
    Wait { ms: u64 },
}

impl Step {
    /// Does this step make the profile non-idempotent?
    ///
    /// `SetRelay` deliberately does **not** count. It reads the state and acts only if the
    /// state differs, so running it twice is indistinguishable from running it once — which
    /// is the entire definition. `ToggleRelay` does count, because a flip has no target.
    fn breaks_idempotence(&self) -> bool {
        matches!(self, Step::ToggleRelay { .. })
    }

    fn describe(&self) -> String {
        match self {
            Step::LightColor { rgb } => format!("lights → rgb({}, {}, {})", rgb[0], rgb[1], rgb[2]),
            Step::LightEffect { name } => format!("lights → effect {name:?}"),
            Step::LightClear => "lights → release to the screen grabber".into(),
            Step::FanSpeed { speed } => format!("fan → speed {speed}"),
            Step::DimMode { mode } => format!("dimmer → mode {mode}"),
            Step::AcButton { button } => format!("AC → button {button}"),
            Step::ToggleRelay { relay } => format!("relay {relay} → FLIP (not absolute)"),
            Step::SetRelay { relay, on } => {
                format!("relay {relay} := {} (absolute, idempotent)", if *on { "on" } else { "off" })
            }
            Step::WakeLaptop => "wake-on-LAN → laptop".into(),
            Step::Wait { ms } => format!("wait {ms} ms"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub description: String,
    pub steps: Vec<Step>,
}

impl Profile {
    pub fn idempotent(&self) -> bool {
        !self.steps.iter().any(|s| s.breaks_idempotence())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepResult {
    pub step: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunResult {
    pub profile: String,
    pub applied: usize,
    pub failed: usize,
    pub idempotent: bool,
    /// Present whenever `idempotent` is false. Repeated on every run on purpose — a warning
    /// shown once is a warning nobody sees at the moment it matters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub steps: Vec<StepResult>,
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit").join("profiles.json")
}

/// The shipped set.
///
/// Every one of these is idempotent: no relay steps, by the reasoning in the module note.
/// The AC button numbers are intentionally left out of most profiles — the handset uses
/// rolling codes and the firmware keeps its index in step by routing all input through the
/// same path, so guessing a button here would desynchronise a device nobody asked us to
/// touch.
pub fn defaults() -> Vec<Profile> {
    vec![
        Profile {
            name: "work".into(),
            description: "Neutral bright ambient light, fan low. For sitting at the desk."
                .into(),
            steps: vec![
                Step::LightColor { rgb: [255, 214, 170] },
                Step::FanSpeed { speed: 1 },
            ],
        },
        Profile {
            name: "movie".into(),
            description: "Hand the lights to the screen grabber so they follow what is on \
                          screen, and quieten the fan."
                .into(),
            // LightClear rather than a colour: the grabber is the whole point of HyperHDR,
            // and "movie mode" means letting it work, not overriding it with a colour.
            steps: vec![Step::LightClear, Step::FanSpeed { speed: 1 }],
        },
        Profile {
            name: "away".into(),
            description: "Everything off that can be turned off absolutely. Lights released, \
                          fan stopped."
                .into(),
            steps: vec![Step::LightClear, Step::FanSpeed { speed: 0 }],
        },
        Profile {
            name: "guest".into(),
            description: "Warm, calm light and a moderate fan. Nothing that would surprise \
                          someone who does not live here."
                .into(),
            steps: vec![
                Step::LightColor { rgb: [255, 180, 120] },
                Step::FanSpeed { speed: 2 },
            ],
        },
        Profile {
            name: "presentation".into(),
            description: "Steady dim light with no grabber flicker, fan off so the mic does \
                          not pick it up."
                .into(),
            steps: vec![
                Step::LightColor { rgb: [40, 40, 48] },
                Step::FanSpeed { speed: 0 },
            ],
        },
    ]
}

pub struct Profiles {
    profiles: std::sync::RwLock<Vec<Profile>>,
    light: Arc<Light>,
    esp: Arc<Esp>,
    /// The last profile applied, so the UI can show what is active. Not persisted:
    /// after a restart the daemon genuinely does not know what state the room is in, and
    /// claiming otherwise would be the same mistake as inventing a cost figure.
    active: std::sync::RwLock<Option<String>>,
}

impl Profiles {
    pub fn load(light: Arc<Light>, esp: Arc<Esp>) -> Self {
        let path = config_path();
        let profiles = match std::fs::read_to_string(&path) {
            Ok(s) => match serde_json::from_str::<Vec<Profile>>(&s) {
                Ok(p) => {
                    tracing::info!(count = p.len(), path = %path.display(), "profiles loaded");
                    p
                }
                Err(e) => {
                    // Fall back to defaults but keep the broken file: silently overwriting
                    // someone's hand-edited config because of a trailing comma would be
                    // unforgivable.
                    tracing::error!(
                        path = %path.display(),
                        "profiles.json is not valid JSON ({e}); using built-in defaults. \
                         Your file has NOT been touched."
                    );
                    defaults()
                }
            },
            Err(_) => {
                let d = defaults();
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Ok(s) = serde_json::to_string_pretty(&d) {
                    if std::fs::write(&path, s).is_ok() {
                        tracing::info!(path = %path.display(), "wrote default profiles");
                    }
                }
                d
            }
        };
        Self {
            profiles: std::sync::RwLock::new(profiles),
            light,
            esp,
            active: std::sync::RwLock::new(None),
        }
    }

    pub fn list(&self) -> Vec<serde_json::Value> {
        self.profiles
            .read()
            .map(|p| {
                p.iter()
                    .map(|x| {
                        serde_json::json!({
                            "name": x.name,
                            "description": x.description,
                            "idempotent": x.idempotent(),
                            "steps": x.steps.iter().map(|s| s.describe()).collect::<Vec<_>>(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn active(&self) -> Option<String> {
        self.active.read().ok().and_then(|a| a.clone())
    }

    pub fn reload(&self) -> usize {
        let fresh = Self::load(self.light.clone(), self.esp.clone());
        let n = fresh.profiles.read().map(|p| p.len()).unwrap_or(0);
        if let (Ok(mut dst), Ok(src)) = (self.profiles.write(), fresh.profiles.read()) {
            *dst = src.clone();
        }
        n
    }

    /// Apply a profile.
    ///
    /// Steps run in order and a failure does **not** abort the rest. That is deliberate:
    /// HyperHDR being down should not stop the fan from being set, and the caller gets a
    /// per-step account of what worked rather than "failed at step 2" with the room in an
    /// unknown half-state.
    pub async fn apply(&self, name: &str) -> Result<RunResult, String> {
        let profile = self
            .profiles
            .read()
            .ok()
            .and_then(|p| p.iter().find(|x| x.name.eq_ignore_ascii_case(name)).cloned())
            .ok_or_else(|| {
                let known: Vec<String> = self
                    .profiles
                    .read()
                    .map(|p| p.iter().map(|x| x.name.clone()).collect())
                    .unwrap_or_default();
                format!("no profile {name:?}. Known: {}", known.join(", "))
            })?;

        let mut results = Vec::new();
        let mut failed = 0;

        for step in &profile.steps {
            let desc = step.describe();
            let outcome: Result<(), String> = match step {
                Step::LightColor { rgb } => self
                    .light
                    .set_color(*rgb, DEFAULT_PRIORITY, None)
                    .await
                    .map_err(|e| e.to_string()),
                Step::LightEffect { name } => self
                    .light
                    .set_effect(name, DEFAULT_PRIORITY)
                    .await
                    .map_err(|e| e.to_string()),
                Step::LightClear => self
                    .light
                    .clear(DEFAULT_PRIORITY)
                    .await
                    .map_err(|e| e.to_string()),
                Step::FanSpeed { speed } => {
                    self.esp.send(Command::FanSpeed { speed: *speed }).await
                }
                Step::DimMode { mode } => self.esp.send(Command::DimMode { mode: *mode }).await,
                Step::AcButton { button } => {
                    self.esp.send(Command::AcButton { button: *button }).await
                }
                Step::ToggleRelay { relay } => {
                    self.esp.send(Command::ToggleRelay { relay: *relay }).await
                }
                Step::SetRelay { relay, on } => {
                    self.esp.send(Command::SetRelay { relay: *relay, on: *on }).await
                }
                Step::WakeLaptop => self.esp.send(Command::WakeLaptop).await,
                Step::Wait { ms } => {
                    // Bounded so a hand-edited config cannot wedge the profile runner.
                    let capped = (*ms).min(10_000);
                    tokio::time::sleep(std::time::Duration::from_millis(capped)).await;
                    Ok(())
                }
            };
            match outcome {
                Ok(()) => results.push(StepResult { step: desc, ok: true, reason: None }),
                Err(reason) => {
                    failed += 1;
                    tracing::warn!(profile = %profile.name, step = %desc, "step failed: {reason}");
                    results.push(StepResult { step: desc, ok: false, reason: Some(reason) });
                }
            }
        }

        if let Ok(mut a) = self.active.write() {
            *a = Some(profile.name.clone());
        }
        let idempotent = profile.idempotent();
        tracing::info!(
            profile = %profile.name, applied = results.len() - failed, failed,
            "profile applied"
        );
        Ok(RunResult {
            profile: profile.name.clone(),
            applied: results.len() - failed,
            failed,
            idempotent,
            warning: (!idempotent).then(|| {
                "this profile flips a relay. The ESP offers no absolute set and reports no \
                 relay state, so applying it again will flip the relay back — it is not \
                 idempotent."
                    .to_string()
            }),
            steps: results,
        })
    }
}
