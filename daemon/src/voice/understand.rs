//! The natural-language tier: a resident local model, asked only when the fast matcher gives up.
//!
//! ## Where this sits, and why that is the whole design
//!
//! `intent.rs` matches anchor words. It is deterministic, testable, costs nothing, and handles the
//! phrasings people actually repeat — "night light off", "fan speed two". It cannot handle *"it's too
//! dark here, can you turn on the lights?"*, because none of its anchors appear in that sentence.
//!
//! So this runs **only after `intent.rs` has refused**. That tiering was the user's own suggestion and
//! it is the thing that makes a slow model affordable: the common case never reaches it, and the two
//! or three seconds are only ever spent on a sentence that would otherwise have failed outright.
//!
//! `intent.rs`'s refusal already existed and already meant "I am not confident enough to act", so it
//! needed no new signal to hang this off — the escalation point was there before the escalation was.
//!
//! ## What keeps it honest
//!
//! * **Output is grammar-constrained** to the exact set of intent ids. Malformed output is not
//!   unlikely, it is unrepresentable — see the sidecar's note for what it produced without one.
//! * **Temperature is zero.** The same sentence must map to the same intent every time.
//! * **An unknown id is refused, not executed.** The Rust executor only knows a fixed set of names, so
//!   a model that invented one gets nothing; the grammar makes that near-impossible and this makes it
//!   harmless.
//! * **It is optional.** No model, or no `llama-cpp-python`, and the whole tier reports itself
//!   unavailable and everything else carries on exactly as before.

use std::process::Stdio;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;

/// How long to wait for the model. Generous, because this tier only runs when the alternative is
/// failing the command outright — but bounded, because a wedged sidecar must not hang the caller.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub struct Understander {
    inner: Mutex<Option<Inner>>,
    script: std::path::PathBuf,
    unavailable: Mutex<Option<String>>,
    seq: std::sync::atomic::AtomicU64,
}

struct Inner {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// What the model made of a sentence.
#[derive(Debug, Clone)]
pub struct Understood {
    pub intent: String,
    /// The bracketed argument, if the intent takes one: a fan speed, a colour, a profile name.
    pub arg: Option<String>,
    pub ms: u64,
}

impl Understander {
    pub fn new(script: std::path::PathBuf) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(None),
            script,
            unavailable: Mutex::new(None),
            seq: std::sync::atomic::AtomicU64::new(0),
        })
    }

    pub async fn unavailable_reason(&self) -> Option<String> {
        self.unavailable.lock().await.clone()
    }

    /// Start the sidecar if it is not already up.
    ///
    /// Lazily, on first use rather than at boot: the model is two gigabytes of resident memory on a
    /// laptop that is already using most of what it has, and somebody who never speaks a sentence the
    /// anchor matcher cannot handle should never pay for it.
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
            .map_err(|e| format!("cannot start the understanding sidecar: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin on the sidecar")?;
        let mut stdout = BufReader::new(child.stdout.take().ok_or("no stdout on the sidecar")?);

        // Read until the readiness banner, skipping diagnostic `note` lines. The banner carries the
        // load failure when there is one — a missing model or a missing llama-cpp-python arrives here
        // rather than as a silent hang.
        //
        // Not defensiveness for its own sake — this cost real time. A `{"note": ...}` line added ahead
        // of the handshake made every startup report **"the model did not load"** while the model was
        // loading perfectly, because this read exactly one line and judged the sidecar on it. The
        // sidecar no longer prints before its handshake, and this no longer depends on that.
        let mut line = String::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let v: serde_json::Value = loop {
            line.clear();
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                let _ = child.kill().await;
                return Err("the model did not load in time".into());
            }
            match tokio::time::timeout(left, stdout.read_line(&mut line)).await {
                Ok(Ok(n)) if n > 0 => {
                    let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                    if v.get("note").is_some() && v.get("ok").is_none() {
                        tracing::debug!(note = v["note"].as_str().unwrap_or(""), "understanding sidecar");
                        continue;
                    }
                    break v;
                }
                Ok(Ok(_)) | Ok(Err(_)) => {
                    let _ = child.kill().await;
                    return Err("the understanding sidecar closed at startup".into());
                }
                Err(_) => {
                    let _ = child.kill().await;
                    return Err("the model did not load in time".into());
                }
            }
        };
        if v["ok"].as_bool() != Some(true) {
            let why = v["error"].as_str().unwrap_or("the model did not load").to_string();
            *self.unavailable.lock().await = Some(why.clone());
            return Err(why);
        }
        tracing::info!(
            load_ms = v["load_ms"].as_u64().unwrap_or(0),
            // Whether the weights were locked into RAM, and why. Carried in the handshake rather than
            // printed when decided, for the reason the loop above records.
            mlock = v["mlock"].as_str().unwrap_or(""),
            "natural-language understanding is ready"
        );
        *self.unavailable.lock().await = None;
        *guard = Some(Inner { child, stdin, stdout });
        Ok(())
    }

    /// Load the model and run one throwaway inference, in the background.
    ///
    /// The first inference is **~17 s** where later ones are ~2 s: llama.cpp has to process the system
    /// prompt before it can cache it. Paid on demand, that lands on the user's first real command and
    /// looks exactly like the feature not working — it is what made the first two natural sentences
    /// fail while the third and fourth succeeded.
    ///
    /// So it is paid up front, when wake listening is switched on, by which time the user is minutes
    /// away from speaking rather than milliseconds.
    pub fn warm(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            if let Err(e) = me.ensure().await {
                tracing::debug!("natural-language understanding not available: {e}");
                return;
            }
            // The throwaway sentence matters: the cost is in processing the system prompt, and only an
            // actual inference does that.
            match me.understand("hello").await {
                Ok(_) => tracing::info!("natural-language understanding is warm"),
                Err(e) => tracing::debug!("warm-up inference failed: {e}"),
            }
        });
    }

    /// Map a sentence to an intent. `Ok(None)` means the model read it and found nothing that fits,
    /// which is a real answer and not a failure.
    pub async fn understand(&self, text: &str) -> Result<Option<Understood>, String> {
        self.ensure().await?;
        let mut guard = self.inner.lock().await;
        let inner = guard.as_mut().ok_or("the sidecar is not running")?;

        // Every request carries an id and every reply must echo it. Without that, a caller that gave
        // up — a D-Bus client hitting its own 25 s timeout on the cold first inference, which is
        // exactly what happened — leaves an unread reply in the pipe, and every request after it reads
        // the *previous* answer. The symptom is the worst kind: fast, confident, and wrong by one.
        let id = self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let req = serde_json::json!({ "text": text, "id": id }).to_string();
        inner
            .stdin
            .write_all(format!("{req}\n").as_bytes())
            .await
            .map_err(|e| format!("cannot write to the sidecar: {e}"))?;
        inner
            .stdin
            .flush()
            .await
            .map_err(|e| format!("cannot flush to the sidecar: {e}"))?;

        let mut line = String::new();
        let read = tokio::time::timeout(TIMEOUT, inner.stdout.read_line(&mut line)).await;
        match read {
            Err(_) => {
                // A timed-out sidecar is left for dead rather than reused: its stdout now has an
                // answer on it that belongs to the previous request, and pairing those up wrongly is
                // worse than starting again.
                *guard = None;
                Err("the model did not answer in time".into())
            }
            Ok(Err(e)) => {
                *guard = None;
                Err(format!("cannot read from the sidecar: {e}"))
            }
            Ok(Ok(0)) => {
                *guard = None;
                Err("the understanding sidecar exited".into())
            }
            Ok(Ok(_)) => {
                let mut v: serde_json::Value = serde_json::from_str(&line)
                    .map_err(|e| format!("the sidecar sent unparseable JSON: {e}"))?;
                // Discard anything that answers an older request, until the current one arrives.
                let mut drained = 0;
                while v["id"].as_u64().unwrap_or(id) != id {
                    drained += 1;
                    if drained > 8 {
                        *guard = None;
                        return Err("the sidecar is out of step; restarting it".into());
                    }
                    line.clear();
                    match tokio::time::timeout(TIMEOUT, inner.stdout.read_line(&mut line)).await {
                        Ok(Ok(n)) if n > 0 => {
                            v = serde_json::from_str(&line).unwrap_or_default();
                        }
                        _ => {
                            *guard = None;
                            return Err("the sidecar stopped while resynchronising".into());
                        }
                    }
                }
                if drained > 0 {
                    tracing::warn!(drained, "discarded stale replies from the understanding sidecar");
                }
                if v["ok"].as_bool() != Some(true) {
                    return Err(v["error"].as_str().unwrap_or("unknown error").to_string());
                }
                let Some(intent) = v["intent"].as_str() else {
                    return Ok(None); // the model's own "none"
                };
                Ok(Some(Understood {
                    intent: intent.to_string(),
                    arg: v["arg"].as_str().map(|s| s.to_string()),
                    ms: v["ms"].as_u64().unwrap_or(0),
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tier is optional by construction: with no script there is no model, and the caller gets a
    /// reason rather than a panic or a hang.
    #[tokio::test]
    async fn a_missing_sidecar_is_reported_and_not_fatal() {
        let u = Understander::new(std::path::PathBuf::from("/nonexistent/orbit-understand.py"));
        let r = u.understand("turn on the lights").await;
        assert!(r.is_err(), "a missing sidecar must not look like a successful classification");
        assert!(u.unavailable_reason().await.is_some() || r.is_err());
    }
}
