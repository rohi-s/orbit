//! Voice control — PROJECT_PLAN Phase 6 / T28.
//!
//! Speak a command; the laptop does it. Four stages, each in its own place:
//!
//! 1. **Capture** — `transcribe::record`, 16 kHz mono from the default source.
//! 2. **Recognise** — `transcribe::Transcriber`, a resident `faster-whisper` sidecar.
//! 3. **Understand** — `intent`, fuzzy pattern matching that refuses when unsure.
//! 4. **Act** — this module, driving things the daemon already does.
//!
//! ## Why there is no AI model in the loop
//!
//! Measured on this laptop: `base` int8 loads in ~2 s (once) and transcribes a short command in
//! **1.5-2.1 s**. `small` costs 4.3 s and is no more accurate on the same input. An LLM on top
//! would add 15-25 s, which makes "turn off the light" slower than standing up. So understanding is
//! a pattern table, and the price of that is handled honestly: it refuses rather than guesses.
//!
//! ## The wake word — where it went, and how this note changed
//!
//! This section used to say the wake word *"belongs on the Orbit Node"*, and that listening was
//! therefore always triggered explicitly, so this was *"deliberately not a hidden always-on microphone
//! on the laptop."*
//!
//! **Both halves of that are now out of date, and the second one matters.** The node cannot run a
//! wake-word model: `docs/PROJECT_PLAN.md` §9a.1 measured that core as already saturated by LEDs, Wi-Fi,
//! I2S and encoder interrupts, and pre-authorised moving the wake word to the laptop. So it moved — see
//! [`wake`], which carries the full reasoning and the measurements.
//!
//! What is true now, stated plainly because a privacy posture should not change in a commit message:
//!
//! * the laptop's microphone **is** read continuously, but only while wake listening is switched on,
//!   which is **off by default** and persisted in `~/.config/orbit/wake.json`;
//! * audio is held in memory and passed to the detector; it is never written to disk and never leaves
//!   the machine;
//! * nothing downstream — no transcription, no model, no action — runs unless the wake word fires;
//! * there is a hard mute that stops the capture process outright, not a flag that discards frames;
//! * while a capture is live the strip glows, so the room can see that the microphone is open.
//!
//! `orbitctl voice listen` and the D-Bus method still work exactly as before, and are still the only
//! path when wake listening is off.

pub mod duck;
pub mod history;
pub mod intent;
pub mod speak;
pub mod aec;
pub mod reference;
pub mod stream;
pub mod transcribe;
pub mod understand;
pub mod wake;

use std::sync::Arc;

use serde::Serialize;
use tokio::sync::Mutex;

/// How long a follow-up turn listens for.
/// How well the streamed transcript must match before it is acted on without asking Whisper.
///
/// Set at the same bar as an ordinary confident match rather than higher. The streamed text is the less
/// accurate of the two recognisers, but the anchor matcher's score is about the *command*, not about the
/// audio: if the words present are enough to identify one intent unambiguously, a second opinion costs
/// 1.9 s and changes nothing. Below this, Whisper runs and its answer is used instead.
const STREAM_TRUST_SCORE: f32 = 0.9;

const FOLLOW_UP_SECS: f32 = 6.0;

/// How long it waits for somebody to start speaking before giving the microphone back.
///
/// Short, because this runs after **every** successful command: two and a half seconds of quiet is a
/// clear "nothing more", and anything longer would make the strip's glow linger after every request.
const FOLLOW_UP_QUIET_SECS: f32 = 2.5;

/// The most consecutive follow-ups before the wake word is required again.
///
/// A limit rather than an endless conversation: without one, a room with a television in it could keep
/// the microphone open indefinitely by never quite going quiet.
const FOLLOW_UP_TURNS: usize = 4;

use crate::integration::esp::{Command, Esp};
use crate::integration::hyperhdr::DEFAULT_PRIORITY;
use crate::integration::light::Light;
use crate::plugin::media::MediaPlugin;

/// Colours a command can name, and what they mean.
///
/// Warm white is first because it is what "lights on" should give you, not clinical 6500 K.
const COLOURS: &[(&str, [u8; 3])] = &[
    ("warm", [255, 190, 120]),
    ("white", [255, 255, 255]),
    ("cool", [200, 220, 255]),
    ("red", [255, 0, 0]),
    ("green", [0, 255, 0]),
    ("blue", [0, 80, 255]),
    ("orange", [255, 120, 0]),
    ("purple", [160, 0, 255]),
];

#[derive(Debug, Clone, Serialize)]
pub struct Result_ {
    /// What was heard, verbatim. Always present, including on a refusal — the most useful thing
    /// when a command does not work is knowing what the machine thought you said.
    pub heard: String,
    pub transcribe_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    pub acted: bool,
    /// What happened, in words, for either outcome.
    pub outcome: String,
}

pub struct VoiceEngine {
    transcriber: Arc<transcribe::Transcriber>,
    light: Arc<Light>,
    esp: Arc<Esp>,
    media: Arc<MediaPlugin>,
    profiles: Arc<crate::automation::profiles::Profiles>,
    conn: zbus::Connection,
    /// Speak results back, when `espeak-ng` is available.
    speak: std::sync::atomic::AtomicBool,
    /// The natural-language tier, consulted only when the anchor matcher refuses.
    understand: Arc<understand::Understander>,
    /// Piper, for replying out loud.
    speaker: Arc<speak::Speaker>,
    /// The last command that actually did something, for pronouns.
    ///
    /// *"turn it off"* is the most natural thing to say and the one thing the assistant could not
    /// understand, because "it" is not in any anchor list and the model was given no idea what had just
    /// happened. This is the whole of the context it needs: what was done, and to what.
    ///
    /// Deliberately only the **last acted** command, not the last thing heard. A refusal is not
    /// something "it" can refer to, and neither is a question — after "is the main light on", "turn it
    /// off" means the main light, which is what the *subject* of the question was, so questions record
    /// their subject too.
    last_subject: Mutex<Option<String>>,
    /// Which recogniser produced the last transcript, for the history. Held rather than threaded
    /// through `handle_text`, whose signature is public and used by callers that have no engine.
    last_engine: Mutex<String>,
}

impl VoiceEngine {
    pub fn new(
        script: std::path::PathBuf,
        light: Arc<Light>,
        esp: Arc<Esp>,
        media: Arc<MediaPlugin>,
        profiles: Arc<crate::automation::profiles::Profiles>,
        conn: zbus::Connection,
    ) -> Arc<Self> {
        // `base`, and this reverses a change made hours earlier on a bad measurement.
        //
        // `tiny` was chosen for speed after timing both on an **espeak-synthesised** phrase, where they
        // produced byte-identical output and tiny was 0.6 s faster. That test signal was clean, and it
        // hid the thing that actually matters. On a real capture from the wall-facing INMP441:
        //
        //   tiny, raw        -> "He is the alms.  He."
        //   tiny, levelled   -> "He is always he"
        //   base, raw        -> "Hey Jarvis."
        //   base, levelled   -> "Hey, Jarvis.  Hey?"
        //
        // Small Whisper models degrade far faster than large ones as the signal gets worse, and this
        // signal is reflected off a wall. `base` was also **not slower** on that clip (1.51 s against
        // tiny's 1.87 s) because `vad_filter` trims what it has to decode — so the speed argument for
        // tiny evaporated on the audio that exists rather than the audio that was tested.
        //
        // The lesson, which is the same one this project keeps relearning: measure on the real signal.
        let script_dir = script.parent().map(|d| d.to_path_buf());
        let model = std::env::var("ORBIT_WHISPER_MODEL").unwrap_or_else(|_| "base".into());
        Arc::new(Self {
            transcriber: transcribe::Transcriber::new(script, &model),
            light,
            esp,
            media,
            profiles,
            conn,
            // Was false because espeak made it unpleasant. Piper does not, so the default follows
            // the persisted preference, which itself defaults to on.
            speak: std::sync::atomic::AtomicBool::new(speak::load_config().enabled),
            last_subject: Mutex::new(None),
            last_engine: Mutex::new("text".into()),
            speaker: speak::Speaker::new(
                std::env::var_os("ORBIT_SPEAK_SCRIPT")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| {
                        script_dir
                            .clone()
                            .map(|d| d.join("orbit-speak.py"))
                            .unwrap_or_default()
                    }),
            ),
            understand: understand::Understander::new(
                std::env::var_os("ORBIT_UNDERSTAND")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| {
                        script_dir
                            .map(|d| d.join("orbit-understand.py"))
                            .unwrap_or_default()
                    }),
            ),
        })
    }

    /// Start loading the natural-language model and the voice in the background.
    pub fn warm_understanding(&self) {
        self.understand.warm();
        self.speaker.warm();
    }

    pub fn set_speak(&self, on: bool) {
        self.speak.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Say something out loud, through Piper.
    ///
    /// The `espeak-ng` call this replaced is why replies were switched off by default: a formant
    /// synthesiser announcing "night light on" sounds like a fault report. See `speak.rs`.
    ///
    /// Best effort by design: a failure to speak must never turn a command that worked into a
    /// command that reports failure.
    async fn say(&self, text: &str) {
        // The old `speak` flag still gates it, so `orbitctl voice speak off` keeps working — but the
        // preference now lives in `speak.json` and defaults to on.
        if !self.speak.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        self.speaker.say(text).await;
    }

    pub fn speaker(&self) -> &Arc<speak::Speaker> {
        &self.speaker
    }

    /// What to do when the wake word fires: glow, listen, act, reply.
    ///
    /// The glow is the point of the ordering here. It goes up **before** recording starts and comes down
    /// in every exit path, because a microphone indicator that is only correct on the happy path is
    /// worse than none — somebody would learn to trust it and then be wrong. `listen` can fail on the
    /// recorder, on the transcriber, or on a refusal, and all three land here.
    ///
    /// Speaking the outcome is deliberately left to `listen`'s own `say`, so the wake path and the
    /// push-to-talk path reply identically. Two code paths that answer the same words differently is
    /// exactly the kind of drift this project keeps writing down.
    pub async fn woken(&self, word: &str, wake: &Arc<wake::Wake>) -> Result_ {
        tracing::info!(word, "wake word accepted; listening");
        self.light.set_listening(true).await;

        // ── Duck the room the instant it activates ───────────────────────────────────
        //
        // Not when it starts speaking — when it starts *listening*. The microphone is across the room
        // and the music is in the same room, so a command spoken over it arrives buried. Asked for
        // exactly that way: *"it should duck the volume the instant it is activated, not only when its
        // speaking"*.
        //
        // Held for the whole exchange, follow-up turns included, and restored once at the end rather
        // than around each turn — a duck that lifts between "turn on the light" and "now dim it" would
        // put the music back up in the middle of the conversation.
        let ducked = duck::Ducked::now().await;

        // Acknowledged out loud, and *before* the capture starts. The wake word firing is the one moment
        // the user has no other evidence anything happened — the strip glow is behind them if they are
        // facing a screen — and "did it hear me?" is what makes people repeat the wake word, which is
        // what made it look like multiple instances were starting.
        //
        // A real word, because "Mm?" was read out as "em em" — Piper spells anything that is not
        // lexical, so a non-verbal hum is not available through a text interface. "Yes?" is one syllable,
        // unambiguous, and cached (see `Speaker::ack`) so it costs no synthesis time.
        self.speaker.ack().await;

        let mut r = self.listen_from_wake(wake, wake::CAPTURE_SECS, 0.0).await;

        // ── Follow-up, without saying the wake word again ────────────────────────────
        //
        // After a reply the assistant keeps listening for a few seconds, so a conversation can carry
        // on: "turn on the light" … "now dim it". The window is short and it *gives up when the room
        // stays quiet*, so the microphone is not held open after every single command — which is the
        // difference between a follow-up window and simply always listening.
        //
        // The glow stays up throughout, so the window is visible rather than something you have to
        // remember. And detections stay suppressed for the whole of `woken`, so the follow-up cannot
        // be interrupted by the wake word being heard in the reply.
        let mut turns = 0;
        while r.acted && turns < FOLLOW_UP_TURNS {
            turns += 1;
            let next = self
                .listen_from_wake(wake, FOLLOW_UP_SECS, FOLLOW_UP_QUIET_SECS)
                .await;
            if next.heard.trim().is_empty() {
                break; // nobody carried on; back to needing the wake word
            }
            tracing::info!(heard = ?next.heard, turn = turns, "follow-up");
            r = next;
        }

        self.light.set_listening(false).await;
        if let Some(d) = ducked {
            d.restore().await;
        }
        // Logged here, unconditionally. Every early-return path in the capture chain builds a `Result_`
        // and hands it back to a caller that discards it — so a failure to capture was completely
        // silent, which is how a deadlock looked like "the wake word works and nothing else does".
        if r.acted {
            tracing::info!(heard = ?r.heard, outcome = ?r.outcome, "voice command acted on");
        } else {
            tracing::info!(heard = ?r.heard, outcome = ?r.outcome, "voice command not acted on");
        }
        // `say_now`: the room is already ducked for the whole exchange, and ducking again would leave
        // the music at 4% and then restore it to 15%.
        self.speaker.say_now(&r.outcome).await;
        r
    }

    /// Capture the command from **the stream the wake word arrived on**, not from a fresh recorder.
    ///
    /// This is the fix for the wake word working perfectly while every command transcribed as nothing.
    /// `listen()` records with `pw-record` — the laptop microphone — and on this machine that delivers
    /// bit-exact zeros, so the logs read `wake word accepted` then `nothing was said`, ten times in a
    /// row. The audio was already flowing; it was being ignored.
    ///
    /// Opening a second reader would have been wrong even on a machine with a working microphone: the
    /// only real microphone is across the network on the node, and two consumers competing for it is a
    /// worse arrangement than one stream serving both.
    async fn listen_from_wake(
        &self,
        wake: &Arc<wake::Wake>,
        secs: f32,
        give_up_after: f32,
    ) -> Result_ {
        let (pcm, streamed) = match wake.capture_pcm_until(secs, give_up_after).await {
            Ok(p) => p,
            Err(e) => {
                return Result_ {
                    heard: String::new(),
                    transcribe_ms: 0,
                    intent: None,
                    acted: false,
                    outcome: format!("could not capture the command: {e}"),
                }
            }
        };

        // ── The fast path: act on what was recognised while it was being said ────────────────
        //
        // Streaming recognition has a transcript ready ~34 ms after the last word, where Whisper costs
        // ~1.9 s and cannot start any earlier. Vosk's free-form text is the *less* accurate of the two,
        // so the rule is not "prefer the fast one" — it is "act on the fast one only when the anchor
        // matcher is confident about it, and pay for Whisper otherwise". The matcher is the judge that
        // makes this safe: a mis-recognition that still matches a command at high confidence is
        // overwhelmingly likely to be the command that was said.
        //
        // Nothing is written to disk on this path, which is the third of the three savings: no
        // levelling, no WAV, no file to delete.
        // Every installed recogniser transcribed the same audio — English and Hindi both run, at a
        // combined 0.562x realtime, which is why no language setting exists. The right one is chosen by
        // *result* rather than by detection: whichever transcript the anchor matcher scores highest.
        //
        // This degrades in the correct direction. Fed Hindi, the English model returns obvious nonsense
        // ("been carbon the ghetto" for "पंखा बंद करो") which matches nothing, while the Hindi model
        // returns the sentence verbatim. Fed English, the reverse. Whisper's own language detection was
        // measured and rejected for this job: 14 of 20 correct, and it broke working English — "turn on
        // the main light" was detected as Thai.
        let mut best: Option<(f32, &str, &str, intent::Match)> = None;
        for (lang, text) in &streamed {
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            if let intent::Outcome::Matched(m) = intent::match_intent(text, None) {
                if best.as_ref().is_none_or(|(s, ..)| m.score > *s) {
                    best = Some((m.score, lang.as_str(), text, m));
                }
            }
        }
        if let Some((score, lang, text, _)) = &best {
            if *score >= STREAM_TRUST_SCORE {
                tracing::info!(engine = "stream", lang = %lang, heard = ?text,
                               score = format!("{score:.2}"), "transcribed");
                *self.last_engine.lock().await = format!("stream:{lang}");
                let text = text.to_string();
                return self.handle_text(&text, None, 0).await;
            }
        }

        // Nothing was confident enough to act on. Before paying 1.9 s for Whisper, hand the model the
        // transcript most likely to be a real sentence — the one that is not in the Latin alphabet, if
        // there is one, because a non-Latin transcript is *evidence of its own correctness*: the Hindi
        // recogniser only produces Devanagari, and the English one never does. The anchor matcher
        // refuses Devanagari by construction (every anchor is ASCII), so this is the only route by
        // which a Hindi command can be understood at all, and the model handles it well.
        if let Some((lang, text)) = streamed
            .iter()
            .find(|(_, t)| !t.trim().is_empty() && t.chars().any(|c| !c.is_ascii()))
        {
            let text = text.trim().to_string();
            tracing::info!(engine = "stream", lang = %lang, heard = ?text,
                           "not an anchor match; asking the model");
            *self.last_engine.lock().await = format!("stream:{lang}");
            let r = self.handle_text(&text, None, 0).await;
            if r.acted {
                return r;
            }
        }
        if let Some((score, lang, text, _)) = &best {
            tracing::debug!(lang = %lang, heard = ?text, score = format!("{score:.2}"),
                            "the streamed transcript was not confident enough; asking Whisper");
        }

        // Levelled before it is written. The microphone is across the room and delivers speech at
        // roughly 8% of full scale; Whisper returns nothing at all from that, or invents a phrase.
        let mut pcm = pcm;
        let gain = transcribe::normalise_for_asr(&mut pcm);
        tracing::info!(
            secs = format!("{:.1}", pcm.len() as f32 / 32000.0),
            gain = format!("{gain:.1}x"),
            "captured a command"
        );
        let wav = std::env::temp_dir().join(format!("orbit-wake-{}.wav", std::process::id()));
        if let Err(e) = transcribe::write_wav_16k_mono(&pcm, &wav).await {
            return Result_ {
                heard: String::new(),
                transcribe_ms: 0,
                intent: None,
                acted: false,
                outcome: e,
            };
        }
        let t = match self.transcriber.transcribe(&wav).await {
            Ok(t) => t,
            Err(e) => {
                let _ = tokio::fs::remove_file(&wav).await;
                return Result_ {
                    heard: String::new(),
                    transcribe_ms: 0,
                    intent: None,
                    acted: false,
                    outcome: format!("speech recognition failed: {e}"),
                };
            }
        };
        // Same rule as `listen`: a recording of someone's room is not something to leave in /tmp.
        let _ = tokio::fs::remove_file(&wav).await;
        tracing::info!(engine = %t.engine, ms = t.ms, heard = ?t.text, "transcribed");
        *self.last_engine.lock().await = t.engine.clone();
        self.handle_text(&t.text, t.confidence, t.ms).await
    }

    /// Record, transcribe, match, act.
    pub async fn listen(&self, seconds: f32) -> Result_ {
        let wav = std::env::temp_dir().join(format!("orbit-voice-{}.wav", std::process::id()));
        if let Err(e) = transcribe::record(seconds, &wav).await {
            return Result_ {
                heard: String::new(),
                transcribe_ms: 0,
                intent: None,
                acted: false,
                outcome: format!("could not record: {e}"),
            };
        }
        let t = match self.transcriber.transcribe(&wav).await {
            Ok(t) => t,
            Err(e) => {
                let _ = tokio::fs::remove_file(&wav).await;
                return Result_ {
                    heard: String::new(),
                    transcribe_ms: 0,
                    intent: None,
                    acted: false,
                    outcome: format!("speech recognition failed: {e}"),
                };
            }
        };
        // Removed immediately. A recording of someone's room is not something to leave in /tmp.
        let _ = tokio::fs::remove_file(&wav).await;

        self.handle_text(&t.text, t.confidence, t.ms).await
    }

    /// Act on already-transcribed text.
    ///
    /// Public so the whole understanding-and-acting path can be exercised without a microphone,
    /// which is how every intent below was tested.
    pub async fn handle_text(
        &self,
        text: &str,
        confidence: Option<f64>,
        transcribe_ms: u64,
    ) -> Result_ {
        // ── Several commands in one sentence ────────────────────────────────────────────────
        //
        // "turn on the main light and start the fan" is one utterance and two actions. The matcher
        // scores a single intent against the whole sentence, so a two-command sentence scores badly for
        // both and is refused — splitting first is the whole of the fix.
        //
        // **A split is only acted on when every part matches something.** "set the strip to black and
        // white" splits perfectly well and means one thing, so the split has to be checked rather than
        // trusted; there is a test for exactly that phrase. Falling back to the whole sentence costs
        // nothing, because the whole sentence is what would have been tried anyway.
        //
        // Safety: the relay stagger is **not this code's to violate**. It lives in the ESP8266
        // firmware — a 12-deep queue with 1.5 s spacing measured from when an action actually runs
        // (`firmware/nodemcu/NODEMCU_v1.6/NODEMCU_v1.6.ino`, `processActionQueue`). Two relay commands
        // issued back to back are serialised by the device. `MAX_PARTS` is 4, well inside that queue.
        // The visible consequence is that the second relay in a sentence takes effect ~1.5 s later,
        // which the reply reflects rather than hides.
        let parts = intent::split_commands(text);
        if parts.len() > 1 {
            let every_part_matches = parts.iter().all(|p| {
                matches!(intent::match_intent(p, None), intent::Outcome::Matched(_))
            });
            if every_part_matches {
                tracing::info!(parts = parts.len(), heard = ?text, "several commands in one sentence");
                let mut outcomes: Vec<String> = Vec::new();
                let mut intents: Vec<String> = Vec::new();
                let mut acted_any = false;
                for part in &parts {
                    // Resolved per part, in order, so a later "it" refers to what an earlier part just
                    // did: "turn on the light and dim it" works because the first part records the
                    // subject before the second is matched.
                    let resolved = self.resolve_pronouns(part).await;
                    let r = self
                        .decide_and_act(&resolved, confidence, transcribe_ms)
                        .await;
                    acted_any |= r.acted;
                    if let Some(i) = &r.intent {
                        intents.push(i.clone());
                    }
                    outcomes.push(r.outcome);
                }
                let combined = Result_ {
                    heard: text.to_string(),
                    transcribe_ms,
                    intent: Some(intents.join(" + ")),
                    acted: acted_any,
                    // Every part's outcome, joined. A sentence where the first command worked and the
                    // second could not reach the ESP has to say so — reporting one flat success or one
                    // flat failure would be wrong in both directions.
                    outcome: outcomes.join(" "),
                };
                history::append(history::Entry {
                    at: history::now_secs(),
                    heard: combined.heard.clone(),
                    engine: self.last_engine.lock().await.clone(),
                    intent: combined.intent.clone(),
                    acted: combined.acted,
                    outcome: combined.outcome.clone(),
                });
                return combined;
            }
            tracing::debug!(heard = ?text, "the sentence splits, but not every part is a command");
        }

        // Pronouns are resolved before anything looks at the words, so all three tiers benefit: the
        // grammar, the anchor matcher and the model all see "turn the main light off" rather than
        // "turn it off". Substituting here rather than teaching each tier about context is what keeps
        // this to one place.
        let resolved = self.resolve_pronouns(text).await;
        if resolved != text {
            tracing::info!(from = ?text, to = ?resolved, "resolved a pronoun");
        }
        let r = self.decide_and_act(&resolved, confidence, transcribe_ms).await;
        // Recorded here, at the one place every utterance ends up, rather than at each of the four
        // paths that can produce a result. Transcripts only — see `history.rs`.
        history::append(history::Entry {
            at: history::now_secs(),
            heard: r.heard.clone(),
            engine: self.last_engine.lock().await.clone(),
            intent: r.intent.clone(),
            acted: r.acted,
            outcome: r.outcome.clone(),
        });
        r
    }

    /// Replace "it" / "that" / "them" with whatever was last acted on.
    ///
    /// Only when there is nothing else it could refer to: a sentence that already names a light is left
    /// alone, because "turn the night light off and dim it" is not asking about the main light. And only
    /// when something has actually been done — with no history, "turn it off" is genuinely unanswerable
    /// and should be refused rather than guessed at.
    async fn resolve_pronouns(&self, text: &str) -> String {
        let lower = text.to_lowercase();
        let has_pronoun = lower.split_whitespace().any(|w| {
            let w = w.trim_matches(|c: char| !c.is_alphanumeric());
            matches!(w, "it" | "that" | "them" | "those" | "this")
        });
        if !has_pronoun {
            return text.to_string();
        }
        // Already names its own subject; the pronoun is doing something else in the sentence.
        for named in ["light", "lamp", "fan", "strip", "music", "song", "battery"] {
            if lower.contains(named) {
                return text.to_string();
            }
        }
        let Some(subject) = self.last_subject.lock().await.clone() else {
            return text.to_string();
        };
        // One substitution, on whole words only, so "it" inside "with" survives.
        let out: Vec<String> = text
            .split_whitespace()
            .map(|w| {
                let bare = w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
                if matches!(bare.as_str(), "it" | "that" | "them" | "those" | "this") {
                    subject.clone()
                } else {
                    w.to_string()
                }
            })
            .collect();
        out.join(" ")
    }

    async fn decide_and_act(
        &self,
        text: &str,
        confidence: Option<f64>,
        transcribe_ms: u64,
    ) -> Result_ {
        use intent::Outcome;
        match intent::match_intent(text, confidence) {
            Outcome::Refused { heard, reason } => {
                // ── The natural-language tier ───────────────────────────────────────────────
                //
                // The anchor matcher has given up, which is exactly the point at which a slower and
                // cleverer reading is worth its cost — and no cost at all is paid by the phrasings
                // that matched. See `understand.rs`.
                if !heard.trim().is_empty() {
                    match self.understand.understand(&heard).await {
                        Ok(Some(u)) => {
                            // **A question must not be answered by doing something.** The anchor
                            // matcher already enforces this — when it decides a sentence is asking, it
                            // considers only `query.*` intents. The model is not bound by that, and it
                            // showed: "बत्ती जली है क्या" ("is the light on?") came back as
                            // `relay.main.on`, so a question about a mains relay tried to close it.
                            //
                            // Applied here rather than in the prompt because a prompt is a request and
                            // this is a rule. It also means the guarantee holds in every language the
                            // model understands, including ones no anchor list will ever cover.
                            if intent::is_asking(&heard) && !u.intent.starts_with("query.") {
                                tracing::warn!(
                                    intent = %u.intent, heard = ?heard,
                                    "the model answered a question with an action; refused"
                                );
                                let outcome = "that sounded like a question, and I only have an \
                                               answer for some of those — try asking about the \
                                               lights, the fan, the music or the battery"
                                    .to_string();
                                self.say(&outcome).await;
                                return Result_ {
                                    heard,
                                    transcribe_ms,
                                    intent: None,
                                    acted: false,
                                    outcome,
                                };
                            }
                            if let Some(m) = intent::synthesise(&u.intent, u.arg.as_deref()) {
                                tracing::info!(
                                    intent = %u.intent, ms = u.ms, heard = ?heard,
                                    "understood a natural sentence"
                                );
                                *self.last_engine.lock().await = "model".into();
                                let (acted, outcome) = self.execute(&m, &heard).await;
                                self.say(&outcome).await;
                                return Result_ {
                                    heard,
                                    transcribe_ms,
                                    intent: Some(u.intent),
                                    acted,
                                    outcome,
                                };
                            }
                            // An id the executor does not know. The grammar makes this very unlikely
                            // and this makes it harmless — reported, never run.
                            tracing::warn!(intent = %u.intent, "the model named an unknown intent");
                        }
                        Ok(None) => tracing::info!(%heard, "the model found no matching command"),
                        // "No model installed" is a normal state and belongs at debug; anything else
                        // is a fault in a path the user is actively relying on, and hiding it once
                        // already cost an evening of "it just says nothing".
                        Err(e) => {
                            if e.contains("not importable") || e.contains("no model at") {
                                tracing::debug!("natural-language understanding unavailable: {e}");
                            } else {
                                tracing::warn!("natural-language understanding failed: {e}");
                            }
                        }
                    }
                }
                tracing::info!(%heard, "voice command not acted on: {reason}");
                Result_ {
                    heard,
                    transcribe_ms,
                    intent: None,
                    acted: false,
                    outcome: reason,
                }
            }
            Outcome::Matched(m) => {
                let (acted, outcome) = self.execute(&m, text).await;
                if acted {
                    // The noun this command was about, so a later "it" has something to mean.
                    if let Some(subj) = intent::subject_of(m.name) {
                        *self.last_subject.lock().await = Some(subj.to_string());
                    }
                }
                if acted {
                    tracing::info!(intent = m.name, heard = ?text, "voice command applied");
                } else {
                    tracing::warn!(intent = m.name, "voice command failed: {outcome}");
                }
                self.say(&outcome).await;
                Result_ {
                    heard: text.trim().to_string(),
                    transcribe_ms,
                    intent: Some(m.name.to_string()),
                    acted,
                    outcome,
                }
            }
        }
    }

    async fn execute(&self, m: &intent::Match, text: &str) -> (bool, String) {
        match m.name {
            "profile" => {
                let names: Vec<String> =
                    self.profiles.list().into_iter()
                        .filter_map(|p| p["name"].as_str().map(|s| s.to_string()))
                        .collect();
                let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
                match intent::pick_word(text, &refs) {
                    Some(name) => match self.profiles.apply(&name).await {
                        Ok(r) => (
                            r.failed == 0,
                            if r.failed == 0 {
                                format!("{name} profile applied")
                            } else {
                                format!("{name} profile: {} of {} steps failed", r.failed, r.steps.len())
                            },
                        ),
                        Err(e) => (false, e),
                    },
                    // Naming no profile is not a reason to pick one. Listing them is more useful
                    // than guessing, and cheap to say.
                    None => (false, format!("which profile? I know {}", names.join(", "))),
                }
            }
            "lights.off" => match self.light.clear(DEFAULT_PRIORITY).await {
                Ok(()) => (true, "lights released".into()),
                Err(e) => (false, e.to_string()),
            },
            "lights.colour" => {
                let opts: Vec<&str> = COLOURS.iter().map(|(n, _)| *n).collect();
                match intent::pick_word(text, &opts) {
                    Some(name) => {
                        let rgb = COLOURS.iter().find(|(n, _)| *n == name).map(|(_, c)| *c).unwrap();
                        match self.light.set_color(rgb, DEFAULT_PRIORITY, None).await {
                            Ok(()) => (true, format!("lights {name}")),
                            Err(e) => (false, e.to_string()),
                        }
                    }
                    None => (false, "which colour?".into()),
                }
            }
            "fan.speed" => {
                let Some(n) = m.number else { return (false, "no speed given".into()) };
                match self.esp.send(Command::FanSpeed { speed: n as u8 }).await {
                    Ok(()) => (true, format!("fan speed {n}")),
                    Err(e) => (false, e),
                }
            }
            "dimmer.mode" => {
                let Some(n) = m.number else { return (false, "no mode given".into()) };
                match self.esp.send(Command::DimMode { mode: n as u8 }).await {
                    Ok(()) => (true, format!("dimmer mode {n}")),
                    Err(e) => (false, e),
                }
            }
            // Absolute, never `ToggleRelay`. A voice command is issued blind — the speaker cannot see
            // the relay's state, and the ESP reports none — so "night light on" said twice must leave
            // it on. The 1.5 s inrush stagger is enforced inside `Esp::send`, so nothing here needs to
            // add a second one.
            // When the phrase did not name a light, the reply says which one was chosen. Asked for as
            // *"pick a sensible default and say which it chose"* — the saying is the half that makes
            // guessing acceptable, because the correction is then one sentence away.
            "relay.night.on" => self.relay(2, true, "Night light on.", text, "night").await,
            "relay.night.off" => self.relay(2, false, "Night light off.", text, "night").await,
            "relay.main.on" => self.relay(1, true, "Main light on.", text, "main").await,
            "relay.main.off" => self.relay(1, false, "Main light off.", text, "main").await,
            // ── Questions ───────────────────────────────────────────────────────
            //
            // Each answers from what the daemon actually knows and says so in a sentence, because the
            // answer is going to be **spoken**. "relays: {1: true, 2: false}" is a fine thing to print
            // and a terrible thing to hear.
            "query.light" => (true, self.answer_lights().await),
            "query.fan" => (true, self.answer_fan().await),
            "query.media" => (true, self.answer_media().await),
            "query.strip" => (true, self.answer_strip().await),
            // `date` rather than a date-time crate: this is the only place in the daemon that needs
            // a wall-clock string, and a dependency has to earn its place (§1.2a).
            "query.time" => (true, self.answer_time().await),
            "media.pause" => self.media_cmd("pause", "paused").await,
            "media.play" => self.media_cmd("play", "playing").await,
            "media.next" => self.media_cmd("next", "next track").await,
            "query.battery" => {
                match self.phone_battery().await {
                    Some((pct, charging)) => (
                        true,
                        format!("phone battery {pct} percent{}", if charging { ", charging" } else { "" }),
                    ),
                    None => (false, "the phone has not reported its battery yet".into()),
                }
            }
            "lock" => match self.lock_session().await {
                Ok(()) => (true, "locking".into()),
                Err(e) => (false, e),
            },
            other => (false, format!("no handler for {other}")),
        }
    }

    async fn answer_time(&self) -> String {
        match tokio::process::Command::new("date").arg("+%-I:%M %p").output().await {
            Ok(o) if o.status.success() => {
                format!("It's {}.", String::from_utf8_lossy(&o.stdout).trim())
            }
            _ => "I couldn't read the clock.".into(),
        }
    }

    /// Which lights are on, in words.
    ///
    /// The ESP reports **measured** relay state now — it did not always, and a stale comment elsewhere
    /// still says otherwise — so this is an observation rather than a recollection of what was last
    /// commanded. That distinction is the whole reason the question is worth asking: somebody may have
    /// used the wall switch.
    async fn answer_lights(&self) -> String {
        let Some(st) = self.esp.state().await else {
            return "I can't reach the room controller, so I don't know.".into();
        };
        let on = |n: u8| st.relays.get(&n).copied().unwrap_or(false);
        match (on(1), on(2)) {
            (true, true) => "Both the main light and the night light are on.".into(),
            (true, false) => "The main light is on, the night light is off.".into(),
            (false, true) => "The night light is on, the main light is off.".into(),
            (false, false) => "Both lights are off.".into(),
        }
    }

    async fn answer_fan(&self) -> String {
        match self.esp.state().await {
            None => "I can't reach the room controller, so I don't know.".into(),
            Some(st) => match st.fan_speed {
                None => "The room controller didn't say what the fan is doing.".into(),
                Some(0) => "The fan is off.".into(),
                Some(n) => format!("The fan is on speed {n}."),
            },
        }
    }

    async fn answer_media(&self) -> String {
        let players = self.media.list();
        // The playing one, not merely the first: a paused Spotify is not what "what's playing" means.
        match players.iter().find(|p| p.playing) {
            None => "Nothing is playing.".into(),
            Some(p) => {
                let title = p.title.clone().unwrap_or_default();
                let artist = p.artist.clone().unwrap_or_default();
                if title.is_empty() {
                    "Something is playing, but it isn't saying what.".into()
                } else if artist.is_empty() {
                    format!("{title}.")
                } else {
                    format!("{title}, by {artist}.")
                }
            }
        }
    }

    async fn answer_strip(&self) -> String {
        // `source_report` is the one place that knows what is *actually* driving the strip, as opposed
        // to what was last asked for — the same authority `/light/sources` uses.
        let report = crate::plugin::lights::LightsPlugin::source_report(
            self.light.wled(),
            &Some(self.light.clone()),
            &None,
        )
        .await;
        let src = report
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        match src {
            "off" => "The strip is off.".into(),
            "static" => "The strip is on a fixed colour.".into(),
            "screen" => "The strip is following the screen.".into(),
            "music-perimeter" => "The strip is following the music.".into(),
            "music-edge" => "The strip is on the edge meters.".into(),
            "music-spectrum" => "The strip is following the music by frequency.".into(),
            other => format!("The strip is on {other}."),
        }
    }

    /// One mains relay, set absolutely.
    ///
    /// `which` is the word that would have named this light. If the user did not say it, the light was
    /// chosen by the tie preference, and the reply says so — otherwise "turn on the light" silently
    /// picks one of two and the user has no idea a choice was made.
    async fn relay(
        &self,
        relay: u8,
        on: bool,
        said: &str,
        heard: &str,
        which: &str,
    ) -> (bool, String) {
        match self.esp.send(Command::SetRelay { relay, on }).await {
            Ok(()) => {
                let named = heard.to_lowercase().contains(which);
                let other = if which == "main" { "night" } else { "main" };
                (
                    true,
                    if named {
                        said.to_string()
                    } else {
                        format!("{said} Say {other} light if you meant the other one.")
                    },
                )
            }
            Err(e) => (false, e),
        }
    }

    async fn media_cmd(&self, action: &str, ok_msg: &str) -> (bool, String) {
        match self.media.command(None, action, None).await {
            Ok(()) => (true, ok_msg.to_string()),
            Err(e) => (false, e),
        }
    }

    async fn phone_battery(&self) -> Option<(i64, bool)> {
        let p = zbus::Proxy::new(
            &self.conn,
            "dev.orbit.Daemon",
            "/dev/orbit/Daemon",
            "dev.orbit.Daemon1",
        )
        .await
        .ok()?;
        let json: String = p.call("PluginSnapshot", &()).await.ok()?;
        let v: serde_json::Value = serde_json::from_str(&json).ok()?;
        let b = &v["battery-phone"];
        Some((b["capacity_pct"].as_i64()?, b["charging"].as_bool().unwrap_or(false)))
    }

    async fn lock_session(&self) -> Result<(), String> {
        let p = zbus::Proxy::new(
            &self.conn,
            "org.gnome.ScreenSaver",
            "/org/gnome/ScreenSaver",
            "org.gnome.ScreenSaver",
        )
        .await
        .map_err(|e| format!("cannot reach the screensaver: {e}"))?;
        p.call::<_, _, ()>("Lock", &()).await.map_err(|e| e.to_string())
    }

    pub async fn status(&self) -> serde_json::Value {
        serde_json::json!({
            "speech_recognition": match self.transcriber.unavailable_reason().await {
                None => serde_json::json!("available"),
                Some(why) => serde_json::json!(why),
            },
            "speak_replies": self.speak.load(std::sync::atomic::Ordering::Relaxed),
            "commands": intent::INTENTS.iter().map(|i| serde_json::json!({
                "name": i.name,
                "does": i.description,
                "risk": format!("{:?}", i.risk).to_lowercase(),
            })).collect::<Vec<_>>(),
            "note": "measured on this laptop: model loads once in ~2s, then 1.5-2.1s per command \
                     with base int8. There is no LLM in the loop deliberately — it would add \
                     15-25s. Commands that drive hardware must match completely; software ones may \
                     act on a partial match, and a tie always refuses.",
        })
    }
}
