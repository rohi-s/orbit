//! Streaming speech recognition, so a command is transcribed *while* it is being spoken.
//!
//! This exists for one number. Whisper costs ~1.9 s on this machine and cannot start until the
//! recording is finished, because it processes a fixed 30-second window — measured, 5.8 s and 3.4 s of
//! audio took the same time. Vosk decodes incrementally at ~0.45x realtime, so fed the same chunks the
//! pump is already reading, it is always caught up: the final result arrives **34 ms** after the last
//! byte of audio rather than 1.9 s after it.
//!
//! That is the difference between an assistant that pauses and one that does not, and it is
//! architecture, not model quality. A bigger model would be slower; more threads measured 50% *worse*
//! on this CPU. See [`super::transcribe`] for the accurate-but-late path, which is still the fallback:
//! Vosk's free-form text is worse than Whisper's, so the rule is act on the streamed text when the
//! anchor matcher trusts it, and pay for Whisper only when it does not.
//!
//! ## It is allowed to be missing
//!
//! Every call here degrades to "no streaming" rather than to an error. If Vosk is not installed, or
//! the sidecar dies mid-utterance, the capture still completes and Whisper still runs — the user gets
//! the old latency, not a failure. That is why [`Streamer::feed`] returns nothing and
//! [`Streamer::finish`] returns an `Option`.

use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{mpsc, Mutex};

/// How long to wait for the final result after the utterance is closed.
///
/// Generous next to the 34 ms it actually takes, because the cost of being wrong is asymmetric: too
/// short and a good transcript is thrown away, too long and a broken sidecar delays one command by a
/// second before the Whisper path takes over anyway.
const FINAL_TIMEOUT_MS: u64 = 1200;

/// Startup budget. The Vosk model loads in ~1.5 s here; the sidecar is started once and kept.
const READY_TIMEOUT_SECS: u64 = 30;

pub struct Streamer {
    script: std::path::PathBuf,
    inner: Mutex<Option<Inner>>,
    /// The most recent partial transcript. Written by the reader task, read by the endpointer — which
    /// is the whole reason partials are surfaced at all: a partial that already forms a complete
    /// command means there is nothing left to wait for.
    partial: Arc<Mutex<String>>,
    /// Why streaming is unavailable, when it is. Never a bare false — §3.2.
    reason: Mutex<Option<String>>,
}

struct Inner {
    child: Child,
    stdin: ChildStdin,
    /// Finals from the reader task, one per language. Sized for a few languages rather than one: the
    /// sidecar runs every installed recogniser over the same audio and reports each separately.
    finals: mpsc::Receiver<(String, String)>,
    /// Which languages this sidecar is running, from its ready line. Needed so `finish` knows how many
    /// finals to wait for rather than taking the first and leaving the rest in the channel for the
    /// *next* capture to mistake for its own.
    langs: Vec<String>,
}

impl Streamer {
    pub fn new(script: std::path::PathBuf) -> Arc<Self> {
        Arc::new(Self {
            script,
            inner: Mutex::new(None),
            partial: Arc::new(Mutex::new(String::new())),
            reason: Mutex::new(None),
        })
    }

    pub async fn unavailable_reason(&self) -> Option<String> {
        self.reason.lock().await.clone()
    }

    /// Start the sidecar if it is not already up. Cheap to call repeatedly.
    pub async fn ensure(&self) -> Result<(), String> {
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
            .map_err(|e| format!("cannot start the streaming sidecar: {e}"))?;
        let stdin = child.stdin.take().ok_or("streaming sidecar has no stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().ok_or("no stdout")?);

        let mut line = String::new();
        let ready = tokio::time::timeout(
            std::time::Duration::from_secs(READY_TIMEOUT_SECS),
            stdout.read_line(&mut line),
        )
        .await;
        match ready {
            Ok(Ok(n)) if n > 0 => {}
            _ => {
                let _ = child.kill().await;
                return Err("the streaming sidecar did not start".into());
            }
        }
        let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
        if v["ok"].as_bool() != Some(true) {
            let _ = child.kill().await;
            let why = v["error"].as_str().unwrap_or("unknown reason").to_string();
            *self.reason.lock().await = Some(why.clone());
            return Err(why);
        }
        let langs: Vec<String> = v["langs"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_else(|| vec!["en".to_string()]);
        tracing::info!(
            langs = ?langs,
            models = ?v["models"],
            load_ms = v["load_ms"].as_u64().unwrap_or(0),
            "streaming recognition ready"
        );

        // One reader task for the lifetime of the child. Partials go to shared state (only the latest
        // matters); finals go down a channel (each one is awaited by exactly one caller).
        let (tx, rx) = mpsc::channel(langs.len().max(1) * 2);
        let partial = self.partial.clone();
        tokio::spawn(async move {
            let mut lines = stdout.lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let v: serde_json::Value = match serde_json::from_str(&l) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if let Some(p) = v["partial"].as_str() {
                    // Only one partial is kept, and the endpointer reads it to decide whether a
                    // complete command has been said. Whichever recogniser last produced something
                    // wins, which is fine: the endpointer only needs *a* plausible reading to know the
                    // speaker has stopped adding words, and the final results are what get acted on.
                    *partial.lock().await = p.to_string();
                } else if let Some(f) = v["final"].as_str() {
                    let lang = v["lang"].as_str().unwrap_or("en").to_string();
                    if tx.send((lang, f.to_string())).await.is_err() {
                        return; // nobody left to tell
                    }
                } else if let Some(note) = v["note"].as_str() {
                    tracing::debug!(note, "streaming sidecar");
                }
            }
        });

        *guard = Some(Inner { child, stdin, finals: rx, langs });
        *self.reason.lock().await = None;
        Ok(())
    }

    /// Hand one chunk of PCM to the recogniser. Never fails upward: a dead sidecar is dropped so the
    /// next capture starts a fresh one, and the utterance falls back to Whisper.
    pub async fn feed(&self, pcm: &[u8]) {
        let mut guard = self.inner.lock().await;
        let Some(inner) = guard.as_mut() else { return };
        let len = (pcm.len() as u32).to_be_bytes();
        if inner.stdin.write_all(&len).await.is_err()
            || inner.stdin.write_all(pcm).await.is_err()
            || inner.stdin.flush().await.is_err()
        {
            tracing::warn!("the streaming sidecar stopped accepting audio; falling back to Whisper");
            *self.reason.lock().await = Some("the streaming sidecar stopped accepting audio".into());
            *guard = None; // dropped, and `kill_on_drop` reaps it
        }
    }

    /// The transcript so far. Empty when streaming is not running, which reads as "no evidence yet"
    /// everywhere it is used.
    pub async fn partial(&self) -> String {
        self.partial.lock().await.clone()
    }

    /// Close the utterance and take every recogniser's final transcript, as `(language, text)`.
    ///
    /// Collects one per language rather than the first to arrive. Taking only the first would leave the
    /// others sitting in the channel, and the *next* capture would read them as its own — the same
    /// class of bug as a stale partial, and harder to notice because the text would be real words
    /// somebody actually said, just from the previous exchange.
    ///
    /// Always clears the partial, on every path including the failures. A stale partial would be read
    /// by the next capture's endpointer as a complete command and end it before a word had been said.
    pub async fn finish(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        {
            let mut guard = self.inner.lock().await;
            let Some(inner) = guard.as_mut() else {
                self.partial.lock().await.clear();
                return out;
            };
            let want = inner.langs.len().max(1);
            if inner.stdin.write_all(&0u32.to_be_bytes()).await.is_ok()
                && inner.stdin.flush().await.is_ok()
            {
                let deadline = std::time::Duration::from_millis(FINAL_TIMEOUT_MS);
                let started = std::time::Instant::now();
                while out.len() < want {
                    let left = deadline.saturating_sub(started.elapsed());
                    if left.is_zero() {
                        tracing::warn!(
                            got = out.len(),
                            want,
                            "the streaming sidecar did not finalise every language in time"
                        );
                        // Dropped rather than kept: an unread final would be picked up by the next
                        // capture as its own.
                        *guard = None;
                        break;
                    }
                    match tokio::time::timeout(left, inner.finals.recv()).await {
                        Ok(Some(pair)) => out.push(pair),
                        Ok(None) => {
                            tracing::warn!("the streaming sidecar closed before answering");
                            *guard = None;
                            break;
                        }
                        Err(_) => continue, // loop re-checks the deadline
                    }
                }
            } else {
                *guard = None;
            }
        }
        self.partial.lock().await.clear();
        out
    }

    pub async fn shutdown(&self) {
        if let Some(mut inner) = self.inner.lock().await.take() {
            let _ = inner.child.kill().await;
        }
        self.partial.lock().await.clear();
    }
}
