//! What was said, kept so accuracy can be improved against reality rather than guesses.
//!
//! ## Why it exists
//!
//! Asked for on these terms: *"well for trainign purpose, its great to have if you find it useful. but
//! it needs to be capped at a limit and use queue (FIFO)"*.
//!
//! It is useful, and specifically for one thing: every accuracy fix in this module so far — "can"
//! becoming "fan", "please" reaching "release", the capture that ended before the command began — was
//! found by reading real utterances. Without a record, the next one has to be reproduced live before it
//! can be diagnosed, which is how an evening goes.
//!
//! ## What is kept, and what deliberately is not
//!
//! **Transcripts only.** What was heard as text, which engine produced it, what it resolved to and what
//! happened. **No audio.** The recording is still deleted the moment it has been transcribed, as it
//! always was — `voice/mod.rs` says a recording of somebody's room is not something to leave in `/tmp`,
//! and a history file is not a reason to change that. Audio would be more useful for tuning and is not
//! a trade worth making silently; it is a separate decision, deliberately not taken here.
//!
//! Capped and FIFO, as asked. The cap is enforced on **write**, so the file cannot grow past it even if
//! the daemon is killed between appends.

use std::io::Write;

/// How many utterances to keep.
///
/// Two hundred is roughly a fortnight of ordinary use and about 40 KB. Large enough that a pattern is
/// visible — "it mishears *this* phrase" needs several examples — and small enough to read.
const CAP: usize = 200;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Entry {
    /// Unix seconds. Seconds rather than millis: this is for reading, not for ordering events.
    pub at: u64,
    /// What the recogniser produced, verbatim — including when it was wrong, which is the point.
    pub heard: String,
    /// `grammar`, `whisper`, or `model` when the natural-language tier resolved it.
    pub engine: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    pub acted: bool,
    pub outcome: String,
}

fn path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local/state")
        });
    base.join("orbit/voice-history.json")
}

pub fn load() -> Vec<Entry> {
    match std::fs::read_to_string(path()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Drop the oldest entries until at most `cap` remain.
///
/// A free function so the FIFO rule can be tested without touching the disk — which is the only part of
/// this worth testing, and the part that would be embarrassing to get wrong.
pub fn trim(mut v: Vec<Entry>, cap: usize) -> Vec<Entry> {
    if v.len() > cap {
        // Oldest first in the file, so the excess comes off the front.
        v.drain(..v.len() - cap);
    }
    v
}

pub fn append(e: Entry) {
    let mut all = load();
    all.push(e);
    let all = trim(all, CAP);
    let p = path();
    if let Some(d) = p.parent() {
        if std::fs::create_dir_all(d).is_err() {
            return;
        }
    }
    // Temp-then-rename, like every other store here: a history truncated by a crash mid-write would
    // lose the whole record rather than one entry.
    let tmp = p.with_extension("json.tmp");
    let Ok(body) = serde_json::to_string(&all) else { return };
    let Ok(mut f) = std::fs::File::create(&tmp) else { return };
    if f.write_all(body.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

pub fn clear() -> Result<(), String> {
    let p = path();
    match std::fs::remove_file(&p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot clear {}: {e}", p.display())),
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(n: u64) -> Entry {
        Entry {
            at: n,
            heard: format!("utterance {n}"),
            engine: "grammar".into(),
            intent: None,
            acted: false,
            outcome: String::new(),
        }
    }

    /// FIFO: the oldest go, the newest stay, and the order is preserved.
    #[test]
    fn the_oldest_entries_are_dropped_first() {
        let v: Vec<Entry> = (1..=10).map(e).collect();
        let t = trim(v, 4);
        assert_eq!(t.len(), 4);
        assert_eq!(t[0].at, 7, "should start at the 7th");
        assert_eq!(t[3].at, 10, "and end at the newest");
    }

    #[test]
    fn a_short_history_is_untouched() {
        let v: Vec<Entry> = (1..=3).map(e).collect();
        assert_eq!(trim(v.clone(), 10), v);
        assert_eq!(trim(v.clone(), 3), v, "exactly at the cap is not over it");
    }

    #[test]
    fn an_empty_history_survives_trimming() {
        assert!(trim(Vec::new(), 5).is_empty());
        assert!(trim(Vec::new(), 0).is_empty());
    }

    /// A cap of zero must empty it rather than panic on the drain arithmetic.
    #[test]
    fn a_zero_cap_keeps_nothing() {
        let v: Vec<Entry> = (1..=3).map(e).collect();
        assert!(trim(v, 0).is_empty());
    }

    #[test]
    fn entries_round_trip_through_json() {
        let one = Entry {
            at: 123,
            heard: "turn on the night light".into(),
            engine: "grammar".into(),
            intent: Some("relay.night.on".into()),
            acted: true,
            outcome: "Night light on.".into(),
        };
        let s = serde_json::to_string(&vec![one.clone()]).unwrap();
        assert_eq!(serde_json::from_str::<Vec<Entry>>(&s).unwrap(), vec![one]);
    }

    /// No audio field, and there must not be one: the recording is deleted as soon as it is
    /// transcribed and a history file is not a reason to change that.
    #[test]
    fn no_audio_is_recorded() {
        let s = serde_json::to_string(&e(1)).unwrap();
        for forbidden in ["wav", "audio", "pcm", "path"] {
            assert!(!s.contains(forbidden), "history should not carry {forbidden}");
        }
    }
}
