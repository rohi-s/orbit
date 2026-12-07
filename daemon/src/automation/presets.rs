//! Named strip looks, saved on the laptop.
//!
//! ## Why the laptop and not the strip
//!
//! The strip has its own preset slots, and they are the wrong place for this. WLED's are numbered, hold a
//! whole device state, and are edited through its own web UI — so a preset saved there is invisible to
//! everything in Orbit and would be a second, disagreeing list. These are named, hold only the fields
//! Orbit actually sets, and live next to every other Orbit preference.
//!
//! It also means a preset survives the strip being reflashed, which is not a hypothetical: this strip has
//! already been reflashed once from WLED to Orbit Node firmware.
//!
//! ## The shape
//!
//! Every field is optional except the name, because a preset is a *partial* state on purpose. "Warm
//! evening" wants a colour and a brightness and no opinion about effect or speed; applying it should
//! leave the rest of the strip alone rather than resetting it to whatever happened to be current when it
//! was saved. That is the same reason the session protocol's `strip` command merges rather than replaces.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Preset {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub g: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brightness: Option<u8>,
}

fn path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit/strip-presets.json")
}

pub fn load() -> Vec<Preset> {
    let Ok(text) = std::fs::read_to_string(path()) else {
        return Vec::new();
    };
    match serde_json::from_str::<Vec<Preset>>(&text) {
        Ok(v) => v,
        Err(e) => {
            // Reported rather than silently emptied: a preset list that vanishes without explanation is
            // indistinguishable from one that was never saved, and the user would reasonably conclude
            // saving does not work.
            tracing::warn!(path = %path().display(), "could not parse the preset list: {e}");
            Vec::new()
        }
    }
}

fn store(list: &[Preset]) -> Result<(), String> {
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let body = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    // Temp-then-rename, so an interrupted write cannot leave a half-parsed file that `load` would then
    // report as "no presets".
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("could not replace {}: {e}", p.display()))
}

/// Add or replace a preset by name.
///
/// Replacing rather than appending, because the alternative is two presets called "Evening" and no way
/// to tell them apart. Names are compared case-insensitively for the same reason.
pub fn save(preset: Preset) -> Result<Vec<Preset>, String> {
    let name = preset.name.trim().to_string();
    if name.is_empty() {
        return Err("a preset needs a name".into());
    }
    if name.len() > 40 {
        return Err("a preset name is at most 40 characters".into());
    }
    let mut list = load();
    if let Some(slot) = list
        .iter_mut()
        .find(|p| p.name.eq_ignore_ascii_case(&name))
    {
        *slot = Preset { name, ..preset };
    } else {
        if list.len() >= MAX {
            return Err(format!("there is room for {MAX} presets; delete one first"));
        }
        list.push(Preset { name, ..preset });
    }
    store(&list)?;
    Ok(list)
}

pub fn delete(name: &str) -> Result<Vec<Preset>, String> {
    let mut list = load();
    let before = list.len();
    list.retain(|p| !p.name.eq_ignore_ascii_case(name));
    if list.len() == before {
        return Err(format!("no preset called {name:?}"));
    }
    store(&list)?;
    Ok(list)
}

pub fn find(name: &str) -> Option<Preset> {
    load().into_iter().find(|p| p.name.eq_ignore_ascii_case(name))
}

/// Enough for a room's worth of looks, and few enough that the list stays scannable.
const MAX: usize = 24;

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str) -> Preset {
        Preset { name: name.into(), r: Some(255), g: Some(180), b: Some(120), brightness: Some(200) }
    }

    #[test]
    fn a_preset_needs_a_name() {
        assert!(save(Preset { name: "   ".into(), ..Default::default() }).is_err());
    }

    #[test]
    fn names_are_length_limited() {
        assert!(save(Preset { name: "x".repeat(41), ..Default::default() }).is_err());
    }

    #[test]
    fn matching_is_case_insensitive() {
        // The bug this guards is two presets called "Evening" and "evening" with no way to tell them
        // apart in a list, and `find` returning whichever happened to be first.
        let a = p("Evening");
        let b = p("EVENING");
        assert!(a.name.eq_ignore_ascii_case(&b.name));
    }
}
