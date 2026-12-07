//! Laptop keyboard shortcuts bound to Orbit actions.
//!
//! Requested 2026-08-26: *"keybord shortcut remapper (or like option from native setting that i
//! currently use) to maek shortcut of my keybord to be used for controlling of selected task."*
//!
//! ## Why this writes GNOME's own keybindings instead of grabbing keys
//!
//! There are two ways to do this and the parenthesis in the request picks one. GNOME's Settings →
//! Keyboard → Custom Shortcuts already binds arbitrary commands, the user already uses it, and every
//! Orbit action is reachable as an `orbitctl` verb. So Orbit *populates that list* rather than
//! competing with it: the shortcuts show up in GNOME's own UI, they survive Orbit not running, they
//! are editable and removable there as well as here, and nothing in the Shell has to grab a key.
//!
//! The alternative — `Main.wm.addKeybinding` inside the extension, the way the Super+V picker does —
//! allows chords GNOME's UI will not accept and gives Orbit its own conflict reporting. It also means
//! a key that stops working when the extension is disabled, and a second place where shortcuts live.
//! Worth doing later for the chords that need it; wrong as the first version.
//!
//! ## The thing this module is mostly about: not destroying somebody's existing shortcuts
//!
//! `org.gnome.settings-daemon.plugins.media-keys custom-keybindings` is a **shared list**. This
//! laptop already had three entries in it — ulauncher, a file-manager key and a Gmail key — that have
//! nothing to do with Orbit, and a careless rewrite of that list would silently delete them.
//!
//! So every rule here is about that:
//!
//! * An entry is Orbit's **only** if its `name` starts with [`PREFIX`]. Nothing else is ever written
//!   to, renamed, or removed, whatever its command says.
//! * A new entry takes the lowest `customN` index **not present in the list**, so it cannot land on
//!   top of an existing one — including one belonging to another application that this daemon has
//!   never heard of.
//! * The list is always rewritten from the list that was just read, plus or minus exactly one path.
//!   It is never rebuilt from Orbit's own idea of what should be in it.
//!
//! ## Accelerators that would break the keyboard
//!
//! A bare printable key is refused. Binding `l` to "lights off" makes the letter L unusable
//! everywhere, and the user would have to find this module to undo it — the same class of harm as the
//! Slow Keys incident, where a modifier held across think-time turned on an accessibility feature
//! that affected every keyboard on the machine.

use std::process::Command;

const MEDIA_KEYS: &str = "org.gnome.settings-daemon.plugins.media-keys";
const BINDING_SCHEMA: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
const BASE: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings";

/// What marks an entry as ours. Present in the `name`, which is what GNOME's own UI shows, so a
/// shortcut created here is recognisable in Settings rather than looking like a mystery.
pub const PREFIX: &str = "Orbit: ";

/// The most Orbit shortcuts that will be created. Not a technical limit — a guard against a loop in
/// a caller filling a shared, user-visible GNOME list with hundreds of entries.
const MAX: usize = 24;

/// An action a shortcut may be bound to.
///
/// A whitelist, and the reason is the same as `deskprefs`: the `command` written into GSettings is
/// executed by gnome-settings-daemon with the user's own privileges, so it must never be assembled
/// from anything a request supplied. A caller sends an **id**; this table supplies the command line.
pub struct Action {
    pub id: &'static str,
    pub label: &'static str,
    /// Arguments after `orbitctl`. Fixed strings only.
    pub args: &'static [&'static str],
}

/// Deliberately absolute and idempotent throughout — `relay 1 on`, never `relay 1 flip`.
///
/// A shortcut is fired blind: the user presses a key with no idea what state the house is in, and
/// half of these will be pressed twice because nothing on the keyboard reports back. `flip` bound to
/// a key is a light that is on or off depending on how many times somebody leant on it. This is the
/// project's standing rule for any UI that draws a known state, and a key is that.
///
/// Nothing destructive is offered. There is no shutdown, no `doc discard`, no `esp selftest`.
pub const ACTIONS: &[Action] = &[
    Action { id: "light-on",     label: "Main light on",       args: &["esp", "relay", "1", "on"] },
    Action { id: "light-off",    label: "Main light off",      args: &["esp", "relay", "1", "off"] },
    Action { id: "night-on",     label: "Night light on",      args: &["esp", "relay", "2", "on"] },
    Action { id: "night-off",    label: "Night light off",     args: &["esp", "relay", "2", "off"] },
    Action { id: "fan-off",      label: "Fan off",             args: &["esp", "fan", "0"] },
    Action { id: "fan-low",      label: "Fan low",             args: &["esp", "fan", "1"] },
    Action { id: "fan-high",     label: "Fan high",            args: &["esp", "fan", "4"] },
    Action { id: "strip-screen", label: "Strip follows screen", args: &["light", "source", "screen"] },
    Action { id: "strip-music",  label: "Strip follows music", args: &["light", "source", "music-perimeter"] },
    Action { id: "strip-off",    label: "Strip off",           args: &["light", "source", "off"] },
    // Absolute, like everything else here. A keyboard light is the one thing on this list most likely
    // to be reached for in the dark, which is exactly when a flip bound to a key is worst.
    Action { id: "keylight-on",  label: "Keyboard light on",   args: &["light", "keylight", "on"] },
    Action { id: "keylight-off", label: "Keyboard light off",  args: &["light", "keylight", "off"] },
    Action { id: "ring",         label: "Ring the phone",      args: &["ring"] },
    Action { id: "ring-stop",    label: "Stop ringing",        args: &["ring", "stop"] },
    Action { id: "media-toggle", label: "Play/pause the phone", args: &["toggle"] },
    Action { id: "media-next",   label: "Next track on the phone", args: &["next"] },
    Action { id: "media-prev",   label: "Previous track on the phone", args: &["previous"] },
    Action { id: "speaker-on",   label: "Play this laptop on the phone", args: &["audio-out", "on"] },
    Action { id: "speaker-off",  label: "Stop playing on the phone", args: &["audio-out", "off"] },
    Action { id: "mirror-phone", label: "Mirror the phone's screen", args: &["mirror", "phone"] },
    Action { id: "notify-sync",  label: "Re-fetch the phone's notifications", args: &["notify-sync"] },
    Action { id: "dn-on",        label: "Phone notifications in GNOME's tray", args: &["dn", "on"] },
    Action { id: "dn-off",       label: "Stop putting them in the tray", args: &["dn", "off"] },
];

pub fn action(id: &str) -> Option<&'static Action> {
    ACTIONS.iter().find(|a| a.id == id)
}

/// One Orbit shortcut as it exists in GSettings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    /// The dconf path. Stable, and what a delete is addressed by.
    pub path: String,
    pub action: String,
    /// Empty when the entry's command is one this build does not recognise — which happens after an
    /// action is renamed or removed. Reported rather than hidden, so a stale entry can be deleted.
    pub label: String,
    pub binding: String,
}

fn gsettings(args: &[&str]) -> Result<String, String> {
    let out = Command::new("gsettings")
        .args(args)
        .output()
        .map_err(|e| format!("could not run gsettings: {e}"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if msg.is_empty() { format!("gsettings exited {}", out.status) } else { msg });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Strip GVariant's quoting from a printed string. `'Open Gmail'` → `Open Gmail`.
fn unquote(s: &str) -> String {
    let t = s.trim();
    t.strip_prefix('\'')
        .and_then(|x| x.strip_suffix('\''))
        .unwrap_or(t)
        .replace("\\'", "'")
}

/// The `custom-keybindings` list, exactly as it is now.
///
/// Parsed rather than assumed: this is the list every write is derived from, and the whole point is
/// that entries this daemon did not create survive.
fn list() -> Result<Vec<String>, String> {
    let raw = gsettings(&["get", MEDIA_KEYS, "custom-keybindings"])?;
    if raw.trim() == "@as []" || raw.trim() == "[]" {
        return Ok(Vec::new());
    }
    Ok(raw
        .trim()
        .trim_start_matches("@as ")
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(unquote)
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with(BASE))
        .collect())
}

fn write_list(paths: &[String]) -> Result<(), String> {
    let body = paths
        .iter()
        .map(|p| format!("'{p}'"))
        .collect::<Vec<_>>()
        .join(", ");
    gsettings(&["set", MEDIA_KEYS, "custom-keybindings", &format!("[{body}]")])?;
    Ok(())
}

fn read_key(path: &str, key: &str) -> Result<String, String> {
    let target = format!("{BINDING_SCHEMA}:{path}");
    Ok(unquote(&gsettings(&["get", &target, key])?))
}

fn write_key(path: &str, key: &str, value: &str) -> Result<(), String> {
    let target = format!("{BINDING_SCHEMA}:{path}");
    gsettings(&["set", &target, key, value])?;
    Ok(())
}

/// Where `orbitctl` is, as an absolute path.
///
/// Absolute because gnome-settings-daemon runs the command with the session's environment, and
/// `~/.local/bin` is on the *shell's* PATH by way of a profile script that a D-Bus-activated service
/// never sourced. A bare `orbitctl` silently does nothing when the key is pressed, which is
/// indistinguishable from the shortcut not being registered.
fn orbitctl_path() -> String {
    if let Some(home) = std::env::var_os("HOME") {
        let p = std::path::Path::new(&home).join(".local/bin/orbitctl");
        if p.is_file() {
            return p.display().to_string();
        }
    }
    for c in ["/usr/local/bin/orbitctl", "/usr/bin/orbitctl"] {
        if std::path::Path::new(c).is_file() {
            return c.to_string();
        }
    }
    // Last resort. Worse than an absolute path, better than refusing to create the shortcut at all.
    "orbitctl".to_string()
}

fn command_for(a: &Action) -> String {
    let mut s = orbitctl_path();
    for arg in a.args {
        s.push(' ');
        s.push_str(arg);
    }
    s
}

/// Recover the action id from a stored command line, for reading entries back.
fn action_from_command(cmd: &str) -> Option<&'static Action> {
    // Compared on the argument tail rather than the whole line, so an entry created when orbitctl
    // lived somewhere else still resolves instead of showing as unrecognised.
    let tail: Vec<&str> = cmd.split_whitespace().skip(1).collect();
    ACTIONS.iter().find(|a| a.args == tail.as_slice())
}

/// Every Orbit shortcut. Entries belonging to anything else are skipped, not reported.
pub fn all() -> Result<Vec<Shortcut>, String> {
    let mut out = Vec::new();
    for path in list()? {
        let name = read_key(&path, "name").unwrap_or_default();
        if !name.starts_with(PREFIX) {
            continue;
        }
        let cmd = read_key(&path, "command").unwrap_or_default();
        let a = action_from_command(&cmd);
        let binding = read_key(&path, "binding").unwrap_or_default();
        out.push(Shortcut {
            path,
            action: a.map(|a| a.id.to_string()).unwrap_or_default(),
            label: a
                .map(|a| a.label.to_string())
                .unwrap_or_else(|| name.trim_start_matches(PREFIX).to_string()),
            binding,
        });
    }
    Ok(out)
}

/// The modifier names GNOME accepts in an accelerator.
const MODS: &[&str] = &[
    "Control", "Ctrl", "Primary", "Shift", "Alt", "Super", "Hyper", "Meta", "Mod1", "Mod2", "Mod3",
    "Mod4", "Mod5",
];

/// Is `key` a key that is safe to bind with no modifier at all?
///
/// The media and launch keys are: they do nothing else, which is the entire reason a keyboard has
/// them. A letter, a digit or a punctuation mark is not — binding one takes it away from every text
/// field on the machine.
fn standalone_ok(key: &str) -> bool {
    key.starts_with("XF86")
        || matches!(
            key,
            "AudioPlay" | "AudioPause" | "AudioStop" | "AudioNext" | "AudioPrev"
                | "AudioRaiseVolume" | "AudioLowerVolume" | "AudioMute" | "AudioMicMute"
                | "MyComputer" | "Explorer" | "Mail" | "Calculator" | "HomePage" | "Search"
                | "Favorites" | "Tools" | "LaunchA" | "LaunchB" | "MonBrightnessUp"
                | "MonBrightnessDown" | "Display" | "WLAN" | "Sleep" | "WakeUp" | "PowerOff"
        )
}

/// Structural validation of an accelerator, and a refusal for the two shapes that would hurt.
///
/// Not a full `gtk_accelerator_parse` — that lives in GTK and this daemon does not link it. What it
/// does catch is everything that has actually gone wrong: a lone modifier, a bare printable key, and
/// junk that GNOME would store and then never match.
pub fn check_binding(b: &str) -> Result<(), String> {
    let b = b.trim();
    if b.is_empty() {
        return Err("give a key combination, like <Super><Shift>l".to_string());
    }
    if b.len() > 80 {
        return Err("that is not a key combination".to_string());
    }

    let mut rest = b;
    let mut mods = 0usize;
    while let Some(close) = rest.find('>') {
        if !rest.starts_with('<') {
            break;
        }
        let name = &rest[1..close];
        if !MODS.iter().any(|m| m.eq_ignore_ascii_case(name)) {
            return Err(format!("{name:?} is not a modifier. Use Ctrl, Shift, Alt or Super."));
        }
        mods += 1;
        rest = &rest[close + 1..];
    }

    let key = rest.trim();
    if key.is_empty() {
        return Err("a combination of modifiers alone is not a shortcut — add a key".to_string());
    }
    if key.starts_with('<') || key.contains('>') {
        return Err(format!("{b:?} is not a key combination this can parse"));
    }
    if !key.chars().all(|c| c.is_ascii_alphanumeric() || r"_+-=[]\;',./`".contains(c)) {
        return Err(format!("{key:?} is not a key name"));
    }
    if mods == 0 && !standalone_ok(key) {
        return Err(format!(
            "{key:?} on its own would stop that key working everywhere else on this laptop. Add a \
             modifier — <Super>{key} — or use a dedicated media key."
        ));
    }
    Ok(())
}

/// What else on this desktop already claims a combination.
///
/// Only the shared custom-keybindings list is scanned, and that is a deliberate limit: it is the one
/// place where a duplicate is *certainly* broken, because gnome-settings-daemon matches one of two
/// identical entries and there is no way to tell which. Conflicts against GNOME's own fixed
/// bindings — `<Super>` alone, Alt-Tab, the screenshot keys — are a much longer list living across a
/// dozen schemas, and reporting some of them while silently missing others is worse than saying
/// plainly that this checks one thing.
fn claimed_by(binding: &str, ignore_path: Option<&str>) -> Result<Option<String>, String> {
    for path in list()? {
        if Some(path.as_str()) == ignore_path {
            continue;
        }
        if read_key(&path, "binding").unwrap_or_default() != binding {
            continue;
        }
        let name = read_key(&path, "name").unwrap_or_default();
        return Ok(Some(if name.is_empty() { path } else { name }));
    }
    Ok(None)
}

/// The lowest `customN` index not already in the list.
///
/// Scanning the list rather than counting it: the indices need not be contiguous — deleting
/// `custom1` of three leaves 0 and 2 — and `paths.len()` would then hand back `custom2` and
/// overwrite a live entry.
fn free_path(paths: &[String]) -> String {
    for n in 0..1000 {
        let candidate = format!("{BASE}/custom{n}/");
        if !paths.iter().any(|p| p == &candidate) {
            return candidate;
        }
    }
    format!("{BASE}/custom{}/", paths.len())
}

#[derive(Debug)]
pub struct Saved {
    pub path: String,
    pub label: String,
    pub binding: String,
    /// Set when this replaced the binding of an existing Orbit shortcut for the same action, which
    /// is what "remap" means and is worth reporting rather than doing invisibly.
    pub replaced: Option<String>,
}

/// Bind `binding` to `action_id`, creating the GNOME entry or moving the existing one.
pub fn save(action_id: &str, binding: &str) -> Result<Saved, String> {
    let a = action(action_id).ok_or_else(|| format!("{action_id:?} is not an Orbit action"))?;
    check_binding(binding)?;
    let binding = binding.trim();

    let mine = all()?;
    // One shortcut per action. A second key for the same thing is not useful and it makes the list
    // read as if something is wrong, so an existing entry is *moved* rather than duplicated.
    let existing = mine.iter().find(|s| s.action == a.id).cloned();

    if let Some(owner) = claimed_by(binding, existing.as_ref().map(|s| s.path.as_str()))? {
        return Err(format!(
            "{binding} is already bound to {owner:?}. gnome-settings-daemon matches one of two \
             identical shortcuts and there is no way to say which, so this is refused rather than \
             created."
        ));
    }

    let mut paths = list()?;
    let path = match &existing {
        Some(s) => s.path.clone(),
        None => {
            if mine.len() >= MAX {
                return Err(format!("that is already {MAX} Orbit shortcuts — delete one first"));
            }
            let p = free_path(&paths);
            paths.push(p.clone());
            p
        }
    };

    // The three keys first, then the list. In that order a failure half way leaves a fully-written
    // entry that nothing points at — invisible and harmless. The other order would put a path into
    // GNOME's list pointing at an entry with an empty binding and command, which shows up in
    // Settings as a broken row.
    write_key(&path, "name", &format!("{PREFIX}{}", a.label))?;
    write_key(&path, "command", &command_for(a))?;
    write_key(&path, "binding", binding)?;
    if existing.is_none() {
        write_list(&paths)?;
    }

    Ok(Saved {
        path,
        label: a.label.to_string(),
        binding: binding.to_string(),
        replaced: existing
            .filter(|s| s.binding != binding && !s.binding.is_empty())
            .map(|s| s.binding),
    })
}

/// Remove one Orbit shortcut, addressed by its dconf path.
///
/// Refuses anything whose `name` does not carry [`PREFIX`]. A path is the only thing a caller can
/// send here, and without that check a request naming another application's entry would delete it.
pub fn delete(path: &str) -> Result<String, String> {
    if !path.starts_with(BASE) {
        return Err("that is not a custom-keybinding path".to_string());
    }
    let paths = list()?;
    if !paths.iter().any(|p| p == path) {
        return Err("no such shortcut".to_string());
    }
    let name = read_key(path, "name").unwrap_or_default();
    if !name.starts_with(PREFIX) {
        return Err(format!(
            "{name:?} was not created by Orbit, so Orbit will not delete it. Use GNOME's own \
             keyboard settings."
        ));
    }

    // Drop it from the list first: after this the entry is unreachable, so a failure in the resets
    // below leaves stale values nothing reads rather than a live shortcut that half exists.
    let kept: Vec<String> = paths.into_iter().filter(|p| p != path).collect();
    write_list(&kept)?;
    let target = format!("{BINDING_SCHEMA}:{path}");
    for key in ["binding", "command", "name"] {
        let _ = gsettings(&["reset", &target, key]);
    }
    Ok(name.trim_start_matches(PREFIX).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_is_unique_absolute_and_non_destructive() {
        let mut seen = std::collections::HashSet::new();
        for a in ACTIONS {
            assert!(seen.insert(a.id), "duplicate action {}", a.id);
            assert!(!a.label.is_empty());
            assert!(!a.args.is_empty(), "{} has no command", a.id);
            // The standing rule: absolute, never a toggle, anywhere a known state is drawn — and a
            // key press is fired blind, which is the strongest case for it.
            assert!(!a.args.contains(&"flip"), "{} uses the toggle form", a.id);
            // Nothing a mis-pressed key should be able to do.
            for bad in ["discard", "shutdown", "selftest", "clear", "rm", "delete"] {
                assert!(!a.args.contains(&bad), "{} can {bad}", a.id);
            }
        }
    }

    #[test]
    fn a_bare_printable_key_is_refused_with_a_usable_suggestion() {
        let e = check_binding("l").unwrap_err();
        assert!(e.contains("everywhere else"), "{e}");
        assert!(e.contains("<Super>l"), "the refusal should name the fix: {e}");
        assert!(check_binding("5").is_err());
        assert!(check_binding("space").is_err());
    }

    #[test]
    fn dedicated_media_keys_need_no_modifier() {
        for k in ["AudioPlay", "MyComputer", "XF86Calculator", "MonBrightnessUp"] {
            assert!(check_binding(k).is_ok(), "{k} should be allowed alone");
        }
    }

    #[test]
    fn modifier_combinations_parse() {
        for b in ["<Super>l", "<Super><Shift>l", "<Control><Alt>Delete", "<Alt>space",
                  "<Primary><Shift>bracketleft", "<super>k"] {
            assert!(check_binding(b).is_ok(), "{b} should parse");
        }
    }

    #[test]
    fn a_lone_modifier_is_not_a_shortcut() {
        let e = check_binding("<Super>").unwrap_err();
        assert!(e.contains("add a key"), "{e}");
        assert!(check_binding("<Control><Alt>").is_err());
    }

    #[test]
    fn junk_is_refused_rather_than_stored() {
        assert!(check_binding("").is_err());
        assert!(check_binding("<Wibble>l").is_err());
        assert!(check_binding("<Super><Super2>l").is_err());
        assert!(check_binding("<Super>l<Shift>").is_err());
        assert!(check_binding(&"x".repeat(200)).is_err());
        assert!(check_binding("<Super>ключ").is_err());
    }

    /// The one that protects somebody else's shortcuts: indices are not contiguous, so a new path
    /// must be chosen by absence and never by counting.
    #[test]
    fn a_new_path_never_lands_on_an_existing_one() {
        let taken = vec![
            format!("{BASE}/custom0/"),
            format!("{BASE}/custom2/"),
        ];
        // Counting would have said custom2 — which is live.
        assert_eq!(free_path(&taken), format!("{BASE}/custom1/"));
        let dense: Vec<String> = (0..3).map(|n| format!("{BASE}/custom{n}/")).collect();
        assert_eq!(free_path(&dense), format!("{BASE}/custom3/"));
        assert_eq!(free_path(&[]), format!("{BASE}/custom0/"));
    }

    #[test]
    fn a_path_outside_the_keybindings_tree_is_refused_before_anything_is_read() {
        for p in ["/org/gnome/desktop/interface/", "", "custom0", "/etc/passwd"] {
            let e = delete(p).unwrap_err();
            assert!(e.contains("not a custom-keybinding path"), "{p}: {e}");
        }
    }

    #[test]
    fn unknown_actions_are_refused_by_id() {
        let e = save("format-the-disk", "<Super>l").unwrap_err();
        assert!(e.contains("not an Orbit action"), "{e}");
        assert!(action("").is_none());
        assert!(action("light-on").is_some());
    }

    /// A bad accelerator must be rejected *before* any GSettings write, so a refused save cannot
    /// leave a half-written entry behind.
    #[test]
    fn the_binding_is_validated_before_the_action_is_written() {
        let e = save("light-on", "l").unwrap_err();
        assert!(e.contains("everywhere else"), "{e}");
    }

    #[test]
    fn gvariant_quoting_is_stripped_including_escapes() {
        assert_eq!(unquote("'Open Gmail'"), "Open Gmail");
        assert_eq!(unquote("  'x'  "), "x");
        assert_eq!(unquote("'it\\'s'"), "it's");
        assert_eq!(unquote("bare"), "bare");
    }

    #[test]
    fn a_command_line_resolves_back_to_its_action_whatever_the_binary_path() {
        let a = action("light-on").unwrap();
        assert_eq!(action_from_command(&command_for(a)).map(|x| x.id), Some("light-on"));
        // An entry written when orbitctl lived elsewhere still resolves.
        assert_eq!(
            action_from_command("/usr/bin/orbitctl esp relay 1 on").map(|x| x.id),
            Some("light-on")
        );
        assert!(action_from_command("/usr/bin/rm -rf /").is_none());
        assert!(action_from_command("").is_none());
    }
}
