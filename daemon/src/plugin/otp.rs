//! One-time codes, lifted out of notifications — the useful half of "OTP autofill".
//!
//! ## Why this is not the same as clipboard sync
//!
//! The clipboard plugin *refuses* to store anything that looks like a one-time code, on purpose: a
//! password manager's clipboard is short-lived by design and keeping it defeats the point. That is
//! the right call for the clipboard **history**.
//!
//! But an OTP arriving by SMS is exactly the thing worth having on the laptop, right now, once. So
//! this plugin does the opposite of the clipboard plugin, deliberately and narrowly:
//!
//! * It looks **only** at notifications, never at the clipboard.
//! * It keeps a code for **five minutes** and then forgets it — codes expire anyway, and holding
//!   one longer only widens the window in which it can leak.
//! * It keeps **one at a time**. Two outstanding codes is a phishing shape, not a use case.
//! * It never puts the code on the clipboard by itself. Pushing a credential into a buffer that
//!   every application can read, without being asked, is not a convenience.
//!
//! ## Why not read SMS directly
//!
//! `READ_SMS` is a restricted Android permission that requires a Play Store declaration and gets
//! apps removed for asking without one. The notification carries the same code, arrives at the same
//! moment, and needs a grant Orbit already has. There is no reason to want the harder path.

use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;

/// How long a captured code stays available. Codes are typically valid for 5-10 minutes; there is
/// no value in remembering one for longer than it works.
const TTL_SECS: u64 = 300;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Code {
    pub code: String,
    /// Which app it came from, so an unexpected one is recognisable as unexpected.
    pub app: String,
    pub at: u64,
    /// The sentence it was found in, trimmed. Present because a code with no context is exactly
    /// how a phishing message gets typed into the wrong box.
    pub context: String,
}

#[derive(Default)]
pub struct OtpPlugin {
    latest: RwLock<Option<Code>>,
    seen: std::sync::atomic::AtomicU64,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Words that make a number a *code* rather than a quantity.
///
/// Without this, "your order 4821 has shipped" and "12345 steps today" both look like OTPs. The
/// number alone is never enough evidence.
const CUES: &[&str] = &[
    "otp", "code", "verification", "verify", "passcode", "pin", "one-time", "one time",
    "authentication", "auth", "2fa", "two-factor", "security code", "login code", "access code",
    "confirm",
];

/// Pull a one-time code out of a notification, if there is convincing evidence of one.
///
/// Both halves are required: a cue word *and* a code-shaped number. Either alone produces false
/// positives constantly — "code" appears in promotional messages, and 4-8 digit numbers appear in
/// order confirmations, step counts and prices.
pub fn extract(text: &str) -> Option<(String, String)> {
    let lower = text.to_lowercase();
    if !CUES.iter().any(|c| lower.contains(c)) {
        return None;
    }
    // Candidate runs of digits, 4 to 8 long. Bounded at 8 because past that it is an account
    // number or an order id, not something anyone types from a text message.
    let mut best: Option<String> = None;
    let mut run = String::new();
    let push = |run: &mut String, best: &mut Option<String>| {
        if (4..=8).contains(&run.len()) {
            // Prefer the longest candidate: "code 12 3456" should yield 3456 rather than 12, and a
            // longer run is more likely to be the code than a stray quantity.
            if best.as_ref().is_none_or(|b| b.len() < run.len()) {
                *best = Some(run.clone());
            }
        }
        run.clear();
    };
    for c in text.chars() {
        if c.is_ascii_digit() {
            run.push(c);
        } else {
            push(&mut run, &mut best);
        }
    }
    push(&mut run, &mut best);

    let code = best?;
    // A one-line context, trimmed. Enough to see who is asking without dragging in a whole email.
    let context: String = text
        .lines()
        .find(|l| l.contains(&code))
        .unwrap_or(text)
        .chars()
        .take(140)
        .collect();
    Some((code, context.trim().to_string()))
}

/// Replace a code with a same-length mask wherever it appears.
///
/// Same length so the shape stays recognisable — seeing `••••••` tells you it was a six-digit code,
/// which is useful, where dropping it entirely leaves a confusing gap in the sentence.
fn redact(context: &str, code: &str) -> String {
    if code.is_empty() {
        return context.to_string();
    }
    context.replace(code, &"•".repeat(code.chars().count()))
}

impl OtpPlugin {
    /// Offer a notification for inspection. Returns the code if one was captured.
    pub fn observe(&self, app: &str, title: &str, body: &str) -> Option<String> {
        let joined = format!("{title}\n{body}");
        let (code, context) = extract(&joined)?;
        self.seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Logged without the code. A credential in the journal outlives the credential.
        tracing::info!(%app, "captured a one-time code from a notification");
        if let Ok(mut g) = self.latest.write() {
            *g = Some(Code { code: code.clone(), app: app.to_string(), at: now(), context });
        }
        Some(code)
    }

    /// The current code, if there is one and it has not expired.
    pub fn current(&self) -> Option<Code> {
        let g = self.latest.read().ok()?;
        let c = g.as_ref()?;
        if now().saturating_sub(c.at) > TTL_SECS {
            return None;
        }
        Some(c.clone())
    }

    /// Take the code and forget it. Single use, so it cannot be read twice from a machine someone
    /// walked away from.
    pub fn take(&self) -> Option<Code> {
        let c = self.current()?;
        if let Ok(mut g) = self.latest.write() {
            *g = None;
        }
        Some(c)
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.latest.write() {
            *g = None;
        }
    }
}

#[async_trait::async_trait]
impl Plugin for OtpPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "otp",
            display_name: "One-time codes",
            description: "Picks verification codes out of phone notifications and holds one for \
                          five minutes. Never touches the clipboard on its own.",
            // Piggybacks on notifications; needs nothing of its own from the link.
            link_requirement: None,
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Genuinely free: it inspects notifications that already arrived and stores at most one
        // short string. Nothing is sent, nothing is polled.
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 0,
            laptop_rss_bytes: 256,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Ready rather than Active-when-holding-a-code: whether a code happens to be in flight is
        // not a statement about whether the feature works.
        PluginState::Ready
    }

    async fn snapshot(&self) -> serde_json::Value {
        // The code itself is deliberately absent from the snapshot. Snapshots are polled by the UI
        // every few seconds and land in logs; a credential does not belong in either. `OtpTake`
        // hands it over on an explicit request instead.
        match self.current() {
            Some(c) => serde_json::json!({
                "available": true,
                "app": c.app,
                "digits": c.code.len(),
                "age_secs": now().saturating_sub(c.at),
                "expires_in_secs": TTL_SECS.saturating_sub(now().saturating_sub(c.at)),
                // Redacted, because the context almost always *contains* the code — "774411 is
                // your OTP for..." — so including it verbatim would have made the claim below
                // false. Snapshots are polled every few seconds and end up in logs.
                "context": redact(&c.context, &c.code),
                "note": "the code is redacted here on purpose, including inside the context — \
                         ask for it explicitly with OtpTake",
            }),
            None => serde_json::json!({
                "available": false,
                "captured_total": self.seen.load(std::sync::atomic::Ordering::Relaxed),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::extract;

    #[test]
    fn finds_a_real_otp() {
        assert_eq!(
            extract("Your verification code is 483920").map(|(c, _)| c),
            Some("483920".into())
        );
        assert_eq!(extract("123456 is your OTP for login").map(|(c, _)| c), Some("123456".into()));
        assert_eq!(
            extract("Use passcode 8891 to confirm your payment").map(|(c, _)| c),
            Some("8891".into())
        );
    }

    #[test]
    fn a_number_without_a_cue_word_is_not_a_code() {
        // These are the false positives that make a naive digit-matcher useless.
        assert!(extract("Your order 4821 has shipped").is_none());
        assert!(extract("You walked 12345 steps today").is_none());
        assert!(extract("Battery at 85 percent, 2 hours remaining").is_none());
        assert!(extract("Match ends 3-2, 45210 in attendance").is_none());
    }

    #[test]
    fn a_cue_word_without_a_number_is_not_a_code() {
        assert!(extract("Please verify your email address").is_none());
        assert!(extract("Your code has expired, request a new one").is_none());
    }

    #[test]
    fn absurdly_long_numbers_are_not_codes() {
        // Account and card numbers appear next to the word "verify" all the time.
        assert!(extract("Verify your account 1234567890123456").is_none());
    }

    #[test]
    fn the_longest_plausible_run_wins() {
        // A stray small number should not beat the actual code.
        assert_eq!(
            extract("Code 7 of 9: your OTP is 662104").map(|(c, _)| c),
            Some("662104".into())
        );
    }

    #[test]
    fn redaction_hides_the_code_but_keeps_the_sentence() {
        use super::redact;
        let out = redact("774411 is your OTP for a payment of Rs 5000", "774411");
        assert!(!out.contains("774411"), "the code survived redaction: {out}");
        assert!(out.contains("is your OTP"), "the sentence was lost: {out}");
        assert!(out.contains("••••••"), "the shape should still be visible: {out}");
        // The amount is not the code and must not be swept up with it.
        assert!(out.contains("5000"), "unrelated numbers should survive: {out}");
    }

    #[test]
    fn context_is_kept_so_the_source_is_visible() {
        let (_, ctx) = extract("HDFC: 774411 is your OTP for a payment of Rs 5000").unwrap();
        assert!(ctx.contains("HDFC"), "context should name the sender: {ctx}");
    }
}
