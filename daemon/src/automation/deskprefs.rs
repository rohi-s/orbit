//! The GNOME extension's own preferences, reachable from Barycentre.
//!
//! These live in GSettings under `org.gnome.shell.extensions.orbit`, which is the extension's schema
//! and not installed system-wide — so every call needs `--schemadir`. That is the whole reason this is
//! a module and not two lines inline.
//!
//! ## Why shelling out to `gsettings` is the right call here
//!
//! The alternative is talking to dconf over D-Bus, which means reimplementing GVariant
//! serialisation for four types and knowing the schema's own defaults and ranges to validate against.
//! `gsettings set` already does all of that, *including* range validation — it refuses an out-of-range
//! value with a non-zero exit rather than writing it. Shelling out gets that for free.
//!
//! It is safe because of the shape, not because of trust: `Command` is given an argument vector (never
//! a shell string), the key must be one of the [`KEYS`] entries verbatim, and the value is rendered by
//! this module from an already-parsed `bool`/`i64` — never passed through from the request. A caller
//! cannot reach `gsettings` with a string of their own choosing.
//!
//! ## Why these are worth surfacing at all
//!
//! The extension watches every one of these with `changed::`, so a write here takes effect in the
//! popup immediately — no logout, unlike changed extension *JS*. That makes them the one part of the
//! extension that a web page can genuinely control, and they are exactly the *"wont be touched
//! daily"* material the popup was asked to shed.

use std::path::PathBuf;
use std::process::Command;

const SCHEMA: &str = "org.gnome.shell.extensions.orbit";

/// What a key holds, which decides both the control drawn for it and how it is validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    /// Inclusive, and checked here as well as by `gsettings` — a clear 400 beats a 503 carrying
    /// someone else's error text.
    Int(i64, i64),
}

pub struct Key {
    pub name: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: Kind,
}

/// The whitelist. Adding a row here is what makes a key reachable; there is no generic path.
///
/// `clip-picker-hotkey` is deliberately absent. It is an accelerator array, and rebinding a shortcut
/// from a text box — with no conflict scan and no way to show what already owns the combination — is a
/// worse experience than the extension's own prefs dialog. It belongs with the shortcut remapper.
pub const KEYS: &[Key] = &[
    Key {
        name: "show-media",
        label: "Media card",
        help: "The stacked player cards at the top of the popup.",
        kind: Kind::Bool,
    },
    Key {
        name: "show-quick-settings",
        label: "Quick settings grid",
        help: "The tile grid behind the popup's Settings row.",
        kind: Kind::Bool,
    },
    Key {
        name: "show-notifications",
        label: "Notifications",
        help: "Phone notifications listed in the popup.",
        kind: Kind::Bool,
    },
    Key {
        name: "show-clipboard-history",
        label: "Clipboard history",
        help: "The recent-clips list. Sync itself is the switch below.",
        kind: Kind::Bool,
    },
    Key {
        name: "show-battery",
        label: "Battery",
        help: "The phone's battery level in the popup.",
        kind: Kind::Bool,
    },
    Key {
        name: "clipboard-sync",
        label: "Sync the clipboard",
        help: "Copy on one device, paste on the other. Off means nothing leaves this desktop.",
        kind: Kind::Bool,
    },
    Key {
        name: "clip-picker",
        label: "Clipboard picker hotkey",
        help: "Super+V opens Orbit's picker. Off gives the key back to GNOME.",
        kind: Kind::Bool,
    },
    Key {
        name: "island-effects",
        label: "Island animation",
        help: "Movement on the top-bar island. GNOME's own animation setting still wins.",
        kind: Kind::Bool,
    },
    Key {
        name: "clipboard-history-items",
        label: "Clips remembered",
        help: "How many recent clips the picker and the popup list.",
        kind: Kind::Int(1, 50),
    },
    Key {
        name: "poll-seconds",
        label: "Refresh every",
        help: "Seconds between status polls while the popup is open. Lower is fresher and busier.",
        kind: Kind::Int(2, 120),
    },
];

pub fn key(name: &str) -> Option<&'static Key> {
    KEYS.iter().find(|k| k.name == name)
}

/// Where the compiled schema is.
///
/// The installed extension first, because that is the schema the *running* Shell loaded and therefore
/// the one whose values it is watching. The repo copy is a fallback for a checkout that has never been
/// installed — writing there would still work, but nothing would be listening.
fn schemadir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let installed = home
        .join(".local/share/gnome-shell/extensions/orbit@rohit.local/schemas");
    if installed.join("gschemas.compiled").is_file() {
        return Some(installed);
    }
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()?
        .join("extension/schemas");
    repo.join("gschemas.compiled").is_file().then_some(repo)
}

fn run(args: &[&str]) -> Result<String, String> {
    let dir = schemadir().ok_or_else(|| {
        "the extension's GSettings schema is not compiled anywhere this daemon can find. Install \
         the extension, or run `glib-compile-schemas extension/schemas`."
            .to_string()
    })?;
    let out = Command::new("gsettings")
        .arg("--schemadir")
        .arg(&dir)
        .args(args)
        .output()
        .map_err(|e| format!("could not run gsettings: {e}"))?;
    if !out.status.success() {
        // gsettings' own message, verbatim — it is more specific than anything invented here, and it
        // is what says "out of range" for an int the schema bounds tighter than we do.
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if msg.is_empty() {
            format!("gsettings exited {}", out.status)
        } else {
            msg
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Every whitelisted key and its current value, in one `gsettings list-recursively` rather than ten
/// `get`s — the page asks for this on every refresh.
pub fn all() -> Result<Vec<(&'static Key, serde_json::Value)>, String> {
    let listing = run(&["list-recursively", SCHEMA])?;
    let mut out = Vec::new();
    for k in KEYS {
        // Lines are `schema key value`. Matching on the key alone would also match a *prefix* of
        // another key ("clipboard-history-items" starts with... nothing here, but the next key added
        // could), so the schema and a following space are both part of the needle.
        let needle = format!("{SCHEMA} {} ", k.name);
        let raw = listing
            .lines()
            .find_map(|l| l.strip_prefix(&needle))
            .unwrap_or("")
            .trim();
        out.push((k, parse(k.kind, raw)));
    }
    Ok(out)
}

/// GVariant's printed form for the two types we allow: `true`/`false`, and a bare integer.
fn parse(kind: Kind, raw: &str) -> serde_json::Value {
    match kind {
        Kind::Bool => serde_json::Value::Bool(raw == "true"),
        Kind::Int(..) => raw
            .parse::<i64>()
            .map(|n| serde_json::Value::from(n))
            .unwrap_or(serde_json::Value::Null),
    }
}

/// Write one key. `value` is the request's raw string and is parsed here — never forwarded.
pub fn set(name: &str, value: &str) -> Result<serde_json::Value, String> {
    let k = key(name).ok_or_else(|| format!("{name:?} is not a settable key"))?;
    let rendered = match k.kind {
        Kind::Bool => match value {
            "1" | "true" | "on" | "yes" => "true".to_string(),
            "0" | "false" | "off" | "no" => "false".to_string(),
            _ => return Err(format!("{name} takes true or false, not {value:?}")),
        },
        Kind::Int(lo, hi) => {
            let n: i64 = value
                .parse()
                .map_err(|_| format!("{name} takes a whole number, not {value:?}"))?;
            if !(lo..=hi).contains(&n) {
                return Err(format!("{name} must be between {lo} and {hi}"));
            }
            n.to_string()
        }
    };
    run(&["set", SCHEMA, k.name, &rendered])?;
    // Read back rather than echoing what was asked for. The schema can bound a value tighter than
    // this module does, and a silent clamp reported as the requested number is exactly the kind of
    // lie that makes a settings page untrustworthy.
    let got = run(&["get", SCHEMA, k.name])?;
    Ok(parse(k.kind, got.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_is_unique_and_described() {
        let mut seen = std::collections::HashSet::new();
        for k in KEYS {
            assert!(seen.insert(k.name), "duplicate key {}", k.name);
            assert!(!k.label.is_empty());
            assert!(k.help.len() > 20, "{} needs a real sentence", k.name);
        }
    }

    #[test]
    fn the_whitelist_is_the_only_way_in() {
        assert!(key("clip-picker-hotkey").is_none(), "the hotkey is deliberately not settable");
        assert!(key("../../etc/passwd").is_none());
        assert!(key("").is_none());
        assert!(key("clipboard-sync").is_some());
    }

    #[test]
    fn booleans_accept_the_forms_a_checkbox_sends_and_refuse_the_rest() {
        for good in ["1", "true", "on", "yes", "0", "false", "off", "no"] {
            // Cannot call `set` without a schema, so validate the parse arm directly by asserting the
            // error is *not* the "takes true or false" one.
            let e = set("clipboard-sync", good).err().unwrap_or_default();
            assert!(!e.contains("takes true or false"), "{good} should parse: {e}");
        }
        let e = set("clipboard-sync", "maybe").unwrap_err();
        assert!(e.contains("takes true or false"), "{e}");
    }

    #[test]
    fn integers_are_bounded_before_gsettings_is_reached() {
        let e = set("poll-seconds", "0").unwrap_err();
        assert!(e.contains("between 2 and 120"), "{e}");
        let e = set("poll-seconds", "9999").unwrap_err();
        assert!(e.contains("between 2 and 120"), "{e}");
        let e = set("poll-seconds", "ten").unwrap_err();
        assert!(e.contains("whole number"), "{e}");
    }

    #[test]
    fn unknown_keys_are_refused_by_name() {
        let e = set("show-everything", "true").unwrap_err();
        assert!(e.contains("not a settable key"), "{e}");
    }

    #[test]
    fn gvariant_booleans_and_integers_parse() {
        assert_eq!(parse(Kind::Bool, "true"), serde_json::Value::Bool(true));
        assert_eq!(parse(Kind::Bool, "false"), serde_json::Value::Bool(false));
        // Anything that is not exactly `true` reads as false rather than as an error: a missing key
        // should render as an off switch, not break the whole page.
        assert_eq!(parse(Kind::Bool, ""), serde_json::Value::Bool(false));
        assert_eq!(parse(Kind::Int(0, 99), "10"), serde_json::Value::from(10));
        assert_eq!(parse(Kind::Int(0, 99), "uint32 10"), serde_json::Value::Null);
    }
}
