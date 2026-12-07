//! Turning the room down while the assistant is listening.
//!
//! ## Why this is separate from speaking
//!
//! The speech sidecar already ducks around its own playback, which is right for the reply. It is not
//! enough for the *listening*: asked for directly — *"with song playing out loud form my laptop speakr,
//! it isnt able to listen to me… it should duck the volume the instant it is activated, not only when
//! its speaking"*.
//!
//! That is the same problem the wake word has, one step later. The microphone is in the room and the
//! music is coming out of the same room, so a command spoken over it arrives buried. Ducking the moment
//! the wake word fires means the *command* is heard against a quiet room rather than against the music.
//!
//! It does **not** fix hearing the wake word itself over loud music — nothing here can, because the
//! ducking has to be triggered by something and the wake word is the trigger. That needs echo
//! cancellation against what the laptop is playing, which is a genuinely separate piece of work.
//!
//! ## What it ducks, and what it restores
//!
//! Individual sink **inputs**, not the sink: the reply comes out of the same sink, and lowering the sink
//! would quieten the assistant along with the music. Each stream is restored to **the level it actually
//! had**, never to a remembered constant — the rule `plugin/call.rs` documents at length, because a user
//! who had turned something down to 30 must not have it "restored" to 50.
//!
//! Held as a guard rather than a pair of calls, so every path out of an exchange restores — including
//! the error paths, of which the voice pipeline has several.

use std::sync::Arc;

/// How far other audio goes down while the assistant is listening, as a fraction of where it was.
///
/// Lower than the reply's own duck: this has to make *speech* audible to a microphone across the room,
/// which is a harder ask than making a reply audible to a person.
const DUCK_TO: f32 = 0.15;

/// One stream and the volume it had.
type Held = Vec<(String, u32)>;

/// Ducks on construction, restores on drop.
pub struct Ducked {
    held: Held,
}

impl Ducked {
    /// Turn everything that is playing down. Returns `None` when nothing was playing, so a caller can
    /// tell "quiet room" from "ducked" without asking again.
    pub async fn now() -> Option<Self> {
        let streams = sink_inputs().await;
        if streams.is_empty() {
            return None;
        }
        let mut held = Vec::new();
        for (idx, pct) in streams {
            let target = ((pct as f32 * DUCK_TO) as u32).max(1);
            if set_volume(&idx, target).await {
                held.push((idx, pct));
            }
        }
        if held.is_empty() {
            return None;
        }
        tracing::info!(streams = held.len(), "ducked the room to listen");
        Some(Self { held })
    }

    /// Put everything back now, rather than waiting for the drop.
    ///
    /// Async, which is why `Drop` cannot do the work itself: restoring runs a subprocess per stream.
    pub async fn restore(mut self) {
        let held = std::mem::take(&mut self.held);
        for (idx, pct) in held {
            set_volume(&idx, pct).await;
        }
    }
}

impl Drop for Ducked {
    fn drop(&mut self) {
        // The safety net for a path that returns without calling `restore`. `pactl` is spawned
        // detached because `Drop` cannot await — a fire-and-forget restore is far better than leaving
        // somebody's music at 15%.
        for (idx, pct) in std::mem::take(&mut self.held) {
            let _ = std::process::Command::new("pactl")
                .args(["set-sink-input-volume", &idx, &format!("{pct}%")])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }
}

async fn sink_inputs() -> Held {
    let out = match tokio::process::Command::new("pactl")
        .args(["list", "sink-inputs"])
        .output()
        .await
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&out);
    let mut found = Vec::new();
    let mut idx: Option<String> = None;
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("Sink Input #") {
            idx = Some(rest.trim().to_string());
        } else if let (Some(i), true) = (idx.as_ref(), l.starts_with("Volume:")) {
            // `Volume: front-left: 32768 /  50% / -6.02 dB, ...` — the first percentage is enough;
            // per-channel differences are not something this needs to preserve, and restoring the
            // stream's own recorded percentage puts it back where it was either way.
            if let Some(pct) = l
                .split('/')
                .nth(1)
                .and_then(|p| p.trim().trim_end_matches('%').parse::<u32>().ok())
            {
                found.push((i.clone(), pct));
            }
            idx = None;
        }
    }
    found
}

async fn set_volume(idx: &str, pct: u32) -> bool {
    matches!(
        tokio::process::Command::new("pactl")
            .args(["set-sink-input-volume", idx, &format!("{pct}%")])
            .output()
            .await,
        Ok(o) if o.status.success()
    )
}

/// Shared so the reply can be told not to duck again over the top of an existing duck.
pub type Shared = Arc<tokio::sync::Mutex<Option<Ducked>>>;

#[cfg(test)]
mod tests {
    /// The duck target has to be well below the reply's, because it is making speech audible to a
    /// microphone across a room rather than to a person next to the speaker.
    #[test]
    fn listening_ducks_harder_than_replying() {
        assert!(super::DUCK_TO <= 0.2, "0.15 was chosen to hear speech over music");
        assert!(super::DUCK_TO > 0.0, "silence would be a pause, not a duck");
    }
}
