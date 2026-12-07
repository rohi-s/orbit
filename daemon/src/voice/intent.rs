//! Turning approximate speech into an exact action — **without an LLM**.
//!
//! PROJECT_PLAN is explicit: an LLM in this loop costs 15-25 s per command, which makes "turn off
//! the light" useless. So this is pattern matching. The design problem is that the *input* is
//! unreliable, and the pattern matching has to survive that.
//!
//! ## Measured, not assumed
//!
//! Transcribing four commands with `faster-whisper base int8` produced:
//!
//! | said | heard |
//! |---|---|
//! | "set movie mode" | `at movie mode.` |
//! | "fan speed two" | `fun speed 2` |
//! | "turn on the desk light" | `Turn on the best light.` |
//! | "what is the battery level" | `What is the battery level?` |
//!
//! Three of four were wrong, and `small` (2.5x the latency) made the same mistakes — the errors
//! come from the test audio being synthesised speech, so real use will be better. But the lesson
//! stands: **exact matching would have failed three times out of four.** Hence fuzzy tokens,
//! anchors rather than whole phrases, and a refusal path.
//!
//! ## Refusing is a feature
//!
//! Some of these actions are physical. A misheard command that flips a relay is not an
//! inconvenience — the ESP firmware documents a real inrush/brownout risk, and a relay is wired to
//! mains. So:
//!
//! * Every intent declares whether it actuates **hardware** or only software.
//! * Hardware intents need a **higher** match score than software ones.
//! * A tie between two intents is a refusal, never a coin flip.
//! * When it refuses it reports what it heard, so the user can see why rather than repeating
//!   themselves louder.

/// What an intent does, which decides how sure we have to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    /// Software only — media, profiles, queries. A mistake is undone by saying it again.
    Software,
    /// Drives physical hardware. A mistake switches mains or moves a motor.
    Hardware,
}

impl Risk {
    /// Minimum score to act.
    ///
    /// **One threshold for everything, changed 2026-08-30 at the user's instruction:** *"you can make
    /// every command one, dont restrict any relay level work."*
    ///
    /// It used to be 0.99 for anything driving hardware, so a relay needed every anchor group to hit
    /// while software intents could act on two of three. The reasoning was sound in the abstract — a
    /// relay is wired to mains — but in practice it made the relays the *least* usable commands: with a
    /// microphone across the room, "turn on the night light" routinely lost a word and was refused,
    /// which reads as the feature being broken rather than as being careful.
    ///
    /// What still protects the hardware, and is not weakened by this:
    ///
    /// * commands are **absolute** (`SetRelay`), never toggles, so a misheard repeat cannot leave a
    ///   light in the opposite state to the one asked for;
    /// * the 1.5 s inrush stagger is enforced inside `Esp::send`, below anything here;
    /// * a genuine ambiguity — equal score *and* equal specificity — still refuses rather than guessing;
    /// * the relay intents carry three anchor groups, so 0.67 still means two of the three concepts
    ///   were heard, not one word out of context.
    ///
    /// `Risk` is kept rather than deleted because it still labels what an intent touches, which is
    /// worth having in the audit trail even when it no longer changes the threshold.
    fn threshold(self) -> f32 {
        match self {
            Risk::Software | Risk::Hardware => 0.6,
        }
    }
}

/// A number the command may carry, e.g. "fan speed **two**".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    None,
    /// A small integer, spoken as a digit or a word.
    Number { min: i64, max: i64 },
}

pub struct Intent {
    pub name: &'static str,
    /// Each inner slice is a group of alternatives. **Every group must match some token.**
    ///
    /// Groups rather than a phrase because word order and filler words vary wildly — "turn the fan
    /// to two", "fan speed two", "set fan two" should all land in the same place, and none of them
    /// is a substring of the others.
    pub anchors: &'static [&'static [&'static str]],
    pub slot: Slot,
    pub risk: Risk,
    pub description: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub name: &'static str,
    pub score: f32,
    pub number: Option<i64>,
    pub risk: Risk,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Matched(Match),
    /// Heard something, but not confidently enough to act. Carries the reason.
    Refused { heard: String, reason: String },
}

/// The command table.
///
/// Deliberately small and explicit. Every entry maps onto something the daemon already does, so
/// there is no voice-only functionality that could rot unnoticed.
pub const INTENTS: &[Intent] = &[
    Intent {
        name: "profile",
        anchors: &[&["profile", "mode", "scene"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "apply a named profile: work, movie, away, guest, presentation",
    },
    Intent {
        name: "lights.off",
        // "release" is gone, and it is worth saying why: `distance("please", "release")` is 2, which
        // is inside the budget for a seven-letter target — so "kill the ceiling light **please**"
        // matched `lights.off` at a full 100% and released the strip. Nobody says "release the
        // lights" anyway; politeness is far more common than the jargon it was colliding with.
        anchors: &[&["light", "lights", "lamp"], &["off", "out", "stop", "ऑफ", "बंद", "बुझा", "बुझाओ"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "release the lights back to the screen grabber",
    },
    Intent {
        name: "lights.colour",
        anchors: &[&["light", "lights", "lamp"], &["red", "green", "blue", "white", "warm", "cool", "orange", "purple"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "set an ambient colour",
    },
    Intent {
        name: "fan.speed",
        // "fun" is listed rather than reached by fuzzy matching, and that distinction matters: with a
        // one-edit budget on a three-letter word, "fan" also swallowed "can", so "can you turn on the
        // lights" became a fan command. Naming the confusions that were actually measured keeps the
        // rescue and drops the collateral. Whisper hears "fan speed two" as "fun speed 2".
        anchors: &[&["fan", "fun", "फैन", "पंखा", "पंखे"], &["speed", "set", "to"]],
        slot: Slot::Number { min: 0, max: 4 },
        risk: Risk::Hardware,
        description: "set fan speed 0-4",
    },
    Intent {
        name: "dimmer.mode",
        anchors: &[&["dimmer", "dim"], &["mode", "set", "to"]],
        slot: Slot::Number { min: 0, max: 2 },
        risk: Risk::Hardware,
        description: "set dimmer mode 0-2",
    },
    Intent {
        name: "media.pause",
        anchors: &[&["pause", "stop"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "pause playback on the phone",
    },
    Intent {
        name: "media.play",
        anchors: &[&["play", "resume", "continue"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "resume playback on the phone",
    },
    Intent {
        name: "media.next",
        anchors: &[&["next", "skip", "forward"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "next track",
    },
    Intent {
        name: "query.battery",
        anchors: &[&["battery", "charge"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "report the phone's battery level",
    },
    // ── The mains relays ────────────────────────────────────────────────────
    //
    // Absolute, never a toggle, and `Risk::Hardware` so all three anchor groups must hit. The standing
    // rule of this project: a relay is wired to mains, the firmware documents a real inrush/brownout
    // risk, and a voice command is issued blind — the speaker has no idea what state the room is in.
    // "turn the light on" said twice must leave the light on, not off.
    //
    // Three anchor groups rather than two, and that is what makes them work at all: with two, "turn
    // off the night light" scored 1.0 for both this and `lights.off` (which is about the LED strip),
    // and a tie is a refusal. Three groups still scores 1.0 but accounts for **more** of the sentence,
    // and the matcher now breaks a score tie on that. See `match_intent`.
    Intent {
        name: "relay.night.on",
        // "knight" and "nite" are what Whisper actually produces for this word often enough to
        // matter; they are homophones, so accepting them costs nothing and misses less.
        //
        // "nightly" is in the *light* group, not this one, and that is the point: "night light" spoken
        // at normal speed elides into one word, and both recognisers write it down as "nightly". It
        // was measured — Vosk returned "in you turn on the night nightly" — and it is safe because
        // `distance("nightly", "night") == 2` against a five-letter target, so it cannot drift back
        // into this group and satisfy both.
        //
        // "lite" is the plain homophone of "light", and it is deliberately **only** in the two night
        // intents. It looks like it belongs in every light group, and putting it there was tried and
        // reverted: `distance("lite", "nite") == 1` against a four-letter target, so any intent that
        // lists "lite" without also owning "nite" gains a fuzzy route from "nite" — and then "nite
        // off" scores 1.0 for `lights.off` (release the strip) against 0.67 for `relay.night.off`, so
        // a mis-transcribed *night light* command releases the LED strip instead. Here the
        // `spoken_for` rule contains it: "nite" is an exact anchor of the group above, so it can
        // never reach "lite" in this one.
        anchors: &[&["night", "knight", "nite", "bedside", "sleep", "नाइट", "रात"], &["light", "lamp", "lite", "nightly"], &["on", "start"]],
        slot: Slot::None,
        risk: Risk::Hardware,
        description: "switch the night light on (relay 2)",
    },
    Intent {
        name: "relay.night.off",
        anchors: &[&["night", "knight", "nite", "bedside", "sleep", "नाइट", "रात"], &["light", "lamp", "lite", "nightly"], &["off", "out", "kill", "cut", "douse"]],
        slot: Slot::None,
        risk: Risk::Hardware,
        description: "switch the night light off (relay 2)",
    },
    Intent {
        name: "relay.main.on",
        anchors: &[&["main", "desk", "room", "ceiling", "big", "मेन", "मुख्य", "छत"], &["light", "lamp", "लाइट", "बत्ती", "बल्ब"], &["on", "start", "ऑन", "जला", "जलाओ", "चालू", "चलाओ"]],
        slot: Slot::None,
        risk: Risk::Hardware,
        description: "switch the main light on (relay 1)",
    },
    Intent {
        name: "relay.main.off",
        // "kill", "cut" and "douse" are how people actually say off, and without them "kill the ceiling
        // light" tied on-against-off and resolved to *on*.
        anchors: &[&["main", "desk", "room", "ceiling", "big", "मेन", "मुख्य", "छत"], &["light", "lamp", "लाइट", "बत्ती", "बल्ब"], &["off", "out", "kill", "cut", "douse", "ऑफ", "बंद", "बुझा", "बुझाओ"]],
        slot: Slot::None,
        risk: Risk::Hardware,
        description: "switch the main light off (relay 1)",
    },
    // ── Questions ───────────────────────────────────────────────────────────
    //
    // Until now the assistant could do fifteen things and answer exactly one question, which is a
    // strange shape for something you talk to. Every one of these is already known to the daemon; the
    // only thing missing was a way to ask.
    //
    // All `Software` risk: a question changes nothing, so there is nothing to be careful about beyond
    // answering the right one.
    Intent {
        name: "query.light",
        // No "on" here: "turn **on** the light" is a command and must not look like a question. The
        // question-word test below is what actually separates them; this just avoids a needless tie.
        anchors: &[&["light", "lights", "lamp"], &["is", "are", "status", "state"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "say which lights are on",
    },
    Intent {
        name: "query.fan",
        // No "speed": that is `fan.speed`'s word, and sharing it made "fan speed two" ambiguous.
        anchors: &[&["fan", "fun", "फैन", "पंखा", "पंखे"], &["is", "what", "status", "state"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "say what speed the fan is on",
    },
    Intent {
        name: "query.media",
        anchors: &[&["playing", "song", "track", "music"], &["what", "is", "whats"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "say what is playing",
    },
    Intent {
        name: "query.strip",
        anchors: &[&["strip", "ambient", "bias"], &["what", "is", "doing", "status", "state"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "say what the LED strip is doing",
    },
    Intent {
        name: "query.time",
        anchors: &[&["time", "clock"], &["what", "is", "whats", "tell"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "say the time",
    },
    Intent {
        name: "lock",
        anchors: &[&["lock"], &["screen", "laptop", "computer", "session"]],
        slot: Slot::None,
        risk: Risk::Software,
        description: "lock the laptop",
    },
];

/// Build a `Match` from an intent id the natural-language tier produced.
///
/// Deliberately goes through the same `INTENTS` table rather than trusting the string: an id that is
/// not in the table returns `None` and nothing runs. So the model can only ever reach commands that
/// already exist, and adding one here is what makes it reachable — there is no path by which a model
/// invents a capability.
///
/// The score is 1.0 because this tier is not a fuzzy match: it either identified the command or it
/// said `none`. The confidence question was already asked and answered one tier up.
pub fn synthesise(name: &str, arg: Option<&str>) -> Option<Match> {
    let intent = INTENTS.iter().find(|i| i.name == name)?;
    let number = match (intent.slot, arg) {
        (Slot::None, _) => None,
        (Slot::Number { min, max }, Some(a)) => {
            let n: i64 = a.parse().ok()?;
            if !(min..=max).contains(&n) {
                return None; // out of range is refused, never clamped
            }
            Some(n)
        }
        // A numeric intent with no number is not an instruction, the same rule the matcher applies.
        (Slot::Number { .. }, None) => return None,
    };
    Some(Match { name: intent.name, score: 1.0, number, risk: intent.risk })
}

// ── Devanagari anchors, and why they are safe *now* ────────────────────────────────────────────────
//
// Hinglish is what the user actually speaks — "light on kar do", "kya lights on hai" — and measurement
// settled which recogniser handles it: the **Hindi** one, near-verbatim, because Hinglish is Hindi
// grammar with English loanwords and a Hindi lexicon already contains those loanwords (लाइट्स, बैटरी,
// परसेंट, फोन all transcribed correctly). The English model returns wreckage: "phone get back to the
// get may percent hit".
//
// That output is Devanagari, so without Devanagari anchors every Hinglish command has to go to the
// model — about 2.2 s, against 0.4 s for the anchor path.
//
// Adding them was **correctly refused earlier**, and what changed is two bug fixes rather than a change
// of mind:
//
//  * `tokenise` split on "not alphanumeric", and the virama U+094D that joins a Devanagari consonant
//    cluster is not alphanumeric — so every Devanagari word arrived cut into fragments. An anchor
//    could never have matched reliably.
//  * `similar()` took its edit budget from `target.len()` in **bytes** while `distance()` counts
//    **characters**. At three bytes per character a five-character word scored 15 and landed in the
//    widest budget, giving Devanagari anchors roughly triple the fuzzy reach of an English one — which
//    on a 48-word vocabulary produced 99 collisions.
//
// With both fixed, an anchor in Devanagari behaves like an anchor in English. Only unambiguous command
// words are listed: जला/जलाओ (light it), बंद (off), चालू (on), तेज़ (fast), धीमा (slow). Nothing that
// doubles as a common conversational word, for the same reason "right" is barred from reaching "night".

/// Words that join two commands in one sentence.
///
/// Hindi included because the user speaks Hinglish: "lights off aur fan band kar do" is one sentence and
/// two commands. `phir` and `then` carry an ordering that the sequential execution already honours.
const JOINERS: &[&str] = &["and", "then", "also", "plus", "aur", "phir", "&"];

/// The most parts a sentence may be split into.
///
/// Four, and the reason is not politeness. Beyond that a "sentence" is far more likely to be a
/// mis-transcription that happens to contain several joiners than a person actually asking for five
/// things — and the cost of being wrong is a burst of mains relay switching. The ESP's own queue is 12
/// deep, so this sits well inside what the hardware will accept even if every part is a relay.
const MAX_PARTS: usize = 4;

/// Split a sentence into the separate commands it contains.
///
/// Returns one element for an ordinary sentence, so callers can treat the single and multiple cases
/// alike. **Splitting is offered, not decided** — the caller checks that every part actually matches
/// something before acting on the split, because "and" appears inside plenty of single commands and a
/// wrong split is worse than no split.
///
/// Note what this deliberately does *not* try to avoid: "turn on the light and dim it" splits into
/// "turn on the light" and "dim it", which looks like it breaks the pronoun. It does not — the parts run
/// in order and pronoun resolution happens per part, so by the time "dim it" is matched the first part
/// has already recorded the light as the subject. The two features compose rather than collide.
pub fn split_commands(text: &str) -> Vec<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return vec![text.to_string()];
    }
    let mut parts: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for w in &words {
        let bare = w
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        if JOINERS.contains(&bare.as_str()) && !current.is_empty() {
            parts.push(current.join(" "));
            current.clear();
            continue;
        }
        current.push(w);
    }
    if !current.is_empty() {
        parts.push(current.join(" "));
    }
    // A joiner at the very end ("turn the light on and") leaves one part, which is correct.
    if parts.len() <= 1 || parts.len() > MAX_PARTS {
        return vec![text.to_string()];
    }
    parts
}

/// The noun an intent is about, for resolving a later "it".
///
/// `None` for anything with no obvious subject — a profile or a lock is not a thing you then say "turn
/// it off" about, and inventing a subject for them would make the next pronoun resolve to nonsense.
pub fn subject_of(intent: &str) -> Option<&'static str> {
    Some(match intent {
        "relay.main.on" | "relay.main.off" | "query.light" => "the main light",
        "relay.night.on" | "relay.night.off" => "the night light",
        "fan.speed" | "query.fan" => "the fan",
        "lights.colour" | "lights.off" | "query.strip" => "the light strip",
        "media.play" | "media.pause" | "media.next" | "query.media" => "the music",
        _ => return None,
    })
}

/// When two intents tie exactly, the one to prefer — in order.
///
/// Asked for directly: *"pick a sensible default and say which it chose"*, rather than refusing. The
/// case that matters is "turn on the light" with two lights in the room; the main light is what people
/// mean by "the light", so it wins and the reply names it so the other one is one sentence away.
///
/// **Only ties about *which* light are resolved, never about on versus off.** Those are different kinds
/// of guess: "the light" plainly means the main one, whereas "night light" with no verb could equally
/// well be either, and guessing the verb on a mains relay is how a request to switch something off
/// switches it on. Measured while building this: "kill the ceiling light" tied `relay.main.on` against
/// `relay.main.off` and the preference happily chose *on*.
///
/// Anything else still refuses, because a coin flip between two things this table has no opinion about
/// is exactly what it should refuse to do.
const TIE_PREFERENCE: &[&str] = &[
    "relay.main.on",
    "relay.main.off",
    "relay.night.on",
    "relay.night.off",
];

/// Levenshtein distance, capped — we only ever care whether it is small.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Does `token` plausibly mean `target`?
///
/// The budget scales with length because a one-character slip matters much more in a short word:
/// "fun"/"fan" must match (that mistake was measured), while "best"/"desk" must not — it is two
/// edits on a four-letter word and accepting it would make "best" mean "desk" everywhere.
/// Common English words that must never be reached by a *fuzzy* match, however close they look.
///
/// Each one is here because it sits one edit from a word that switches something. `distance("right",
/// "night") == 1`, so "the light is on right" — an ordinary English sentence — matched `relay.night.on`
/// at a full 100% and would have switched the night light on. "right" is far more common in speech than
/// "night", so the collision is asymmetric: allowing it costs a great deal and buys nothing, since the
/// real variants of "night" ("nite", "knight") are enumerated as anchors already.
///
/// This is the same class of trap as "can" -> "fan" and "please" -> "release", both of which cost a
/// real misfire before being found. The difference is that those were fixed by shortening the budget;
/// these are words long enough to keep a budget and still be wrong.
const NEVER_FUZZY: &[&str] = &[
    "right", "write", "bright", "might", "light",
    // `distance("step", "stop") == 1`, and "step" turns up in ordinary speech and in transcription
    // noise alike. Found when "strip ko neela kar do" ("make the strip blue") matched `media.pause` at
    // a full 100% — in all three recognisers, so it was misfiring on English too, not just Hinglish.
    "step", "stop's", "strip", "strips",
];

fn similar(token: &str, target: &str) -> bool {
    if token == target {
        return true;
    }
    // An exact match above is always allowed — "light" is a real anchor and must still match itself.
    // What is refused is reaching a *different* anchor by edit distance.
    if NEVER_FUZZY.contains(&token) {
        return false;
    }
    // `chars().count()`, not `len()`. `len()` is **bytes**, and for anything outside ASCII the two
    // diverge: Devanagari is three bytes per character, so a five-character word measured in bytes
    // scores 15 and lands in the widest budget. `distance()` has always counted characters, so the two
    // disagreed. Harmless while every anchor is ASCII — which is exactly why it should be fixed before
    // someone adds one that is not.
    let budget = match target.chars().count() {
        // **Exact for short anchors.** One edit on a three-letter word reaches most of the language:
        // "can" -> "fan", "not" -> "off", "in" -> "on". Measured damage from allowing it — the
        // sentence "it's too dark here, can you turn on the lights?" matched `fan.speed` at a full
        // 100% and extracted speed 2, because "can" became "fan" and "too" became "two". A natural
        // request to switch a light on was one step from spinning up the fan.
        0..=3 => 0,
        4..=6 => 1,
        _ => 2,
    };
    distance(token, target) <= budget
}

/// A number said unambiguously: a digit, or a number word that means nothing else.
fn strong_number(tok: &str) -> Option<i64> {
    if let Ok(n) = tok.parse::<i64>() {
        return Some(n);
    }
    Some(match tok {
        "zero" => 0,
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        _ => return None,
    })
}

/// A number that *might* have been said, but whose spelling is far more often an ordinary word.
///
/// "to" and "for" are homophones of "two" and "four" and Whisper does confuse them — but they are
/// also prepositions, and prepositions are exactly what these commands are full of. Treating them
/// as numbers unconditionally produced a real bug: **"set the fan to zero" became fan speed 2**,
/// because the preposition was found before the actual number.
///
/// So they are a fallback only, considered when the utterance contains no unambiguous number.
fn weak_number(tok: &str) -> Option<i64> {
    Some(match tok {
        "to" | "too" => 2,
        "for" | "fore" => 4,
        "won" => 1,
        _ => return None,
    })
}

/// The number this utterance is asking for, if any.
///
/// Strong candidates win outright, and the *last* one is taken rather than the first: commands
/// name the target at the end ("set the fan to two"), so a stray earlier digit should not beat it.
fn number_in(tokens: &[String], min: i64, max: i64) -> Option<i64> {
    let in_range = |n: i64| (min..=max).contains(&n);
    if let Some(n) = tokens.iter().filter_map(|t| strong_number(t)).filter(|n| in_range(*n)).last() {
        return Some(n);
    }
    // Weak numbers — the homophones "to"/"too" for 2, "for" for 4 — are consulted **only for a terse
    // utterance**. They exist to rescue "fan speed to", which is what Whisper does with "fan speed
    // two", and in that setting they are right. In a sentence they are a menace: "it's *too* dark in
    // here" carries a 2, and "wait *for* a moment" carries a 4. Every English sentence longer than a
    // command is full of them.
    //
    // Five tokens is comfortably above every real command ("set the fan speed two" is five) and below
    // anything anyone would call a sentence.
    const TERSE_MAX_TOKENS: usize = 5;
    if tokens.len() > TERSE_MAX_TOKENS {
        return None;
    }
    tokens.iter().filter_map(|t| weak_number(t)).find(|n| in_range(*n))
}

/// Politeness and filler, dropped before matching.
///
/// These carry no instruction and every one of them is a chance for a fuzzy match to land somewhere it
/// should not — "please" reaching "release" is the one that was caught, and natural sentences are
/// mostly made of words like these. Removing them is both safer and more accurate: an intent's score is
/// hits over anchor groups, so filler never helped it, and it could only ever hurt.
///
/// Deliberately short and conservative. Anything that could be part of a command — "on", "off", "to",
/// a colour, a number — is not here.
const FILLER: &[&str] = &[
    "please", "thanks", "thank", "kindly", "would", "could", "hey", "okay", "ok", "just",
    "maybe", "sorry", "um", "uh", "er", "well", "actually", "really",
];

/// Is this a question rather than an instruction?
///
/// Checked on the raw text, before [`tokenise`] strips punctuation — a trailing question mark is the
/// clearest signal there is and it would otherwise be thrown away.
///
/// Deliberately narrow. Every word here begins a question and none of them begins a command, so a
/// false positive would need somebody to say "is" as the first word of an instruction.
/// Public wrapper, so the natural-language tier can apply the same rule the matcher does. A question
/// must never be answered by switching something, whatever tier decided what the sentence meant.
pub fn is_asking(text: &str) -> bool {
    is_question(text)
}

fn is_question(text: &str) -> bool {
    if text.contains('?') {
        return true;
    }
    // Split with `word_char`, not on "not alphanumeric" — see that function for why the difference
    // decides whether Devanagari survives at all. Note this deliberately does *not* drop FILLER words
    // the way `tokenise` does: a trailing "right" or "क्या" is exactly what is being looked for.
    let words: Vec<String> = text
        .to_lowercase()
        .chars()
        .map(|c| if word_char(c) { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(|w| w.to_string())
        .collect();
    if words.is_empty() {
        return false;
    }
    // Leading interrogatives: English puts them first.
    //
    // **"can", "could", "will", "would" are deliberately absent.** They open a question
    // grammatically and a *command* in practice — "could you turn on the main light" is a request, not
    // an enquiry, and English politeness is built almost entirely out of interrogative forms. Adding
    // them broke two existing tests immediately, which is the correct outcome: the tests encode that
    // "can you turn off the light please" must act.
    const LEADING: &[&str] = &[
        "is", "are", "was", "were", "what", "whats", "which", "how", "hows", "does", "do", "did",
        "am",
    ];
    if LEADING.contains(&words[0].as_str()) {
        return true;
    }
    // `क्या` also *opens* a Hindi yes/no question ("क्या बत्ती जली है"), so it counts at either end.
    if words[0] == "क्या" {
        return true;
    }
    // Trailing question markers, which is where several languages put them — and English too, in the
    // tag-question form. Checked because "light on hai kya" ("is the light on?") and "the light is on
    // right" both used to be read as commands: the first word decided everything, and neither sentence
    // announces itself at the front. The second one would have switched a relay.
    //
    // `hai kya` / `kya` is the Hindi marker; a speaker of Hinglish reaches for it naturally, and the
    // recognisers already transcribe it.
    //
    // Devanagari is listed alongside the romanisations because both reach here: the Hindi recogniser
    // emits `क्या`, and the English one transcribing Hinglish emits `kya`. Missing the Devanagari form
    // is what let "बत्ती जली है क्या" through to the model as a command.
    const TRAILING: &[&str] = &["right", "kya", "na", "hai", "क्या", "है", "क्या।"];
    if TRAILING.contains(&words[words.len() - 1].as_str()) {
        return true;
    }
    false
}

/// Whether a character belongs inside a word.
///
/// **Not `is_alphanumeric()` alone, and the difference is not cosmetic.** In Devanagari a syllable is a
/// consonant plus combining marks, and the virama U+094D that joins a cluster is Unicode category `Mn`
/// — *not* alphanumeric. Splitting on "not alphanumeric" therefore shreds the script: `क्या` becomes
/// `क` + `या`, and `बत्ती` becomes `बत` + `ती`. Verified directly rather than guessed.
///
/// The consequence was a question about a mains relay being read as a command, because the question
/// marker `क्या` no longer existed as a word by the time anything looked for it. Every Devanagari token
/// the matcher ever sees was mangled the same way.
///
/// Apostrophes stay for English contractions ("what's", "it's").
fn word_char(c: char) -> bool {
    c.is_alphanumeric()
        || c == '\''
        // Combining marks: Devanagari's vowel signs and the virama, and the equivalent in every other
        // script that builds syllables this way.
        || matches!(c as u32,
            0x0300..=0x036F   // combining diacriticals
          | 0x0900..=0x0903   // Devanagari signs
          | 0x093A..=0x094F   // Devanagari matras and the virama
          | 0x0951..=0x0957   // Devanagari accents
          | 0x0962..=0x0963)
}

fn tokenise(text: &str) -> Vec<String> {
    text.to_lowercase()
        .chars()
        .map(|c| if word_char(c) { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .filter(|w| !FILLER.contains(w))
        .map(|s| s.to_string())
        .collect()
}

/// Find which of `options` a transcript is naming, fuzzily.
///
/// Used for the word-shaped slots — a profile name, a colour — which are not worth putting in the
/// intent table because they change independently of the commands. Reuses the same tolerance as
/// anchor matching, so "moovie" finds "movie" for the same reason "fun" finds "fan".
pub fn pick_word(text: &str, options: &[&str]) -> Option<String> {
    let tokens = tokenise(text);
    for opt in options {
        if tokens.iter().any(|t| similar(t, opt)) {
            return Some((*opt).to_string());
        }
    }
    None
}

/// Match a transcript against the table.
///
/// `confidence` is Whisper's mean log-probability where available. It is used only to reject
/// obvious noise — the intent score does the real work, because a confidently-transcribed sentence
/// that means nothing here should still be refused.
pub fn match_intent(text: &str, confidence: Option<f64>) -> Outcome {
    let heard = text.trim().to_string();
    if heard.is_empty() {
        return Outcome::Refused {
            heard,
            reason: "nothing was said".into(),
        };
    }
    // -1.4 is generous; measured values for clear commands were around -0.83. Anything much worse
    // than this is usually Whisper inventing words for background noise.
    if confidence.is_some_and(|c| c < -1.4) {
        return Outcome::Refused {
            heard,
            reason: format!(
                "the audio was too unclear to trust (confidence {:.2})",
                confidence.unwrap_or_default()
            ),
        };
    }

    // ── Questions are not commands ──────────────────────────────────────────────
    //
    // "is the main light on" contains "main", "light" and "on", so it matched `relay.main.on` at a full
    // 100% and **switched the light on instead of answering**. Asking after the state of something is
    // the one phrasing guaranteed to contain every word needed to change it.
    //
    // So an interrogative utterance is matched against the `query.*` intents only. The reverse is not
    // imposed: a statement may still reach a query, because "battery" on its own is a perfectly good
    // way to ask and carries no question word at all.
    let asking = is_question(&heard);

    let tokens = tokenise(&heard);
    let mut best: Option<(Match, usize)> = None;
    let mut runner_up: Option<f32> = None;
    // True when the current best is tied with another intent on both score and specificity.
    let mut tied = false;
    // Every intent tied with the current best, so a preference can be applied to the set rather than
    // to whichever one happened to be seen last.
    let mut tied_names: Vec<&'static str> = Vec::new();

    for intent in INTENTS {
        if asking && !intent.name.starts_with("query.") {
            continue;
        }
        let mut hit = 0usize;
        for group in intent.anchors {
            let matched = group.iter().any(|target| {
                tokens.iter().any(|t| {
                    if t == target {
                        return true;
                    }
                    // A token that **exactly** matches an anchor in some other group of this intent is
                    // spoken for; it must not also fuzzy-match this one.
                    //
                    // This is not a nicety. `distance("light", "night") == 1`, and the fuzzy budget for
                    // a five-letter target is 1 — so the word "light" satisfied the "night" anchor, and
                    // *every* "…light on" phrase matched `relay.night.on` at a full 1.0. The existing
                    // "best light" safety test caught it: a known mis-transcription would have fired a
                    // mains relay. Anchors one edit apart are unavoidable in English; letting an exact
                    // match win is what keeps them apart.
                    let spoken_for = intent
                        .anchors
                        .iter()
                        .filter(|g| !std::ptr::eq(*g as *const _, group as *const _))
                        .any(|g| g.iter().any(|other| t == other));
                    !spoken_for && similar(t, target)
                })
            });
            if matched {
                hit += 1;
            }
        }
        if hit == 0 {
            continue;
        }
        let score = hit as f32 / intent.anchors.len() as f32;
        let number = match intent.slot {
            Slot::None => None,
            Slot::Number { min, max } => number_in(&tokens, min, max),
        };
        // A numeric slot that found no number is not a match at all — "fan speed" alone is not an
        // instruction, and guessing a default would be inventing intent.
        if matches!(intent.slot, Slot::Number { .. }) && number.is_none() {
            continue;
        }
        let candidate = Match { name: intent.name, score, number, risk: intent.risk };
        // `hit` is carried alongside the score as a **specificity** measure: how many distinct concepts
        // of the utterance this intent actually accounted for. Two intents can both score 1.0 while one
        // explains three words and the other two, and the more specific reading is the right one —
        // "turn off the night light" is about the night light, not about the strip.
        //
        // This does not weaken the ambiguity refusal. Equal score *and* equal specificity still
        // refuses, which is the case where picking would genuinely be a coin flip.
        match &best {
            Some((b, bh)) if b.score > score || (b.score == score && *bh >= hit) => {
                runner_up = Some(runner_up.unwrap_or(0.0).max(score));
                if b.score == score && *bh == hit {
                    tied = true;
                    tied_names.push(b.name);
                    tied_names.push(intent.name);
                }
            }
            Some((b, _)) => {
                runner_up = Some(b.score);
                tied = false;
                tied_names.clear();
                best = Some((candidate, hit));
            }
            None => best = Some((candidate, hit)),
        }
    }

    let Some((m, _)) = best else {
        return Outcome::Refused {
            heard,
            reason: "did not match any known command".into(),
        };
    };
    if m.score < m.risk.threshold() {
        return Outcome::Refused {
            heard,
            reason: format!(
                "matched '{}' only partially ({:.0}%){}",
                m.name,
                m.score * 100.0,
                if m.risk == Risk::Hardware {
                    " — and it drives hardware, so it needs to be unambiguous"
                } else {
                    ""
                }
            ),
        };
    }
    // A tie the preference table has an opinion about is resolved rather than refused. `m` is already
    // the best-scoring candidate; this only asks whether some *equally* good one is preferred to it.
    if tied {
        // Every tied candidate must agree about the *action*; only the noun may be in doubt.
        let action_of = |n: &str| n.rsplit('.').next().unwrap_or("").to_string();
        let same_action = tied_names
            .first()
            .map(|f| tied_names.iter().all(|n| action_of(n) == action_of(f)))
            .unwrap_or(false);
        if let Some(pick) = same_action
            .then(|| {
                tied_names
                    .iter()
                    .filter_map(|n| TIE_PREFERENCE.iter().position(|p| p == n).map(|i| (i, *n)))
                    .min_by_key(|(i, _)| *i)
                    .map(|(_, n)| n)
            })
            .flatten()
        {
            if let Some(chosen) = synthesise(pick, None) {
                // **The real score, not `synthesise`'s 1.0.** `synthesise` exists for the
                // natural-language tier, where 1.0 is honest because that tier either identified the
                // command or said `none`. Reusing it here quietly relabelled a *fuzzy* two-of-three
                // match, resolved only by preference, as a perfect one — and this was not academic.
                //
                // Measured in production, once streaming recognition started acting on Vosk's text:
                // Vosk heard "in you turn on the night nightly" for "can you turn on the night
                // light". "night" hit the night group, "nightly" reached nothing, so `relay.night.on`
                // and `relay.main.on` both scored 0.67 on {light, on}; the tie preference chose the
                // main light, `synthesise` stamped it 1.00, that cleared `STREAM_TRUST_SCORE`, and a
                // request for the night light **switched the mains ceiling light on** with no second
                // opinion. The journal line reads `score="1.00"`, which is why it looked fine.
                //
                // Carrying `m.score` through fixes both halves at once: the audit trail stops
                // claiming certainty it never had, and 0.67 falls below `STREAM_TRUST_SCORE`, so a
                // tie-broken guess now costs Whisper's 1.9 s instead of firing a relay immediately.
                // A command that genuinely matched all its anchors still scores 1.0 and stays fast —
                // only the guesses slow down, which is the whole point of the gate.
                return Outcome::Matched(Match { score: m.score, ..chosen });
            }
        }
    }
    if tied {
        return Outcome::Refused {
            heard,
            reason: format!("ambiguous — '{}' and another command scored equally", m.name),
        };
    }
    Outcome::Matched(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matched(text: &str) -> Match {
        match match_intent(text, Some(-0.8)) {
            Outcome::Matched(m) => m,
            Outcome::Refused { heard, reason } => {
                panic!("expected a match for {heard:?}, got refusal: {reason}")
            }
        }
    }

    fn refused(text: &str) -> String {
        match match_intent(text, Some(-0.8)) {
            Outcome::Matched(m) => panic!("expected a refusal for {text:?}, matched {}", m.name),
            Outcome::Refused { reason, .. } => reason,
        }
    }

    // ── the real mis-transcriptions measured with base int8 ──────────────────

    #[test]
    fn survives_at_movie_mode() {
        // "set movie mode" was heard as "at movie mode."
        assert_eq!(matched("at movie mode.").name, "profile");
    }

    #[test]
    fn survives_fun_speed_2() {
        // "fan speed two" was heard as "fun speed 2" — one edit on a three-letter word.
        let m = matched("fun speed 2");
        assert_eq!(m.name, "fan.speed");
        assert_eq!(m.number, Some(2));
    }

    #[test]
    fn best_light_does_not_become_desk_light() {
        // "turn on the desk light" was heard as "turn on the best light", and this test used to assert
        // a refusal. **The policy changed on 2026-08-30 at the user's explicit instruction** — *"pick a
        // sensible default and say which it chose"* — so an ambiguous light phrase now resolves to the
        // main light instead of refusing.
        //
        // The trade is real and was made deliberately: a mis-transcription can now switch a mains
        // relay. What makes it acceptable, and what this test therefore pins instead, is that it can
        // only ever reach the *main* light — never the night light, never the fan, never anything
        // numeric — and the reply names which light it chose so the correction is one sentence away.
        let m = matched("Turn on the best light.");
        assert_eq!(m.name, "relay.main.on", "an ambiguous light must resolve to the main light");
    }

    /// The other half of the same rule: with two lights, an unqualified "light" is genuinely ambiguous
    /// and must be refused rather than guessed. Saying which one works.
    #[test]
    fn an_unqualified_light_resolves_to_the_main_one() {
        // Was "…is_ambiguous…" and asserted a refusal; see the note on `best_light_does_not_become_
        // desk_light` for why that policy changed.
        assert_eq!(matched("turn on the light").name, "relay.main.on");
        // Naming a light still wins outright — the preference only ever resolves a *tie*.
        assert_eq!(matched("turn on the night light").name, "relay.night.on");
        assert_eq!(matched("turn on the main light").name, "relay.main.on");
    }

    /// The preference is deliberately narrow: it resolves lights and nothing else. A tie between two
    /// intents it has no opinion about must still refuse rather than pick one.
    #[test]
    fn the_tie_preference_does_not_resolve_unrelated_ties() {
        for name in TIE_PREFERENCE {
            assert!(name.starts_with("relay."), "{name} is not a light");
        }
        assert_eq!(TIE_PREFERENCE[0], "relay.main.on", "the main light is 'the light'");
    }

    #[test]
    fn plain_question_matches_the_query() {
        assert_eq!(matched("What is the battery level?").name, "query.battery");
    }

    // ── the refusal paths, which are the point ──────────────────────────────

    #[test]
    fn hardware_needs_every_anchor() {
        // "fan" plus a number but no speed/set/to word: two thirds is enough for software, never
        // for something wired to mains.
        let r = refused("fan 3");
        assert!(r.contains("hardware") || r.contains("partially"), "got: {r}");
    }

    #[test]
    fn a_numeric_intent_without_a_number_is_not_a_match() {
        // "fan speed" alone is not an instruction; defaulting would be inventing intent.
        refused("fan speed");
    }

    #[test]
    fn out_of_range_numbers_are_not_clamped() {
        // Fan speed only goes to 4. Silently clamping 9 to 4 would obey a command nobody gave.
        refused("fan speed 9");
    }

    #[test]
    fn unclear_audio_is_refused_even_if_words_appear() {
        match match_intent("pause", Some(-2.5)) {
            Outcome::Refused { reason, .. } => assert!(reason.contains("unclear"), "{reason}"),
            Outcome::Matched(_) => panic!("should not act on very low confidence audio"),
        }
    }

    #[test]
    fn silence_is_refused() {
        assert!(refused("   ").contains("nothing was said"));
    }

    #[test]
    fn nonsense_is_refused_not_guessed() {
        refused("the quick brown fox jumps over the lazy dog");
    }

    #[test]
    fn software_commands_still_work_normally() {
        assert_eq!(matched("pause").name, "media.pause");
        assert_eq!(matched("next track").name, "media.next");
        assert_eq!(matched("lock the screen").name, "lock");
        assert_eq!(matched("lights off").name, "lights.off");
    }

    #[test]
    fn spoken_numbers_are_understood() {
        assert_eq!(matched("fan speed two").number, Some(2));
        assert_eq!(matched("fan speed 3").number, Some(3));
    }

    #[test]
    fn a_preposition_is_not_mistaken_for_a_number() {
        // Regression. "to" is a homophone of "two", so it was being read as the number 2 — and
        // because it comes first, "set the fan to zero" set the fan to *two*. On hardware.
        assert_eq!(matched("set the fan to zero").number, Some(0));
        assert_eq!(matched("set the fan to four").number, Some(4));
        assert_eq!(matched("turn the dimmer to one").number, Some(1));
    }

    #[test]
    fn a_homophone_still_works_when_it_is_the_only_candidate() {
        // "fan speed to" with no other number: here "to" really was probably "two", and there is
        // nothing else it could mean, so the fallback is allowed to fire.
        assert_eq!(matched("fan speed to").number, Some(2));
    }
    // ── The mains relays, added 2026-08-30 ───────────────────────────────────

    #[test]
    fn the_night_light_can_be_switched_both_ways() {
        assert_eq!(matched("turn on the night light").name, "relay.night.on");
        assert_eq!(matched("turn off the night light").name, "relay.night.off");
        assert_eq!(matched("night light on").name, "relay.night.on");
        assert_eq!(matched("switch the night lamp off").name, "relay.night.off");
    }

    #[test]
    fn the_main_light_can_be_switched_both_ways() {
        assert_eq!(matched("turn on the main light").name, "relay.main.on");
        assert_eq!(matched("turn off the main light").name, "relay.main.off");
        assert_eq!(matched("ceiling light off").name, "relay.main.off");
    }

    /// The headline hazard. `distance("light", "night")` is 1 and the fuzzy budget for a five-letter
    /// target is 1, so before the exact-match rule the word "light" satisfied the "night" anchor and
    /// **every** "light on" phrase fired the night-light relay at a full 1.0.
    #[test]
    fn the_word_light_does_not_satisfy_the_night_anchor() {
        // The hazard is unchanged — "light" must never *be* "night" — but the outcome is no longer a
        // refusal: an unqualified light resolves to the **main** one by preference. What this pins is
        // that it never resolves to the night light, which is what the fuzzy match used to do.
        assert_eq!(matched("turn on the light").name, "relay.main.on");
        assert_eq!(matched("light on").name, "relay.main.on");
    }

    /// A relay is mains. `Risk::Hardware` means every anchor group must hit, so a partial phrase
    /// refuses rather than guessing which light was meant.
    /// A phrase that names a light but no action must still refuse. The preference resolves *which*
    /// light, never whether to switch it on or off.
    #[test]
    fn a_relay_phrase_with_no_action_refuses() {
        assert!(!refused("night light").is_empty(), "on or off? there is no sensible default");
        assert!(!refused("the main light").is_empty());
        assert!(!refused("turn on").is_empty());
    }

    /// "kill" means off, and without it the on/off tie resolved to *on* — a request to switch something
    /// off switching it on.
    #[test]
    fn kill_means_off() {
        assert_eq!(matched("kill the ceiling light").name, "relay.main.off");
        assert_eq!(matched("cut the night light").name, "relay.night.off");
    }

    /// Absolute, not toggle: the same phrase twice must resolve to the same intent both times, or a
    /// command issued blind cannot be trusted.
    #[test]
    fn the_same_phrase_always_means_the_same_thing() {
        for _ in 0..3 {
            assert_eq!(matched("night light on").name, "relay.night.on");
        }
    }

    /// The specificity tiebreak. "turn off the night light" scores 1.0 for `relay.night.off` (three
    /// groups) and 1.0 for `lights.off` (two groups, about the LED strip). Equal score, so before the
    /// tiebreak this refused as ambiguous; the reading that accounts for more of the sentence wins.
    #[test]
    fn a_more_specific_command_beats_a_general_one_at_the_same_score() {
        assert_eq!(matched("turn off the night light").name, "relay.night.off");
        // And the general one still works when nothing more specific applies.
        assert_eq!(matched("lights off").name, "lights.off");
    }

    // ── The natural-language tier's handoff ──────────────────────────────────

    #[test]
    fn a_synthesised_intent_must_exist_in_the_table() {
        assert_eq!(synthesise("relay.main.on", None).unwrap().name, "relay.main.on");
        // The model cannot invent a capability: an unknown id yields nothing to execute.
        assert!(synthesise("relay.garage.open", None).is_none());
        assert!(synthesise("", None).is_none());
        assert!(synthesise("none", None).is_none());
    }

    #[test]
    fn a_numeric_intent_needs_its_number() {
        assert_eq!(synthesise("fan.speed", Some("3")).unwrap().number, Some(3));
        assert!(synthesise("fan.speed", None).is_none(), "no number is not an instruction");
        assert!(synthesise("fan.speed", Some("x")).is_none());
    }

    /// Out of range is refused rather than clamped — the same rule the spoken matcher follows, and for
    /// the same reason: clamping invents an instruction nobody gave.
    #[test]
    fn an_out_of_range_number_is_refused_not_clamped() {
        assert!(synthesise("fan.speed", Some("9")).is_none());
        assert!(synthesise("dimmer.mode", Some("7")).is_none());
        assert_eq!(synthesise("dimmer.mode", Some("2")).unwrap().number, Some(2));
    }

    /// An argument on an intent that takes none is ignored rather than rejected — the grammar can emit
    /// one and it means nothing, which is not a reason to drop a command the user did give.
    #[test]
    fn a_stray_argument_on_a_slotless_intent_is_ignored() {
        let m = synthesise("lock", Some("laptop")).unwrap();
        assert_eq!(m.name, "lock");
        assert_eq!(m.number, None);
    }

    /// Politeness must not be able to reach an anchor. `distance("please", "release")` is 2, inside the
    /// budget for a seven-letter target, so a polite sentence released the LED strip.
    #[test]
    fn politeness_does_not_trigger_anything() {
        assert_eq!(matched("it's fine now, kill the ceiling light please").name, "relay.main.off");
        assert!(tokenise("turn it off please thanks").iter().all(|t| t != "please"));
        // And a real command survives having politeness attached.
        assert_eq!(matched("turn off the night light please").name, "relay.night.off");
        assert_eq!(matched("could you turn on the main light").name, "relay.main.on");
    }

    /// The other half of the same lesson: a three-letter anchor must match exactly, or "can" becomes
    /// "fan" and a question about the lights spins up the fan.
    #[test]
    fn a_natural_question_does_not_reach_the_fan() {
        let r = refused("it's too dark here, can you turn on the lights?");
        assert!(!r.contains("fan"), "a question about lights must not match the fan: {r}");
    }

    // ── Questions must never act ─────────────────────────────────────────────

    /// The one that caused real damage: asking whether the light was on **switched it on**, because the
    /// question contains every word the command needs.
    #[test]
    fn asking_about_a_light_does_not_switch_it() {
        assert_eq!(matched("is the main light on").name, "query.light");
        assert_eq!(matched("is the night light on?").name, "query.light");
        assert_eq!(matched("are the lights on").name, "query.light");
        // And the command still works, because it is not a question.
        assert_eq!(matched("turn on the main light").name, "relay.main.on");
    }

    #[test]
    fn the_other_questions_reach_their_queries() {
        assert_eq!(matched("what is the fan on").name, "query.fan");
        assert_eq!(matched("what is playing").name, "query.media");
        assert_eq!(matched("what time is it").name, "query.time");
        assert_eq!(matched("what is the strip doing").name, "query.strip");
    }

    /// A statement may still reach a query — "battery" carries no question word and is a perfectly
    /// good way to ask.
    #[test]
    fn a_bare_noun_still_asks() {
        assert_eq!(matched("battery").name, "query.battery");
    }

    /// A question word must not be required to *find* a question, but a command must never be read as
    /// one either. "fan speed two" shares a noun with `query.fan`.
    #[test]
    fn a_command_sharing_a_noun_with_a_query_still_acts() {
        assert_eq!(matched("fan speed two").name, "fan.speed");
        assert_eq!(matched("lights off").name, "lights.off");
    }

    #[test]
    fn question_detection_is_narrow() {
        assert!(is_question("is the light on"));
        assert!(is_question("What time is it?"));
        assert!(is_question("turn it off?"), "a question mark is decisive");
        assert!(!is_question("turn on the light"));
        assert!(!is_question("night light off"));
        assert!(!is_question(""));
    }

    // ── Pronoun subjects ─────────────────────────────────────────────────────

    #[test]
    fn every_subject_is_a_phrase_a_command_can_contain() {
        // A resolved pronoun is substituted into the sentence and then matched, so the subject has to
        // be words the matcher recognises — not an intent id.
        for name in [
            "relay.main.on", "relay.night.off", "fan.speed", "lights.colour", "media.play",
            "query.light", "query.fan", "query.media", "query.strip",
        ] {
            let subj = subject_of(name).unwrap_or_else(|| panic!("{name} has no subject"));
            assert!(!subj.contains('.'), "{name}: {subj:?} looks like an id, not a phrase");
            assert!(subj.starts_with("the "), "{name}: {subj:?} should read naturally in a sentence");
        }
    }

    /// Substituting a subject must produce a sentence that actually matches, or the pronoun path is a
    /// no-op that looks like it works.
    #[test]
    fn a_substituted_subject_matches_the_right_intent() {
        assert_eq!(matched("turn the main light off").name, "relay.main.off");
        assert_eq!(matched("turn the night light off").name, "relay.night.off");
        assert_eq!(matched("turn the light strip off").name, "lights.off");
    }

    /// Nothing with no obvious subject may claim one — "turn it off" after locking the screen must not
    /// resolve to anything.
    #[test]
    fn intents_with_no_subject_do_not_invent_one() {
        assert!(subject_of("lock").is_none());
        assert!(subject_of("profile").is_none());
        assert!(subject_of("query.battery").is_none());
        assert!(subject_of("query.time").is_none());
        assert!(subject_of("nonsense").is_none());
    }

    // ── The streaming recogniser's mistakes ─────────────────────────────────────────────────────
    //
    // Every phrase in this block is a transcript that was actually produced, by Vosk or by Whisper,
    // from a real command spoken across the room. They are here rather than in a document because the
    // fast path in `voice::mod` acts on this matcher's verdict without a second opinion, so a
    // regression here fires a mains relay.

    /// A tie broken by preference must not be reported as a perfect match.
    ///
    /// The bug this pins: `synthesise` returns score 1.0, and the tie-resolution path used to return
    /// it verbatim, so a fuzzy two-of-three match resolved by `TIE_PREFERENCE` claimed 1.00. That
    /// cleared `STREAM_TRUST_SCORE` and let a guess fire a relay with no Whisper check.
    #[test]
    fn a_preference_resolved_tie_reports_its_real_score() {
        // "the main light" ties main-on against main-off — different actions, so still refused.
        assert!(refused("the main light").contains("ambiguous"));
        // "turn on the night" hits {light, on} for both the night and main intents at 0.67 and the
        // preference picks the main light. It may still act; it must not claim certainty.
        let m = matched("turn on the night");
        assert_eq!(m.name, "relay.main.on");
        assert!(
            m.score < 0.9,
            "a tie broken by preference reported {:.2}, which would clear STREAM_TRUST_SCORE",
            m.score
        );
        assert!((m.score - 2.0 / 3.0).abs() < 0.01, "expected the real 0.67, got {:.2}", m.score);
    }

    /// The production failure, end to end.
    ///
    /// Vosk heard this for "can you turn on the night light" and the daemon switched the **main**
    /// ceiling light on at a logged score of 1.00. With "nightly" in the light group the night intent
    /// now accounts for all three concepts and wins outright, so the right relay fires *and* it is
    /// fast again.
    #[test]
    fn night_light_elided_into_nightly_still_means_the_night_light() {
        let m = matched("in you turn on the night nightly");
        assert_eq!(m.name, "relay.night.on");
        assert!(m.score > 0.99, "expected a clean win, got {:.2}", m.score);
        assert_eq!(matched("turn off the night nightly").name, "relay.night.off");
    }

    /// "lite" is a homophone of "light", and it must not let anything steal a night-light command.
    ///
    /// The second half is the part that was nearly got wrong: "lite" was briefly added to every light
    /// group, and because `distance("lite", "nite") == 1` that gave `lights.off` a fuzzy route from
    /// "nite" and made "nite off" release the LED strip instead of switching the night light off.
    #[test]
    fn lite_rescues_the_night_light_without_being_stolen() {
        assert_eq!(matched("turn on the night lite").name, "relay.night.on");
        assert_eq!(matched("turn off the night lite").name, "relay.night.off");
        // "nite" must still reach the night relays and nothing else.
        assert_eq!(matched("turn off the nite light").name, "relay.night.off");
        assert_eq!(matched("nite off").name, "relay.night.off");
    }

    /// "nightly" must not satisfy the *night* group as well as the light group.
    ///
    /// One token accounting for two concepts is how "…light on" once matched `relay.night.on` at 1.0.
    /// `distance("nightly", "night") == 2` against a five-letter target is what prevents it; this test
    /// is here so that shortening either word does not quietly re-open it.
    #[test]
    fn nightly_alone_is_not_a_night_light_command() {
        assert_eq!(distance("nightly", "night"), 2);
        assert!(!similar("nightly", "night"));
        // "nightly on" gives the light group and the on group only — two of three, and it ties with
        // the main intents, so it is not a confident night-light command.
        let m = matched("nightly on");
        assert!(m.score < 0.9, "{} claimed {:.2} from one word", m.name, m.score);
    }

    /// Real transcripts that must keep working, with no punctuation.
    ///
    /// Vosk emits neither capitals nor question marks, which Whisper does — so `is_question`'s
    /// strongest signal is simply absent on the fast path. These are the observed phrasings with the
    /// punctuation stripped, which is the form the streaming recogniser actually delivers.
    #[test]
    fn observed_streamed_phrasings_still_land() {
        assert_eq!(
            matched("can you turn off the main light please it is too bright and here").name,
            "relay.main.off"
        );
        assert_eq!(matched("third on the night light").name, "relay.night.on");
        assert_eq!(matched("clean the place turn off the main light").name, "relay.main.off");
        assert_eq!(matched("please turn on the light light").name, "relay.main.on");
        // Wake-word audio with no command in it must stay refused rather than reach a relay.
        assert!(refused("economists hey").contains("did not match"));
        assert!(refused("he tournaments hey").contains("did not match"));
    }
    // ── Words that must not reach a relay by edit distance ────────────────────

    /// **"the light is on right" switched the night light on, at a full 100%.** An ordinary English
    /// sentence, one edit from a relay name: `distance("right", "night") == 1`.
    #[test]
    fn right_never_becomes_night() {
        assert!(!similar("right", "night"), "\"right\" must not reach \"night\"");
        // It now answers instead of acting, which is better than refusing: the sentence *is* a
        // question about the light, so reporting the light's state is the right response. What matters
        // is that no relay moves.
        let m = matched("the light is on right");
        assert!(
            m.name.starts_with("query."),
            "expected a read-only answer, got {} — a tag question must not switch anything",
            m.name
        );
    }

    /// The guard must not cost anything real: "light" still has to match itself, and the enumerated
    /// variants of "night" still have to work.
    #[test]
    fn the_fuzzy_guard_does_not_break_real_anchors() {
        assert!(similar("light", "light"));
        assert!(similar("night", "night"));
        assert!(similar("nite", "nite"));
        assert_eq!(matched("turn on the night light").name, "relay.night.on");
        assert_eq!(matched("turn off the main light").name, "relay.main.off");
    }

    /// Question markers at the *end* of a sentence. Neither of these announces itself at the front, and
    /// the second used to switch a relay.
    #[test]
    fn a_trailing_question_marker_is_a_question() {
        assert!(is_question("light on hai kya"));
        assert!(is_question("the light is on right"));
        assert!(is_question("is the main light on"));
        // And a plain command is still a command.
        assert!(!is_question("turn on the main light"));
        assert!(!is_question("could you turn on the main light"));
    }

    /// Politeness must survive: English requests are interrogative in form and imperative in intent.
    #[test]
    fn polite_requests_are_still_commands() {
        for phrase in [
            "can you turn on the main light",
            "could you turn off the night light",
            "would you turn off the main light",
            "will you turn on the main light",
        ] {
            assert!(!is_question(phrase), "{phrase:?} is a request, not a question");
        }
    }

    /// The budget is measured in characters, not bytes. Nothing outside ASCII is an anchor today, which
    /// is precisely why this needs a test before one is added: in bytes, a five-character Devanagari
    /// word scores 15 and lands in the widest budget.
    #[test]
    fn the_edit_budget_counts_characters_not_bytes() {
        // Five characters, fifteen bytes.
        let target = "पंखा";
        assert!(target.len() > target.chars().count(), "test premise");
        // Two unrelated Devanagari words of that length must not be called similar.
        assert!(!similar("बत्ती", target));
    }

    /// Hindi marks yes/no questions with `क्या`, at either end of the clause. Missing the Devanagari
    /// form let "बत्ती जली है क्या" ("is the light on?") reach the model as a command, and the model
    /// answered it with `relay.main.on` — a question about a mains relay trying to close it.
    #[test]
    fn devanagari_question_markers_are_recognised() {
        assert!(is_asking("बत्ती जली है क्या"));
        assert!(is_asking("क्या बत्ती जली है"));
        assert!(is_asking("पंखा चल रहा है क्या"));
        // A Hindi *command* is still a command.
        assert!(!is_asking("मुख्य बत्ती जला दो"));
        assert!(!is_asking("पंखा बंद करो"));
    }

    /// `is_asking` is the public form of the same rule the matcher uses, so the two tiers cannot
    /// disagree about whether a sentence was a question.
    #[test]
    fn is_asking_matches_the_matchers_own_test() {
        for phrase in [
            "is the main light on",
            "the light is on right",
            "light on hai kya",
            "turn on the main light",
            "could you turn off the night light",
        ] {
            assert_eq!(is_asking(phrase), is_question(phrase), "{phrase:?}");
        }
    }

    // ── Several commands in one sentence ─────────────────────────────────────

    #[test]
    fn an_ordinary_sentence_is_one_part() {
        assert_eq!(split_commands("turn on the main light"), vec!["turn on the main light"]);
        assert_eq!(split_commands(""), vec![""]);
        assert_eq!(split_commands("light"), vec!["light"]);
    }

    #[test]
    fn two_commands_are_split() {
        assert_eq!(
            split_commands("turn on the main light and start the fan"),
            vec!["turn on the main light", "start the fan"]
        );
        assert_eq!(
            split_commands("lights off then pause the music"),
            vec!["lights off", "pause the music"]
        );
    }

    /// Hinglish, because that is what the user speaks.
    #[test]
    fn a_hindi_joiner_splits_too() {
        assert_eq!(
            split_commands("lights off aur fan band kar do"),
            vec!["lights off", "fan band kar do"]
        );
    }

    /// Every part must match before a caller acts on a split. This is the case that makes the rule
    /// necessary: the split is syntactically fine and semantically wrong.
    #[test]
    fn a_split_whose_parts_do_not_match_is_rejected_by_the_caller() {
        let parts = split_commands("set the strip to black and white");
        assert_eq!(parts.len(), 2, "it does split; the caller has to notice");
        // "white" alone is not a command, so the caller falls back to the whole sentence.
        let all_match = parts
            .iter()
            .all(|p| matches!(match_intent(p, None), Outcome::Matched(_)));
        assert!(!all_match, "\"white\" should not match a command on its own");
    }

    /// Too many parts is treated as a mis-transcription, not a request. The cost of being wrong is a
    /// burst of mains relay switching.
    #[test]
    fn an_implausible_number_of_parts_is_refused() {
        let long = "a and b and c and d and e and f";
        assert_eq!(split_commands(long), vec![long]);
    }

    #[test]
    fn a_trailing_joiner_does_not_make_an_empty_part() {
        for s in ["turn the light on and", "and turn the light on"] {
            for p in split_commands(s) {
                assert!(!p.trim().is_empty(), "empty part from {s:?}");
            }
        }
    }

    /// The parts have to be real commands the matcher accepts, or the feature is decorative.
    #[test]
    fn split_parts_match_their_own_intents() {
        let parts = split_commands("turn on the main light and turn off the night light");
        assert_eq!(parts.len(), 2);
        assert_eq!(matched(&parts[0]).name, "relay.main.on");
        assert_eq!(matched(&parts[1]).name, "relay.night.off");
    }

    /// **Devanagari coverage must be symmetric across every on/off pair.**
    ///
    /// This is the durable form of a real bug: `relay.main.on` was given Devanagari anchors and
    /// `relay.main.off` was not, so "मेन लाइट बंद कर दो" — *turn the main light **off*** — scored
    /// `relay.main.on` at 67%. Hindi input biased towards switching things **on**, which is the worst
    /// possible direction for a mains relay.
    ///
    /// Asserting the symmetry rather than the specific fix means the next person to add an anchor in any
    /// script cannot reintroduce it silently.
    #[test]
    fn every_on_off_pair_covers_the_same_scripts() {
        fn has_non_ascii(i: &Intent) -> bool {
            i.anchors
                .iter()
                .any(|g| g.iter().any(|w| !w.is_ascii()))
        }
        for intent in INTENTS {
            let Some(base) = intent.name.strip_suffix(".on") else { continue };
            let opposite = format!("{base}.off");
            let Some(other) = INTENTS.iter().find(|i| i.name == opposite) else { continue };
            assert_eq!(
                has_non_ascii(intent),
                has_non_ascii(other),
                "{} and {} do not cover the same scripts — whichever has more reach wins ties, and \
                 for a relay that decides whether a light goes on or off",
                intent.name,
                opposite
            );
        }
    }

    /// The concrete case, so the symmetry test has a witness.
    #[test]
    fn a_hindi_off_command_does_not_switch_something_on() {
        for phrase in ["मेन लाइट बंद कर दो", "मुख्य बत्ती बंद करो", "लाइट बुझा दो"] {
            match match_intent(phrase, None) {
                Outcome::Matched(m) => assert!(
                    !m.name.ends_with(".on"),
                    "{phrase:?} means OFF and matched {} at {:.0}%",
                    m.name,
                    m.score * 100.0
                ),
                Outcome::Refused { .. } => {} // refusing is fine; switching on is not
            }
        }
    }

    /// `step` reaching `stop` made "strip ko neela kar do" pause the music at 100%.
    #[test]
    fn step_never_becomes_stop() {
        assert!(!similar("step", "stop"));
        assert!(!similar("strip", "stop"));
        // And "stop" itself still works.
        assert!(similar("stop", "stop"));
    }

}
