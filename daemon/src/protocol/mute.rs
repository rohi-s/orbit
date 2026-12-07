//! The `mute` op — one shape, sent in both directions.
//!
//! BACKLOG #62. Whichever machine is the *source* of a forwarded audio stream should be silenceable
//! from the surface that started the forwarding, because both ends playing at once is an echo in a
//! room rather than a feature. That is two questions — "mute the laptop" and "mute the phone" — and
//! they deserve one op rather than two, because they are the same request pointed the other way:
//!
//! ```text
//!   phone  --> deskmedia { op: "mute", scope: "master", muted: true }    mute the laptop
//!   laptop --> media     { op: "mute", scope: "master", muted: true }    mute the phone
//! ```
//!
//! ## Why this exists rather than reusing `volume`
//!
//! Because "volume 0" is not a mute, and the difference is the whole point of the item. The phone
//! already had a speaker glyph on its laptop-volume row that dropped the level to zero and
//! remembered where it had been — it had no choice, because the level reaches the phone through a
//! remote-playback `VolumeProvider`, which carries a level and **no mute bit**. The cost of that is
//! paid every time something else moves the level in between: the remembered number is now wrong,
//! and "unmute" puts the volume somewhere nobody asked for. A real mute leaves the level alone, so
//! there is nothing to remember and nothing to get wrong.
//!
//! It also matters that both ends already *have* a real mute underneath: PipeWire's sink mute on the
//! laptop, `AudioManager`'s stream mute on the phone. The protocol was the only part that could not
//! say it.
//!
//! ## Absolute, never a toggle
//!
//! `muted` is a boolean the sender has decided, not a "flip it". Same rule as the relays, and for the
//! same reason: two surfaces can be looking at this at once — the desktop popup, the phone's volume
//! row, `orbitctl` — and a toggle resolves to whichever packet happened to arrive last. A missing
//! `muted` is refused rather than defaulted, because either default is a guess that makes noise or
//! silence without being asked.
//!
//! ## `scope` is `master` and only `master`
//!
//! Deliberately narrow. A *player's* mute would have to be synthesised from its level — MPRIS has a
//! `Volume` and no mute, and an Android session's `PlaybackInfo` is the same — which is exactly the
//! set-to-zero-and-remember this op exists to replace. So a per-player `scope` is refused with a
//! reason rather than quietly given the fake version. The field is on the wire anyway so that a later
//! scope is an addition rather than a breaking change, and so a peer that sends one gets told why.
//!
//! ## What it deliberately does *not* do
//!
//! It does not touch routing. Sending this laptop's sound to the phone captures the sink's **monitor**,
//! which keeps working while the speakers are muted, because a monitor taps what is mixed rather than
//! what is amplified; the phone's capture is `AudioPlaybackCapture`, which behaves the same way. So
//! muting one end leaves the other playing — which is the property that makes this useful, and the
//! reason these are two switches rather than one. Nothing here mutes anything automatically: someone
//! who wants both ends audible is not making a mistake.

/// The op name, so neither end spells it as a literal twice.
pub const OP: &str = "mute";

/// The only scope with a real mute behind it. See the module note.
pub const SCOPE_MASTER: &str = "master";

/// Spellings of `scope` that mean the machine's own output.
///
/// Three of them because `deskmedia`'s existing `volume` op already accepted all three for the same
/// meaning, and an op that took a narrower set than its neighbour would be a trap for whoever wrote
/// the next client.
const MASTER_ALIASES: &[&str] = &["master", "system", "output"];

/// Build the request. Both directions send the identical body.
pub fn request(muted: bool) -> serde_json::Value {
    serde_json::json!({"op": OP, "scope": SCOPE_MASTER, "muted": muted})
}

/// Read a `mute` body, or say why it cannot be honoured.
///
/// Returns the wanted state. The error strings are user-facing: they end up in a log line or a
/// `stopped` reason, and "ignored a packet" with no reason is the thing §3.2 exists to prevent.
pub fn parse(body: &serde_json::Value) -> Result<bool, String> {
    let op = body.get("op").and_then(|v| v.as_str()).unwrap_or_default();
    if op != OP {
        return Err(format!("not a mute op ('{op}')"));
    }
    // Absent means master, because that is the only thing this op has ever done and an older client
    // that omits the field is asking for exactly it.
    let scope = body
        .get("scope")
        .and_then(|v| v.as_str())
        .unwrap_or(SCOPE_MASTER);
    if !MASTER_ALIASES.contains(&scope) {
        return Err(format!(
            "scope '{scope}' has no real mute — only '{SCOPE_MASTER}' does. A player's mute would \
             have to be faked from its level, which is what this op exists to replace."
        ));
    }
    match body.get("muted").and_then(|v| v.as_bool()) {
        Some(m) => Ok(m),
        // Not defaulted. Either default is a guess that makes noise or silence unasked.
        None => Err("a mute needs an explicit `muted` boolean; this op is absolute, not a toggle".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_round_trips_through_the_parser() {
        assert_eq!(parse(&request(true)), Ok(true));
        assert_eq!(parse(&request(false)), Ok(false));
    }

    #[test]
    fn the_request_names_the_scope_rather_than_relying_on_the_default() {
        // Explicit on the wire so a future change to the parser's default cannot silently redirect
        // an existing client's mute at something else.
        assert_eq!(request(true)["scope"], serde_json::json!("master"));
        assert_eq!(request(true)["op"], serde_json::json!("mute"));
    }

    #[test]
    fn a_missing_muted_flag_is_refused_rather_than_guessed() {
        let e = parse(&serde_json::json!({"op": "mute", "scope": "master"})).unwrap_err();
        assert!(e.contains("explicit"), "{e}");
        // And a non-boolean is the same refusal, not a truthy string.
        assert!(parse(&serde_json::json!({"op": "mute", "muted": "true"})).is_err());
        assert!(parse(&serde_json::json!({"op": "mute", "muted": 1})).is_err());
    }

    #[test]
    fn an_absent_scope_means_the_master_output() {
        assert_eq!(parse(&serde_json::json!({"op": "mute", "muted": true})), Ok(true));
    }

    #[test]
    fn the_three_master_spellings_are_all_accepted() {
        for s in ["master", "system", "output"] {
            assert_eq!(
                parse(&serde_json::json!({"op": "mute", "scope": s, "muted": true})),
                Ok(true),
                "scope {s}"
            );
        }
    }

    #[test]
    fn a_player_scope_is_refused_with_the_reason_rather_than_faked() {
        let e = parse(&serde_json::json!({"op": "mute", "scope": "player", "muted": true}))
            .unwrap_err();
        // The reason has to say *why*, because the answer ("there is no mute bit in MPRIS or in an
        // Android PlaybackInfo") is not guessable from the outside.
        assert!(e.contains("no real mute"), "{e}");
        assert!(e.contains("level"), "{e}");
    }

    #[test]
    fn another_op_is_not_mistaken_for_a_mute() {
        let e = parse(&serde_json::json!({"op": "volume", "level": 0.0})).unwrap_err();
        assert!(e.contains("not a mute op"), "{e}");
        assert!(parse(&serde_json::json!({})).is_err());
    }
}
