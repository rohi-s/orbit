//! Speaking back, through Piper.
//!
//! ## Why this replaced `espeak-ng`
//!
//! Replies were wired up from the beginning and switched **off** by default, and the reason is audible
//! the moment you turn them on: a formant synthesiser announcing "night light on" sounds like a fault
//! report. So the assistant never said anything, and the only way to know whether it had heard you was
//! to watch a light — which is most of what made it feel unreliable even when it was working.
//!
//! Piper is the Rhasspy project's TTS, runs locally, and is about **seven times faster than real time**
//! on this machine (0.15 s to produce 1.1 s of speech). Fast enough that the reply is part of the
//! interaction rather than an epilogue to it.
//!
//! ## Two settings, and why they are separate
//!
//! * **duck** — turn other audio down while speaking, rather than talking over it. Ducks the individual
//!   sink *inputs*, not the sink, because the reply shares the sink with the music; see the sidecar.
//! * **speakers** — answer into the room even when a Bluetooth headset is connected. Asked for
//!   explicitly: *"its great if there is a toggle within barycentre to make it answer always on teh
//!   speaker"*, with the default staying the laptop's own default output.
//!
//! They are independent because they answer different questions — "how loud" and "where" — and a user
//! who wants the answer in the room may still want the music left alone.

use std::process::Stdio;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;

/// Bounded so a wedged player cannot hold the voice pipeline. Long enough for any sentence this
/// assistant produces — the longest is a state answer of a few clauses.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(25);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SpeakConfig {
    /// Whether to speak at all. **On** now that the voice is worth hearing.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Turn other audio down while speaking.
    #[serde(default = "yes")]
    pub duck: bool,
    /// Answer through the built-in speakers even when something else is the default output.
    #[serde(default)]
    pub speakers: bool,
}

fn yes() -> bool {
    true
}

impl Default for SpeakConfig {
    fn default() -> Self {
        Self { enabled: true, duck: true, speakers: false }
    }
}

fn config_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit/speak.json")
}

pub fn load_config() -> SpeakConfig {
    match std::fs::read_to_string(config_path()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => SpeakConfig::default(),
    }
}

pub fn save_config(c: &SpeakConfig) -> Result<(), String> {
    let p = config_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(c).map_err(|e| e.to_string())?)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("cannot replace {}: {e}", p.display()))
}

pub struct Speaker {
    inner: Mutex<Option<Inner>>,
    script: std::path::PathBuf,
    cfg: Mutex<SpeakConfig>,
    unavailable: Mutex<Option<String>>,
}

struct Inner {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Speaker {
    pub fn new(script: std::path::PathBuf) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(None),
            script,
            cfg: Mutex::new(load_config()),
            unavailable: Mutex::new(None),
        })
    }

    pub async fn config(&self) -> SpeakConfig {
        self.cfg.lock().await.clone()
    }

    pub async fn set_config(&self, c: SpeakConfig) -> Result<(), String> {
        save_config(&c)?;
        *self.cfg.lock().await = c;
        Ok(())
    }

    pub async fn unavailable_reason(&self) -> Option<String> {
        self.unavailable.lock().await.clone()
    }

    async fn ensure(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        let mut child = tokio::process::Command::new("python3")
            .arg(&self.script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start the speech sidecar: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin on the speech sidecar")?;
        let mut stdout = BufReader::new(child.stdout.take().ok_or("no stdout")?);
        let mut line = String::new();
        match tokio::time::timeout(
            std::time::Duration::from_secs(60),
            stdout.read_line(&mut line),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => {
                let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                if v["ok"].as_bool() != Some(true) {
                    let why = v["error"].as_str().unwrap_or("the voice did not load").to_string();
                    *self.unavailable.lock().await = Some(why.clone());
                    return Err(why);
                }
                tracing::info!(load_ms = v["load_ms"].as_u64().unwrap_or(0), "speech is ready");
            }
            _ => {
                let why = "the speech sidecar did not report readiness".to_string();
                *self.unavailable.lock().await = Some(why.clone());
                return Err(why);
            }
        }
        *self.unavailable.lock().await = None;
        *guard = Some(Inner { child, stdin, stdout });
        Ok(())
    }

    /// Load the voice in the background so the first reply is not three seconds late.
    pub fn warm(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            if let Err(e) = me.ensure().await {
                tracing::debug!("speech unavailable: {e}");
            }
        });
    }

    /// The wake acknowledgement.
    ///
    /// Its own method because it is said on **every** activation and is always the same word, so it is
    /// worth not paying for synthesis each time: the sidecar caches the rendered clip by text, which
    /// takes this from about 200 ms to the cost of playing a short file.
    ///
    /// A **tone**, not a word, and it does not block.
    ///
    /// Two earlier attempts are worth recording. `"Mm?"` was read aloud as *"em em"* — Piper spells
    /// anything that is not lexical, so a text interface cannot ask for a hum. `"Yes?"` pronounced
    /// correctly but cost about **900 ms of blocking** before the capture could start, making the
    /// assistant slower at the exact moment it was trying to feel quicker.
    ///
    /// A chime is instant, is generated once, and — the part that matters most — is not speech, so
    /// neither the endpointer nor Whisper can mistake it for the beginning of a command.
    pub async fn ack(&self) {
        let cfg = self.config().await;
        if !cfg.enabled {
            return;
        }
        if self.ensure().await.is_err() {
            return;
        }
        let mut guard = self.inner.lock().await;
        let Some(inner) = guard.as_mut() else { return };
        let req = serde_json::json!({ "chime": true, "speakers": cfg.speakers }).to_string();
        if inner.stdin.write_all(format!("{req}\n").as_bytes()).await.is_err()
            || inner.stdin.flush().await.is_err()
        {
            *guard = None;
            return;
        }
        // The reply is read so the protocol stays in step, but the sidecar answers immediately — it
        // spawns the player rather than waiting for it.
        let mut line = String::new();
        if tokio::time::timeout(
            std::time::Duration::from_secs(3),
            inner.stdout.read_line(&mut line),
        )
        .await
        .is_err()
        {
            *guard = None;
        }
    }

    /// Say something without ducking, because the caller has already ducked the room.
    ///
    /// Separate from [`Self::say`] so the two ducks cannot compound: ducking an already-ducked stream
    /// would take it to 4% and then "restore" it to 15%, leaving the user's music quiet after the
    /// assistant had finished.
    pub async fn say_now(&self, text: &str) {
        self.say_inner(text, false).await;
    }

    /// Say something. Best effort by design: a failure to speak must never turn a command that worked
    /// into a command that reports failure.
    pub async fn say(&self, text: &str) {
        self.say_inner(text, true).await;
    }

    async fn say_inner(&self, text: &str, may_duck: bool) {
        let cfg = self.config().await;
        if !cfg.enabled || text.trim().is_empty() {
            return;
        }
        if let Err(e) = self.ensure().await {
            tracing::debug!("cannot speak: {e}");
            return;
        }
        let mut guard = self.inner.lock().await;
        let Some(inner) = guard.as_mut() else { return };
        let req = serde_json::json!({
            "text": text, "duck": cfg.duck && may_duck, "speakers": cfg.speakers
        })
        .to_string();
        if inner.stdin.write_all(format!("{req}\n").as_bytes()).await.is_err()
            || inner.stdin.flush().await.is_err()
        {
            *guard = None;
            return;
        }
        let mut line = String::new();
        match tokio::time::timeout(TIMEOUT, inner.stdout.read_line(&mut line)).await {
            Ok(Ok(n)) if n > 0 => {
                let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                if v["ok"].as_bool() != Some(true) {
                    tracing::debug!("speech failed: {}", v["error"].as_str().unwrap_or("?"));
                }
            }
            // A timed-out or dead sidecar is dropped rather than reused: its stdout now carries a
            // reply belonging to a request nobody is waiting for.
            _ => *guard = None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaking_is_on_by_default_now_that_the_voice_is_worth_hearing() {
        let c = SpeakConfig::default();
        assert!(c.enabled, "the assistant should answer out loud");
        assert!(c.duck, "and be audible over music");
        assert!(!c.speakers, "but follow the default output unless told otherwise");
    }

    #[test]
    fn an_empty_config_file_matches_the_defaults() {
        assert_eq!(serde_json::from_str::<SpeakConfig>("{}").unwrap(), SpeakConfig::default());
    }

    #[test]
    fn config_round_trips() {
        let c = SpeakConfig { enabled: true, duck: false, speakers: true };
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<SpeakConfig>(&s).unwrap(), c);
    }

    /// Absence of the sidecar must not be fatal — the assistant still works, it just does not talk.
    #[tokio::test]
    async fn a_missing_sidecar_is_survivable() {
        let s = Speaker::new(std::path::PathBuf::from("/nonexistent/orbit-speak.py"));
        s.say("hello").await; // must not panic
        assert!(s.unavailable_reason().await.is_some());
    }
}
