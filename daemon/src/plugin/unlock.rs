//! Relaying an unlock challenge to the phone — and nothing else.
//!
//! ## What this plugin is, and what it deliberately is not
//!
//! `UNLOCK_DESIGN.md` property 1 says **the daemon is untrusted transport**, and this module is the
//! transport. It carries a nonce it did not generate to the phone, carries a signature back, and has
//! no way to tell whether either is any good. That is not a limitation to be worked around; it is
//! the property that makes the feature safe against the attacker who matters — malware already
//! running as the user while the screen is locked.
//!
//! So, explicitly, this module:
//!
//! * **never generates a nonce.** The verifier does. A signature over a value chosen by whatever is
//!   asking for it proves nothing. `Challenge::new` is not called anywhere in this file, and there
//!   is a test asserting the relay refuses anything that is not a 32-byte hex nonce from outside.
//! * **never verifies a signature.** It cannot: the public key is root-owned and the decision
//!   belongs to the helper PAM runs. It hands back whatever the phone said and lets the helper judge.
//! * **never decides whether to unlock.** Nothing here returns "yes".
//!
//! What it *can* do wrong is raise prompts on the user's phone, and that is the one denial of
//! service this design exposes (`UNLOCK_DESIGN.md`, "What LAN proximity does and does not buy": *the
//! most an attacker on the LAN can do is cause a prompt to appear on the user's phone, which is a
//! nuisance, not a bypass — and a rate limit makes it a small one*). [`Limiter`] is that rate limit,
//! and every path that can make the phone buzz goes through it. See its own note for the numbers.
//!
//! ## Logging
//!
//! The nonce and the signature never appear in a log line at any level. Neither is a secret in the
//! cryptographic sense — the nonce is public by construction and the signature is worthless without
//! the challenge — but a habit of writing authentication material into the journal is the thing to
//! avoid, not any single instance of it. Lengths, outcomes and request ids are logged instead, which
//! is everything needed to diagnose a failure. There is a test asserting the snapshot the UI polls
//! carries neither.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use tokio::sync::{oneshot, Mutex, RwLock};
use tokio::time::Instant;

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::auth::keyfile;
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::transport::CONTROL_PLANE;

/// How long the phone gets to show a prompt, take a fingerprint and answer.
///
/// Bounded above by the challenge TTL — 45 s in `auth::unlock` — because a signature that arrives
/// after the challenge expires is refused by the verifier anyway, so waiting past it only turns a
/// clear timeout into a confusing "the phone's signature did not verify". Bounded below by what a
/// person actually takes: pick up the phone, read the prompt, touch the sensor. Twenty seconds is
/// the compromise, and it leaves the helper's hard deadline room to sit inside the TTL as well.
/// How long the daemon waits for the phone to answer a challenge.
///
/// **This, not the helper's deadline, is what the user actually experiences** — and the two were
/// inconsistent: the helper allowed 25 s while this capped the card at 20, so a request asked for
/// "25 seconds" and reported "the phone did not answer within 20s". The visible number came from here.
///
/// 25 s to match what was asked for, and it must stay *below* the helper's own deadline so the daemon
/// reports a timeout before the helper gives up — otherwise the helper's watchdog fires first and the
/// reason is lost. Both stay under `auth::unlock::TTL` (45 s), past which the nonce cannot verify
/// anyway.
pub const PHONE_ANSWER: Duration = Duration::from_secs(25);

/// Enrolment gets longer, because it is initiated by a person at a terminal who is expecting it and
/// because creating a hardware-backed key can be slow on the phone. Still inside the ordinary
/// patience of somebody who just typed a command.
const ENROL_ANSWER: Duration = Duration::from_secs(30);

/// Longest nonce this will relay, in hex characters. Exactly `NONCE_LEN * 2`, checked rather than
/// assumed: relaying an arbitrary string to the phone would make this plugin a generic "make the
/// phone sign this" oracle, which is a much larger thing than an unlock relay.
const NONCE_HEX_LEN: usize = crate::auth::unlock::NONCE_LEN * 2;

// ── the rate limit ──────────────────────────────────────────────────────────────────────────────

/// Shortest gap between two prompts.
///
/// A floor, not the main limit. It exists so a tight loop cannot produce a burst of notifications
/// faster than a phone can even draw them, which is what makes the difference between "an unexpected
/// prompt" and "an unusable phone".
const MIN_GAP: Duration = Duration::from_secs(2);

/// The sliding window, and how many prompts may be raised inside it.
///
/// Three per minute. The reasoning is that this is *more than the honest path can consume*: one
/// attempt occupies the link for up to [`PHONE_ANSWER`] (20 s), so three attempts is about a solid
/// minute of genuinely trying, and nobody stands at a lock screen making a fourth attempt inside the
/// same minute without pausing. Anything higher would be budget only an attacker could use.
const WINDOW: Duration = Duration::from_secs(60);
const MAX_IN_WINDOW: u32 = 3;

/// Consecutive prompts that produced no signature at all before the plugin stops asking, and for
/// how long.
///
/// The second tier, and the one that actually bounds the nuisance. The window above still permits
/// 180 prompts an hour, which is not a small annoyance. So: five prompts in a row that the phone did
/// not answer with a signature — denied, ignored, timed out — and the relay is closed for ten
/// minutes. That caps an attacker at roughly five buzzes per ten minutes, or thirty an hour.
///
/// The signal is exactly the right one for the daemon to be using, because it is the only one the
/// daemon can honestly read. It cannot tell a *valid* signature from an invalid one — that is
/// property 1, and the helper's job. But it can tell whether the phone produced a signature at all,
/// and an attacker never gets a fingerprint on the sensor, so an attacker's counter only ever climbs.
/// A user who really did touch the sensor resets it, so the honest path can never lock itself out.
///
/// A deliberate denial by the user counts as unanswered, which is the correct reading of somebody
/// pressing Deny five times: stop asking.
const UNANSWERED_LIMIT: u32 = 5;
const BACKOFF: Duration = Duration::from_secs(600);

/// Why the limiter said no, and how long until it would say yes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Throttled {
    pub retry_in: Duration,
    pub why: &'static str,
}

/// Prompt budget. Purely a clock and three counters, so it can be tested exactly.
///
/// On `tokio::time::Instant` rather than `std::time::Instant` on purpose: it makes the whole thing
/// testable under `#[tokio::test(start_paused = true)]`, where a ten-minute backoff is asserted in
/// microseconds instead of being taken on trust.
#[derive(Debug, Default)]
pub struct Limiter {
    /// When each recent prompt was raised, oldest first. Bounded by [`MAX_IN_WINDOW`] because
    /// anything older than the window is dropped on every call.
    recent: VecDeque<Instant>,
    /// Prompts in a row that came back without a signature.
    unanswered: u32,
    /// Set when [`UNANSWERED_LIMIT`] is reached; nothing is relayed until it passes.
    backoff_until: Option<Instant>,
}

impl Limiter {
    /// Take one prompt's worth of budget, or say why not.
    ///
    /// Called immediately before the packet goes out, and **not refunded** if the send then fails.
    /// Not refunding is the safe direction: a refund path is a way to spend budget without paying
    /// for it, and the case it would cover — a session that vanished in the microseconds between the
    /// check and the send — costs the user one attempt out of three.
    pub fn reserve(&mut self, now: Instant) -> Result<(), Throttled> {
        if let Some(until) = self.backoff_until {
            if now < until {
                return Err(Throttled {
                    retry_in: until - now,
                    why: "too many unlock prompts in a row went unanswered, so the phone is being \
                          left alone for a while",
                });
            }
            // Expired. Cleared here rather than by a timer, so there is nothing to keep running.
            self.backoff_until = None;
            self.unanswered = 0;
        }

        while self.recent.front().is_some_and(|t| now.duration_since(*t) >= WINDOW) {
            self.recent.pop_front();
        }

        if let Some(last) = self.recent.back() {
            let since = now.duration_since(*last);
            if since < MIN_GAP {
                return Err(Throttled {
                    retry_in: MIN_GAP - since,
                    why: "an unlock prompt was raised a moment ago",
                });
            }
        }

        if self.recent.len() as u32 >= MAX_IN_WINDOW {
            // The oldest in the window is what has to age out before there is room.
            let oldest = *self.recent.front().expect("non-empty: len >= MAX_IN_WINDOW >= 1");
            return Err(Throttled {
                retry_in: WINDOW.saturating_sub(now.duration_since(oldest)),
                why: "the limit on how often the phone may be prompted has been reached",
            });
        }

        self.recent.push_back(now);
        Ok(())
    }

    /// The phone came back with a signature. Whether it *verifies* is not knowable here.
    pub fn answered(&mut self) {
        self.unanswered = 0;
        self.backoff_until = None;
    }

    /// The phone did not produce a signature: denied, errored, or never replied.
    pub fn unanswered(&mut self, now: Instant) {
        self.unanswered = self.unanswered.saturating_add(1);
        if self.unanswered >= UNANSWERED_LIMIT {
            self.backoff_until = Some(now + BACKOFF);
        }
    }

    /// How the limiter looks right now, for `orbitctl unlock status`.
    fn report(&self, now: Instant) -> serde_json::Value {
        let in_window = self
            .recent
            .iter()
            .filter(|t| now.duration_since(**t) < WINDOW)
            .count();
        serde_json::json!({
            "prompts_in_window": in_window,
            "window_secs": WINDOW.as_secs(),
            "max_in_window": MAX_IN_WINDOW,
            "unanswered_in_a_row": self.unanswered,
            "unanswered_limit": UNANSWERED_LIMIT,
            "backoff_secs_left": self.backoff_until
                .filter(|u| *u > now)
                .map(|u| (u - now).as_secs()),
        })
    }
}

// ── the relay ───────────────────────────────────────────────────────────────────────────────────

/// Why a relay did not produce a signature.
///
/// Every variant is a refusal to *relay*. None of them is a statement about whether the phone is
/// allowed to unlock anything, because this plugin never answers that question.
#[derive(Debug, Clone)]
pub enum RelayError {
    /// The nonce was not 64 hex characters. Refused before anything is sent.
    BadRequest(String),
    /// Nothing is enrolled, or the enrolled key file cannot be trusted. Checked here as well as in
    /// the helper — not because the daemon's opinion counts, but because a prompt that could never
    /// lead to an unlock is pure nuisance, and refusing early is one fewer way to buzz a phone.
    NotEnrolled(String),
    /// The phone said its signing key was destroyed — Android does that when a fingerprint is
    /// added, by design (`setInvalidatedByBiometricEnrollment(true)`). A hint only: the daemon
    /// cannot check it, and it can only ever cause a refusal, never an acceptance.
    Invalidated,
    NoSession,
    Throttled(Throttled),
    /// The user pressed Deny.
    Denied(String),
    /// The phone reported a problem of its own.
    PhoneError(String),
    /// Nothing came back inside [`PHONE_ANSWER`].
    Timeout,
}

impl RelayError {
    pub fn as_str(&self) -> String {
        match self {
            Self::BadRequest(w) => format!("that is not an unlock challenge: {w}"),
            Self::NotEnrolled(w) => w.clone(),
            Self::Invalidated => "the phone destroyed its unlock key — Android does that when a \
                                  fingerprint is added or removed. Run `orbitctl unlock enroll` \
                                  again and re-install the key."
                .into(),
            Self::NoSession => "no phone is connected, so there is nobody to ask".into(),
            Self::Throttled(t) => format!(
                "{} — try again in about {}s",
                t.why,
                t.retry_in.as_secs().max(1)
            ),
            Self::Denied(w) if w.is_empty() => "the request was denied on the phone".into(),
            Self::Denied(w) => format!("the request was denied on the phone: {w}"),
            Self::PhoneError(w) => format!("the phone could not sign the challenge: {w}"),
            Self::Timeout => format!(
                "the phone did not answer within {}s",
                PHONE_ANSWER.as_secs()
            ),
        }
    }

    pub fn tag(&self) -> &'static str {
        match self {
            Self::BadRequest(_) => "bad-request",
            Self::NotEnrolled(_) => "not-enrolled",
            Self::Invalidated => "key-invalidated",
            Self::NoSession => "no-session",
            Self::Throttled(_) => "rate-limited",
            Self::Denied(_) => "denied",
            Self::PhoneError(_) => "phone-error",
            Self::Timeout => "timeout",
        }
    }
}

/// A signature, as the phone sent it. Base64 of ASN.1 DER, unexamined.
#[derive(Debug, Clone)]
pub struct Signed {
    pub signature_b64: String,
    pub device: String,
}

pub struct UnlockPlugin {
    peers: Arc<Sessions>,
    /// Requests sent to the phone still waiting for their reply, by id. A map because an enrolment
    /// and an unlock could overlap, and settling the wrong one would report the wrong outcome twice.
    pending: RwLock<std::collections::HashMap<u64, oneshot::Sender<serde_json::Value>>>,
    next_req: AtomicU64,
    limiter: Mutex<Limiter>,
    /// Where the verifier reads the key from. A field rather than the constant so tests can point it
    /// somewhere harmless; the helper does **not** take it from anywhere the user controls.
    key_path: std::path::PathBuf,
    /// The phone said its key is gone. A hint; see [`RelayError::Invalidated`].
    invalidated: AtomicBool,
    prompts: AtomicU64,
    signed: AtomicU64,
    denied: AtomicU64,
    timed_out: AtomicU64,
    throttled: AtomicU64,
    /// The last outcome, as a tag and how long ago. No nonce, no signature.
    last: RwLock<Option<(&'static str, Instant)>>,
    /// Test-only: treat the machine as enrolled without a key file.
    ///
    /// It exists because a test running as an ordinary user cannot create a root-owned key file,
    /// and without it the only reachable state in this plugin would be "nothing is enrolled" — so
    /// the timeout, denial and signed paths, which are exactly where a relay goes wrong, would be
    /// untested. Read only through [`UnlockPlugin::treat_as_enrolled`], whose non-test version is a
    /// hard `false`; one `grep` shows what production does.
    #[cfg(test)]
    pretend_enrolled: bool,
}

impl UnlockPlugin {
    pub fn new(peers: Arc<Sessions>) -> Self {
        Self::with_key_path(peers, keyfile::installed_path())
    }

    pub fn with_key_path(peers: Arc<Sessions>, key_path: std::path::PathBuf) -> Self {
        Self {
            peers,
            pending: RwLock::new(std::collections::HashMap::new()),
            next_req: AtomicU64::new(1),
            limiter: Mutex::new(Limiter::default()),
            key_path,
            invalidated: AtomicBool::new(false),
            prompts: AtomicU64::new(0),
            signed: AtomicU64::new(0),
            denied: AtomicU64::new(0),
            timed_out: AtomicU64::new(0),
            throttled: AtomicU64::new(0),
            last: RwLock::new(None),
            #[cfg(test)]
            pretend_enrolled: false,
        }
    }

    /// Whether the key-file gate in [`Self::relay`] may be skipped. Always `false` outside tests.
    #[cfg(not(test))]
    fn treat_as_enrolled(&self) -> bool {
        false
    }

    #[cfg(test)]
    fn treat_as_enrolled(&self) -> bool {
        self.pretend_enrolled
    }

    pub fn key_path(&self) -> &std::path::Path {
        &self.key_path
    }

    async fn note(&self, tag: &'static str) {
        *self.last.write().await = Some((tag, Instant::now()));
    }

    /// A 32-byte nonce, in hex, is the only thing that may be relayed.
    ///
    /// Lowercase-only and exact-length, because this is the single place that decides what the phone
    /// can be asked to sign. Accepting arbitrary text here would turn an unlock relay into a general
    /// signing oracle for whichever local process asked first — and the phone would happily prompt
    /// for it, since the phone cannot tell one 64-character string from another.
    fn check_nonce(nonce_hex: &str) -> Result<(), RelayError> {
        if nonce_hex.len() != NONCE_HEX_LEN {
            return Err(RelayError::BadRequest(format!(
                "a challenge nonce is {NONCE_HEX_LEN} hex characters; that was {}",
                nonce_hex.len()
            )));
        }
        if !nonce_hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err(RelayError::BadRequest(
                "a challenge nonce is lowercase hexadecimal".into(),
            ));
        }
        Ok(())
    }

    /// Send one request to the phone and wait for its reply.
    ///
    /// The pending entry is removed on every path, timeout included. Leaving one behind would leak a
    /// sender per attempt and, worse, let a late reply settle a request whose caller had long since
    /// given up and reported a timeout.
    async fn ask(
        &self,
        body: serde_json::Value,
        wait: Duration,
    ) -> Result<serde_json::Value, RelayError> {
        let id = self.next_req.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.write().await.insert(id, tx);

        let mut packet = body;
        if let Some(o) = packet.as_object_mut() {
            o.insert("id".into(), serde_json::json!(id));
        }
        let sent = self
            .peers
            .broadcast(crate::protocol::Packet::Plugin { plugin: "unlock".into(), body: packet })
            .await;
        if sent == 0 {
            self.pending.write().await.remove(&id);
            return Err(RelayError::NoSession);
        }

        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => {
                self.pending.write().await.remove(&id);
                Err(RelayError::PhoneError(
                    "the request was dropped before the phone answered".into(),
                ))
            }
            Err(_) => {
                self.pending.write().await.remove(&id);
                Err(RelayError::Timeout)
            }
        }
    }

    /// Relay a challenge the verifier generated, and hand back whatever the phone signed.
    ///
    /// The order of the checks is the order of increasing cost to the user: a malformed request and
    /// an un-enrolled machine are free to refuse, a missing session is free to notice, and only then
    /// is any budget spent or any phone disturbed.
    pub async fn relay(&self, nonce_hex: &str, user: &str) -> Result<Signed, RelayError> {
        Self::check_nonce(nonce_hex)?;

        // `load_untrusted`, not `load`, and the name is the argument: this is not a trust
        // decision. It answers "is there a key here at all", so a prompt is not raised on a phone
        // when an unlock could not possibly succeed — one fewer way to buzz somebody. The trust
        // check belongs to the helper, which runs outside this daemon's user namespace and can
        // actually see who owns the file (`keyfile::ownership_checks_are_meaningful`).
        if !self.treat_as_enrolled() {
            if let Err(e) = keyfile::load_untrusted(&self.key_path) {
                self.note("not-enrolled").await;
                return Err(RelayError::NotEnrolled(e.as_str()));
            }
        }
        if self.invalidated.load(Ordering::Relaxed) {
            self.note("key-invalidated").await;
            return Err(RelayError::Invalidated);
        }
        if self.peers.list().await.is_empty() {
            self.note("no-session").await;
            return Err(RelayError::NoSession);
        }

        if let Err(t) = self.limiter.lock().await.reserve(Instant::now()) {
            self.throttled.fetch_add(1, Ordering::Relaxed);
            self.note("rate-limited").await;
            // Warned, not info: somebody or something is asking too often, and that is the line
            // worth finding in the journal afterwards. No nonce in it.
            tracing::warn!(
                retry_in_secs = t.retry_in.as_secs(),
                "refused to raise another unlock prompt: {}",
                t.why
            );
            return Err(RelayError::Throttled(t));
        }

        self.prompts.fetch_add(1, Ordering::Relaxed);
        // No nonce. The length is here so a truncated challenge is diagnosable from the log alone.
        tracing::info!(
            %user,
            nonce_hex_len = nonce_hex.len(),
            "relaying an unlock challenge to the phone"
        );

        let host = hostname();
        let reply = self
            .ask(
                serde_json::json!({
                    "op": "challenge",
                    "nonce": nonce_hex,
                    // Both of these are the phone-side prompt's text, and the design doc is explicit
                    // that this text is part of the security argument rather than decoration: a user
                    // who taps without reading is the weakness LAN proximity leaves behind, so the
                    // prompt has to name what is being unlocked.
                    "user": user,
                    "host": host,
                }),
                PHONE_ANSWER,
            )
            .await;

        let now = Instant::now();
        let reply = match reply {
            Ok(r) => r,
            Err(e) => {
                if matches!(e, RelayError::Timeout) {
                    self.timed_out.fetch_add(1, Ordering::Relaxed);
                }
                self.limiter.lock().await.unanswered(now);
                self.note(e.tag()).await;
                tracing::info!(outcome = e.tag(), "the unlock relay came back empty");
                return Err(e);
            }
        };

        // An `invalidated` flag can arrive on the reply as well as on its own, because the phone only
        // finds out when it tries to sign.
        if reply.get("invalidated").and_then(|v| v.as_bool()).unwrap_or(false) {
            self.invalidated.store(true, Ordering::Relaxed);
            self.limiter.lock().await.unanswered(now);
            self.note("key-invalidated").await;
            return Err(RelayError::Invalidated);
        }

        let op = reply.get("op").and_then(|v| v.as_str()).unwrap_or("");
        let device = reply
            .get("device")
            .and_then(|v| v.as_str())
            .unwrap_or("the phone")
            .to_string();

        match op {
            "signed" => {
                let Some(sig) = reply.get("signature").and_then(|v| v.as_str()) else {
                    self.limiter.lock().await.unanswered(now);
                    self.note("phone-error").await;
                    return Err(RelayError::PhoneError(
                        "the phone said it signed the challenge and sent no signature".into(),
                    ));
                };
                if sig.is_empty() {
                    self.limiter.lock().await.unanswered(now);
                    self.note("phone-error").await;
                    return Err(RelayError::PhoneError("the signature was empty".into()));
                }
                self.signed.fetch_add(1, Ordering::Relaxed);
                self.limiter.lock().await.answered();
                self.note("signed").await;
                // The *length* of the signature, never the signature. Long enough to tell an ASN.1
                // ECDSA signature from something truncated, which is the only thing a log can
                // usefully say about it.
                tracing::info!(
                    signature_b64_len = sig.len(),
                    %device,
                    "the phone returned a signature; the verifier decides whether it is any good"
                );
                Ok(Signed { signature_b64: sig.to_string(), device })
            }
            "denied" => {
                let why = reply
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                self.denied.fetch_add(1, Ordering::Relaxed);
                self.limiter.lock().await.unanswered(now);
                self.note("denied").await;
                tracing::info!("the unlock request was denied on the phone");
                Err(RelayError::Denied(why))
            }
            _ => {
                let why = reply
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("it did not say why")
                    .to_string();
                self.limiter.lock().await.unanswered(now);
                self.note("phone-error").await;
                Err(RelayError::PhoneError(why))
            }
        }
    }

    /// Ask the phone for its unlock public key.
    ///
    /// Returns the base64 X.509 `SubjectPublicKeyInfo` and the device name. **Nothing is written to
    /// disk here.** Enrolment ends with a file the user installs with `sudo`, because a key this
    /// daemon could install is a key malware running as this daemon's user could install — which is
    /// the whole of `UNLOCK_DESIGN.md` §3.
    ///
    /// Rate-limited through the same [`Limiter`] as an unlock, so the claim "nothing in this plugin
    /// can raise a prompt on the phone without passing the limiter" is true without exception.
    pub async fn enrol(&self) -> Result<(String, String), RelayError> {
        if self.peers.list().await.is_empty() {
            return Err(RelayError::NoSession);
        }
        if let Err(t) = self.limiter.lock().await.reserve(Instant::now()) {
            self.throttled.fetch_add(1, Ordering::Relaxed);
            return Err(RelayError::Throttled(t));
        }
        self.prompts.fetch_add(1, Ordering::Relaxed);

        let reply = match self.ask(serde_json::json!({ "op": "enroll" }), ENROL_ANSWER).await {
            Ok(r) => r,
            Err(e) => {
                self.limiter.lock().await.unanswered(Instant::now());
                return Err(e);
            }
        };
        self.limiter.lock().await.answered();

        let device = reply
            .get("device")
            .and_then(|v| v.as_str())
            .unwrap_or("the phone")
            .to_string();
        if reply.get("op").and_then(|v| v.as_str()) == Some("denied") {
            return Err(RelayError::Denied(
                reply.get("reason").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            ));
        }
        let Some(b64) = reply.get("publicKey").and_then(|v| v.as_str()) else {
            return Err(RelayError::PhoneError(
                reply
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("the phone sent no public key")
                    .to_string(),
            ));
        };

        // Validated here rather than at the first unlock attempt. A wrong-curve or truncated key
        // enrolled today produces "the phone's signature did not verify" at a lock screen weeks
        // later, which reads exactly like an attack — the same failure mode `UNLOCK_DESIGN.md`
        // records having already been paid for twice at this language boundary.
        let der = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| RelayError::PhoneError(format!("the public key is not base64 — {e}")))?;
        if crate::auth::unlock::raw_point_from_spki(&der).is_none() {
            return Err(RelayError::PhoneError(format!(
                "the public key is not an uncompressed P-256 SubjectPublicKeyInfo ({} bytes). \
                 Orbit pins the curve; see UNLOCK_DESIGN.md property 6.",
                der.len()
            )));
        }
        // A successful enrolment means whatever the phone said about its old key is now stale.
        self.invalidated.store(false, Ordering::Relaxed);
        tracing::info!(%device, key_bytes = der.len(), "the phone sent an unlock public key");
        Ok((b64.to_string(), device))
    }

    /// Tell the phone to destroy its unlock key. Best effort, and it is not the revocation that
    /// matters: removing `/etc/orbit/unlock.pub` is, and only root can do that.
    pub async fn tell_phone_to_forget(&self) -> bool {
        self.peers
            .broadcast(crate::protocol::Packet::Plugin {
                plugin: "unlock".into(),
                body: serde_json::json!({ "op": "revoke" }),
            })
            .await
            > 0
    }

    /// The phone's reply to a request somebody is waiting on.
    async fn settle(&self, id: u64, body: serde_json::Value) -> bool {
        match self.pending.write().await.remove(&id) {
            Some(tx) => tx.send(body).is_ok(),
            None => false,
        }
    }


    /// What `probe` reports, as an inherent method.
    ///
    /// Split out because nothing in the laptop's capability manifest bears on whether this works, so
    /// the trait's `caps` argument is noise here — and because a test can then assert the honesty of
    /// each state without having to probe an entire laptop to get a manifest it will not read.
    pub async fn state(&self) -> PluginState {
        // Same reasoning as in `relay`: this reports whether a key is present and readable, which
        // is a fact the daemon has, rather than whether it is trusted, which is a fact the daemon
        // cannot see from inside its own sandbox.
        if !self.treat_as_enrolled() {
            if let Err(e) = keyfile::load_untrusted(&self.key_path) {
                return PluginState::Unavailable { reason: e.as_str() };
            }
        }
        if self.invalidated.load(Ordering::Relaxed) {
            return PluginState::Unavailable { reason: RelayError::Invalidated.as_str() };
        }
        // A backoff is reported because it is the difference between "this is broken" and "this is
        // deliberately quiet for the next few minutes", and somebody looking at the UI during one
        // deserves to be told which.
        {
            let l = self.limiter.lock().await;
            if let Some(until) = l.backoff_until {
                let now = Instant::now();
                if until > now {
                    return PluginState::Degraded {
                        reason: format!(
                            "too many unlock prompts went unanswered; the phone is being left \
                             alone for another {}s",
                            (until - now).as_secs()
                        ),
                    };
                }
            }
        }
        if self.peers.list().await.is_empty() {
            return PluginState::Degraded {
                reason: "no phone is connected, so an unlock request cannot be delivered. The \
                         password still works — the PAM line is `sufficient`."
                    .into(),
            };
        }
        PluginState::Ready
    }

    /// Everything `orbitctl unlock status` reports, in one place.
    pub async fn status(&self) -> serde_json::Value {
        let now = Instant::now();
        let sessions: Vec<String> = self
            .peers
            .list()
            .await
            .into_iter()
            .map(|s| s.peer.device_name.clone())
            .collect();
        serde_json::json!({
            "key": keyfile::describe(&self.key_path),
            "sessions": sessions,
            "phone_reported_key_invalidated": self.invalidated.load(Ordering::Relaxed),
            "rate_limit": self.limiter.lock().await.report(now),
            "counters": {
                "prompts_raised": self.prompts.load(Ordering::Relaxed),
                "signatures_returned": self.signed.load(Ordering::Relaxed),
                "denied_on_the_phone": self.denied.load(Ordering::Relaxed),
                "timed_out": self.timed_out.load(Ordering::Relaxed),
                "refused_by_the_rate_limit": self.throttled.load(Ordering::Relaxed),
            },
            "last_outcome": self.last.read().await.map(|(tag, at)| serde_json::json!({
                "what": tag,
                "secs_ago": now.duration_since(at).as_secs(),
            })),
            "note": "the daemon is untrusted transport here — it relays a challenge it did not \
                     generate and cannot verify the answer. `signatures_returned` counts \
                     signatures the phone produced, not unlocks that succeeded; only the helper \
                     PAM runs knows that.",
        })
    }
}

// ── the front door the verifier knocks on ───────────────────────────────────────────────────────

/// How long a client gets to send its one line, and how long the reply may take to drain.
///
/// Short, because a client that has connected and not spoken is either broken or trying to hold a
/// task open. The relay's own wait on the phone is separate and much longer.
const CLIENT_IDLE: Duration = Duration::from_secs(5);

/// Serve the verifier's socket until the process ends.
///
/// One connection, one request, one reply, close. Each connection is handled in its own task so a
/// client that stalls cannot hold the door shut for the next one — and the rate limiter, not the
/// accept loop, is what stops a flood of them turning into a flood of prompts.
///
/// Started from `main` because `Plugin::start` is never called by the registry; the same note
/// applies here as to `deskmedia`'s watcher.
pub async fn serve_socket(plugin: Arc<UnlockPlugin>) -> anyhow::Result<()> {
    let path = crate::auth::relay::socket_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        // `0700` even though `/run/user/<uid>` already is. Belt and braces costs one syscall, and
        // this directory is on the path to an authentication endpoint.
        let _ = std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    }
    // A socket left behind by a killed daemon would make `bind` fail with EADDRINUSE for ever.
    // Removing it is safe: a live daemon holds the same path, and two daemons in one session is
    // already not a thing that works.
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path)?;
    // Set after bind, so there is a window in which the socket is mode-by-umask. The window is
    // closed by the `0700` directory above, which is why the ordering is acceptable rather than
    // merely convenient.
    let _ = std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    tracing::info!(
        socket = %path.display(),
        "unlock relay listening — it carries challenges it did not generate and cannot verify"
    );

    loop {
        let (stream, _addr) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("unlock relay accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        let plugin = plugin.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_client(plugin, stream).await {
                // Debug: a client hanging up mid-request is ordinary, and this is a path an
                // unprivileged local process can reach, so it must not be a way to fill the journal.
                tracing::debug!("unlock relay client ended: {e}");
            }
        });
    }
}

async fn handle_client(
    plugin: Arc<UnlockPlugin>,
    stream: tokio::net::UnixStream,
) -> anyhow::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let (rd, mut wr) = stream.into_split();
    let mut rd = tokio::io::BufReader::new(rd);
    let mut line = String::new();
    // Bounded and timed. Either alone is insufficient: without the cap a client can make the daemon
    // allocate, and without the timeout it can hold a task for the life of the process.
    let read = tokio::time::timeout(
        CLIENT_IDLE,
        tokio::io::AsyncReadExt::take(&mut rd, crate::auth::relay::MAX_LINE as u64)
            .read_line(&mut line),
    )
    .await;
    let n = match read {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => return Err(e.into()),
        Err(_) => anyhow::bail!("the client sent nothing within {CLIENT_IDLE:?}"),
    };
    if n == 0 {
        anyhow::bail!("the client hung up without asking anything");
    }

    let response = match serde_json::from_str::<crate::auth::relay::Request>(line.trim()) {
        Ok(req) if req.op == "relay" => match plugin.relay(&req.nonce, &req.user).await {
            Ok(s) => crate::auth::relay::Response::signed(s.signature_b64, s.device),
            Err(e) => crate::auth::relay::Response::refused(e.tag(), e.as_str()),
        },
        Ok(req) => crate::auth::relay::Response::refused(
            "bad-request",
            format!("`{}` is not something the unlock relay does", req.op),
        ),
        // The request itself is never echoed back or logged: it is attacker-controlled text, and
        // there is nothing in it worth putting in a message.
        Err(_) => crate::auth::relay::Response::refused(
            "bad-request",
            "that was not a relay request".into(),
        ),
    };

    let mut body = serde_json::to_string(&response)?;
    body.push('\n');
    tokio::time::timeout(CLIENT_IDLE, wr.write_all(body.as_bytes())).await??;
    let _ = tokio::time::timeout(CLIENT_IDLE, wr.flush()).await;
    Ok(())
}

/// This machine's name, for the phone's prompt.
///
/// From procfs rather than a crate: it is one read, it cannot fail in a way worth handling, and the
/// alternative is a dependency for a string that goes into a notification.
fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "this laptop".into())
}

#[async_trait::async_trait]
impl Plugin for UnlockPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "unlock",
            display_name: "Unlock with the phone's fingerprint",
            description: "Relays a challenge to the phone so a fingerprint there can unlock this \
                          laptop. The daemon is only transport: it never generates the challenge \
                          and never verifies the answer. Nothing changes how this laptop unlocks \
                          until one line of PAM configuration is installed by hand.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        PluginCost {
            // Nothing at all while idle: there is no polling and no keep-alive of its own. Two small
            // packets when somebody actually tries to unlock.
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 512,
            laptop_rss_bytes: 8 * 1024,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    /// Honest about the states that stop this working, which are different problems with different
    /// fixes and must not be collapsed into "unavailable". Nothing in the laptop's capability
    /// manifest is relevant, so the whole answer comes from [`UnlockPlugin::state`].
    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        self.state().await
    }

    /// Polled by the UI every few seconds, so it must never contain a nonce or a signature — see the
    /// module note, and the test named after this sentence.
    async fn snapshot(&self) -> serde_json::Value {
        self.status().await
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("");
        // An unsolicited report that the key is gone. Volunteered by the phone when it notices, so
        // `probe` can say so before somebody stands at a lock screen finding out.
        if op == "invalidated" {
            self.invalidated.store(true, Ordering::Relaxed);
            tracing::warn!(
                "the phone reports its unlock key was destroyed — Android does that when a \
                 fingerprint is added. Re-enrol with `orbitctl unlock enroll`."
            );
            return;
        }
        match body.get("id").and_then(|v| v.as_u64()) {
            Some(id) => {
                if !self.settle(id, body).await {
                    // A late reply to something that already timed out. Worth a line at debug: it
                    // is the signature of a phone that is answering, just too slowly.
                    tracing::debug!(id, "the phone answered an unlock request nobody is waiting for");
                }
            }
            None => tracing::debug!(%op, "an unlock packet with no request id; ignored"),
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn plugin() -> UnlockPlugin {
        // A path under /tmp, which the ancestor check refuses outright — so every test here that
        // does not mean to talk about enrolment gets a clean "not enrolled".
        UnlockPlugin::with_key_path(
            Arc::new(Sessions::default()),
            std::env::temp_dir().join("orbit-unlock-test-no-such-key.pub"),
        )
    }

    // ── the rate limiter ────────────────────────────────────────────────────────────────────────

    /// The window: three prompts, then no.
    #[tokio::test(start_paused = true)]
    async fn three_prompts_a_minute_and_then_refusal() {
        let mut l = Limiter::default();
        for n in 1..=MAX_IN_WINDOW {
            tokio::time::advance(MIN_GAP).await;
            assert!(l.reserve(Instant::now()).is_ok(), "prompt {n} should have been allowed");
        }
        tokio::time::advance(MIN_GAP).await;
        let t = l.reserve(Instant::now()).expect_err("a fourth prompt inside the window");
        assert!(t.why.contains("how often"), "{}", t.why);
        // And it says something usable about when to come back.
        assert!(t.retry_in <= WINDOW && !t.retry_in.is_zero());
    }

    /// Budget returns as the window slides, rather than resetting on a fixed boundary — a fixed
    /// window lets an attacker spend twice the budget across its edge.
    #[tokio::test(start_paused = true)]
    async fn budget_comes_back_as_the_window_slides() {
        let mut l = Limiter::default();
        for _ in 0..MAX_IN_WINDOW {
            tokio::time::advance(MIN_GAP).await;
            l.reserve(Instant::now()).unwrap();
        }
        assert!(l.reserve(Instant::now()).is_err());
        // Just short of the oldest ageing out: still refused.
        tokio::time::advance(WINDOW - Duration::from_secs(10)).await;
        assert!(l.reserve(Instant::now()).is_err(), "the window expired early");
        tokio::time::advance(Duration::from_secs(11)).await;
        assert!(l.reserve(Instant::now()).is_ok(), "the window never expired");
    }

    /// The floor. Two prompts in the same instant is a burst nothing legitimate produces.
    #[tokio::test(start_paused = true)]
    async fn two_prompts_in_the_same_moment_are_refused() {
        let mut l = Limiter::default();
        l.reserve(Instant::now()).unwrap();
        let t = l.reserve(Instant::now()).expect_err("a prompt in the same instant");
        assert!(t.why.contains("a moment ago"), "{}", t.why);
        tokio::time::advance(MIN_GAP).await;
        assert!(l.reserve(Instant::now()).is_ok());
    }

    /// **The tier that actually bounds the nuisance.** Five prompts in a row with no signature and
    /// the relay closes for ten minutes, which is what stops an attacker on the LAN using the whole
    /// three-a-minute budget for an hour.
    #[tokio::test(start_paused = true)]
    async fn five_unanswered_prompts_in_a_row_close_the_relay_for_ten_minutes() {
        let mut l = Limiter::default();
        for n in 1..=UNANSWERED_LIMIT {
            // Spaced out enough that the window is never the thing refusing, so this test is about
            // the backoff and only the backoff.
            tokio::time::advance(WINDOW).await;
            l.reserve(Instant::now()).unwrap_or_else(|e| panic!("prompt {n} refused: {}", e.why));
            l.unanswered(Instant::now());
        }
        // Checked with no time advanced at all, so the ten minutes below are measured from the
        // moment the backoff engaged rather than from a later point — getting that wrong is how a
        // test like this quietly asserts a shorter backoff than the code has.
        let t = l.reserve(Instant::now()).expect_err("the backoff did not engage");
        assert!(t.why.contains("unanswered"), "{}", t.why);
        assert!(t.retry_in > BACKOFF - Duration::from_secs(1), "retry_in was {:?}", t.retry_in);

        // Still closed most of the way through.
        tokio::time::advance(BACKOFF - Duration::from_secs(5)).await;
        assert!(l.reserve(Instant::now()).is_err(), "the backoff ended early");

        // And open again after it, with a fresh count.
        tokio::time::advance(Duration::from_secs(6)).await;
        assert!(l.reserve(Instant::now()).is_ok(), "the backoff never ended");
    }

    /// The honest path can never lock itself out: one real fingerprint resets the counter.
    #[tokio::test(start_paused = true)]
    async fn a_signature_resets_the_unanswered_count() {
        let mut l = Limiter::default();
        for _ in 0..UNANSWERED_LIMIT - 1 {
            tokio::time::advance(WINDOW).await;
            l.reserve(Instant::now()).unwrap();
            l.unanswered(Instant::now());
        }
        l.answered();
        // Four more unanswered would have been nine in total; because the count was reset, the
        // backoff must not have engaged.
        for _ in 0..UNANSWERED_LIMIT - 1 {
            tokio::time::advance(WINDOW).await;
            l.reserve(Instant::now()).expect("a reset count must not be in backoff");
            l.unanswered(Instant::now());
        }
    }

    /// A backoff already running is cleared by a signature too, not only by waiting it out.
    #[tokio::test(start_paused = true)]
    async fn a_signature_lifts_a_running_backoff() {
        let mut l = Limiter::default();
        for _ in 0..UNANSWERED_LIMIT {
            tokio::time::advance(WINDOW).await;
            l.reserve(Instant::now()).unwrap();
            l.unanswered(Instant::now());
        }
        assert!(l.reserve(Instant::now()).is_err());
        l.answered();
        tokio::time::advance(MIN_GAP).await;
        assert!(l.reserve(Instant::now()).is_ok(), "a signature should lift the backoff");
    }

    // ── what may be relayed ─────────────────────────────────────────────────────────────────────

    /// The relay is not a general "make the phone sign this" oracle. Only a 32-byte hex nonce.
    #[tokio::test]
    async fn anything_that_is_not_a_32_byte_hex_nonce_is_refused() {
        let p = plugin();
        for bad in [
            "",
            "deadbeef",
            "please sign this instead of a nonce for me ok thanks!!",
            // Right length, not hex.
            &"z".repeat(NONCE_HEX_LEN),
            // Right length, uppercase — refused rather than normalised, because the verifier
            // produces lowercase and anything else did not come from it.
            &"A".repeat(NONCE_HEX_LEN),
            // One character too long.
            &"a".repeat(NONCE_HEX_LEN + 1),
        ] {
            let e = p.relay(bad, "rohi-s").await.expect_err("accepted {bad:?}");
            assert_eq!(e.tag(), "bad-request", "{bad:?} was refused for the wrong reason: {e:?}");
        }
        // And a well-formed one gets past the format check to the next refusal, so the test above
        // is not passing for the wrong reason.
        let ok = "a".repeat(NONCE_HEX_LEN);
        let e = p.relay(&ok, "rohi-s").await.expect_err("nothing is enrolled");
        assert_eq!(e.tag(), "not-enrolled");
    }

    /// The order of refusals: format, then enrolment, then session, then budget. Asserted because
    /// an un-enrolled machine must not be able to spend prompt budget or disturb a phone at all.
    #[tokio::test]
    async fn an_unenrolled_machine_refuses_before_spending_any_budget() {
        let p = plugin();
        let nonce = "b".repeat(NONCE_HEX_LEN);
        for _ in 0..10 {
            assert_eq!(p.relay(&nonce, "rohi-s").await.unwrap_err().tag(), "not-enrolled");
        }
        let s = p.status().await;
        assert_eq!(s["counters"]["prompts_raised"], 0, "budget was spent with nothing enrolled");
        assert_eq!(s["rate_limit"]["prompts_in_window"], 0);
    }

    /// With nothing connected there is nobody to ask, and that has to be said rather than timed out
    /// — it is the common case at a lock screen with the phone switched off, and 20 seconds of
    /// silence there is 20 seconds of a frozen unlock dialog.
    #[tokio::test]
    async fn with_no_session_the_answer_is_immediate() {
        // A key file that passes the trust checks cannot be created by a test, so this asserts the
        // ordering through the `enrol` path, which has no key-file check of its own.
        let p = plugin();
        let started = std::time::Instant::now();
        let e = p.enrol().await.expect_err("there is no phone");
        assert_eq!(e.tag(), "no-session");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a missing session took {:?} to report",
            started.elapsed()
        );
    }

    // ── the paths a relay actually fails on ─────────────────────────────────────────────────────
    //
    // A phone that is connected but slow, a phone whose user presses Deny, and a phone that answers
    // properly. These need a session, so they use `Session::fake` and drive the reply back through
    // `on_packet` — the same path a real reply takes. `pretend_enrolled` stands in for a root-owned
    // key file no test can create; see its note on the struct.

    /// An enrolled plugin with one phone connected, and the phone's inbox.
    ///
    /// The receiver must be held for the life of the test: dropping it closes the session's outbox,
    /// every send then fails, and the relay reports `no-session` — which looks like a bug in the
    /// code under test rather than in the fixture.
    async fn enrolled_with_a_phone() -> (
        Arc<UnlockPlugin>,
        tokio::sync::mpsc::Receiver<crate::protocol::Packet>,
    ) {
        let peers = Arc::new(Sessions::default());
        let (session, outbox) = crate::protocol::session::Session::fake("dev-1", "SM-A176B");
        peers.insert(session).await;
        let mut p = UnlockPlugin::with_key_path(
            peers,
            std::env::temp_dir().join("orbit-unlock-test-no-such-key.pub"),
        );
        p.pretend_enrolled = true;
        (Arc::new(p), outbox)
    }

    /// What actually goes on the wire. Property 2 in the only form this module can be held to: the
    /// nonce it forwards is *byte for byte* the one it was handed, and it adds nothing of its own
    /// that the phone would sign.
    #[tokio::test(start_paused = true)]
    async fn the_nonce_is_forwarded_unaltered_and_the_prompt_names_what_is_being_unlocked() {
        let (p, mut outbox) = enrolled_with_a_phone().await;
        let nonce = "0123456789abcdef".repeat(4);
        assert_eq!(nonce.len(), NONCE_HEX_LEN);
        let task = {
            let p = p.clone();
            let n = nonce.clone();
            tokio::spawn(async move { p.relay(&n, "rohi-s").await })
        };

        let sent = outbox.recv().await.expect("nothing was sent to the phone");
        let crate::protocol::Packet::Plugin { plugin, body } = sent else {
            panic!("the wrong kind of packet went out")
        };
        assert_eq!(plugin, "unlock");
        assert_eq!(body["op"], "challenge");
        assert_eq!(body["nonce"].as_str().unwrap(), nonce, "the relay altered the nonce");
        assert_eq!(body["user"], "rohi-s", "the prompt would not name the account");
        assert!(body["host"].as_str().is_some_and(|h| !h.is_empty()),
                "the prompt would not name the machine");
        assert!(body["id"].as_u64().is_some(), "there is nothing to correlate the reply with");
        // Nothing that the phone could be talked into signing other than the challenge.
        assert!(body.get("message").is_none() && body.get("domain").is_none(),
                "the relay offered the phone something else to sign: {body}");

        // Left to time out, which the paused clock does instantly.
        assert_eq!(task.await.unwrap().unwrap_err().tag(), "timeout");
    }

    /// A phone that never answers must produce a timeout and count against the backoff — not hang,
    /// and not be reported as anything a verifier might act on.
    #[tokio::test(start_paused = true)]
    async fn a_phone_that_never_answers_times_out_and_counts_as_unanswered() {
        let (p, _outbox) = enrolled_with_a_phone().await;
        let nonce = "a".repeat(NONCE_HEX_LEN);

        let e = p.relay(&nonce, "rohi-s").await.expect_err("silence is not an answer");
        assert_eq!(e.tag(), "timeout");
        assert!(e.as_str().contains(&PHONE_ANSWER.as_secs().to_string()), "{}", e.as_str());

        let st = p.status().await;
        assert_eq!(st["counters"]["timed_out"], 1);
        assert_eq!(st["rate_limit"]["unanswered_in_a_row"], 1);
        assert_eq!(st["counters"]["signatures_returned"], 0);
    }

    /// Five timeouts in a row and the phone is left alone — the whole point of the second tier,
    /// exercised through the relay rather than only through the limiter.
    #[tokio::test(start_paused = true)]
    async fn repeated_timeouts_eventually_stop_the_prompts_altogether() {
        let (p, _outbox) = enrolled_with_a_phone().await;
        let nonce = "b".repeat(NONCE_HEX_LEN);

        let mut tags = Vec::new();
        for _ in 0..12 {
            tags.push(p.relay(&nonce, "rohi-s").await.unwrap_err().tag());
            // Past the window, so the only thing that can refuse is the backoff.
            tokio::time::advance(WINDOW + Duration::from_secs(1)).await;
        }
        let prompts = p.status().await["counters"]["prompts_raised"].as_u64().unwrap();
        assert_eq!(
            prompts, UNANSWERED_LIMIT as u64,
            "the phone was prompted {prompts} times; the limit is {UNANSWERED_LIMIT}"
        );
        assert!(tags.contains(&"rate-limited"), "the backoff never engaged: {tags:?}");
        // And the UI is told which of the two it is.
        assert!(matches!(p.state().await, PluginState::Degraded { .. }));
    }

    /// Deny on the phone comes back at once, is not confused with a failure of the link, and counts
    /// as unanswered — five denials in a row is somebody saying stop asking.
    #[tokio::test(start_paused = true)]
    async fn a_denial_on_the_phone_is_reported_as_a_denial() {
        let (p, mut outbox) = enrolled_with_a_phone().await;
        let nonce = "c".repeat(NONCE_HEX_LEN);

        let task = {
            let p = p.clone();
            let n = nonce.clone();
            tokio::spawn(async move { p.relay(&n, "rohi-s").await })
        };
        let crate::protocol::Packet::Plugin { body, .. } =
            outbox.recv().await.unwrap() else { panic!() };
        let id = body["id"].as_u64().unwrap();
        p.on_packet(
            "dev-1",
            serde_json::json!({ "op": "denied", "id": id, "reason": "not me" }),
        )
        .await;

        let e = task.await.unwrap().unwrap_err();
        assert_eq!(e.tag(), "denied");
        assert!(e.as_str().contains("not me"), "{}", e.as_str());
        let st = p.status().await;
        assert_eq!(st["counters"]["denied_on_the_phone"], 1);
        assert_eq!(st["rate_limit"]["unanswered_in_a_row"], 1);
    }

    /// The success path — as far as this plugin has one. A signature comes back untouched, and that
    /// is explicitly **not** a verdict: the verifier decides, and the status text has to say so.
    #[tokio::test(start_paused = true)]
    async fn a_signature_is_handed_back_unaltered_and_is_not_a_verdict() {
        let (p, mut outbox) = enrolled_with_a_phone().await;

        // Not a real signature — this plugin cannot tell, which is the property being relied on.
        let sig = "MEUCIQD-not-a-real-signature-and-that-is-the-point";
        let task = {
            let p = p.clone();
            let n = "d".repeat(NONCE_HEX_LEN);
            tokio::spawn(async move { p.relay(&n, "rohi-s").await })
        };
        let crate::protocol::Packet::Plugin { body, .. } =
            outbox.recv().await.unwrap() else { panic!() };
        p.on_packet(
            "dev-1",
            serde_json::json!({
                "op": "signed", "id": body["id"], "signature": sig, "device": "SM-A176B"
            }),
        )
        .await;

        let got = task.await.unwrap().expect("the relay should hand the signature back");
        assert_eq!(got.signature_b64, sig, "the relay altered the signature");
        assert_eq!(got.device, "SM-A176B");

        let st = p.status().await;
        assert_eq!(st["counters"]["signatures_returned"], 1);
        // A signature resets the backoff counter, so the honest path cannot lock itself out.
        assert_eq!(st["rate_limit"]["unanswered_in_a_row"], 0);
        assert!(
            st["note"].as_str().unwrap().contains("not unlocks that succeeded"),
            "the status must not let a signature read as an unlock"
        );
    }

    /// A reply to a request that already timed out must not settle the next one. Two overlapping
    /// requests would otherwise be able to answer each other, and the wrong signature for the wrong
    /// challenge is exactly what the domain separation and the nonce exist to stop.
    #[tokio::test(start_paused = true)]
    async fn a_stale_reply_cannot_settle_a_later_request() {
        let (p, mut outbox) = enrolled_with_a_phone().await;

        // First request, abandoned by timing out.
        let first = p.relay(&"e".repeat(NONCE_HEX_LEN), "rohi-s").await;
        assert_eq!(first.unwrap_err().tag(), "timeout");
        let crate::protocol::Packet::Plugin { body: first_body, .. } =
            outbox.recv().await.unwrap() else { panic!() };
        let stale_id = first_body["id"].as_u64().unwrap();

        // The phone's late answer to it lands with nobody waiting, and is dropped.
        p.on_packet(
            "dev-1",
            serde_json::json!({ "op": "signed", "id": stale_id, "signature": "late" }),
        )
        .await;

        // A second request must not have been settled by that.
        tokio::time::advance(WINDOW).await;
        let second = p.relay(&"f".repeat(NONCE_HEX_LEN), "rohi-s").await;
        assert_eq!(
            second.unwrap_err().tag(),
            "timeout",
            "a stale reply settled a later request"
        );
    }

    // ── the logging discipline ──────────────────────────────────────────────────────────────────

    /// The snapshot is polled by the UI every few seconds and ends up in logs, so it must carry
    /// neither a nonce nor a signature. Named for the sentence in the module header.
    #[tokio::test]
    async fn the_snapshot_carries_no_nonce_and_no_signature() {
        let p = plugin();
        let nonce = "c".repeat(NONCE_HEX_LEN);
        let _ = p.relay(&nonce, "rohi-s").await;
        let text = p.snapshot().await.to_string();
        assert!(!text.contains(&nonce), "the nonce reached the snapshot: {text}");
        assert!(!text.to_lowercase().contains("signature\":\""), "a signature field appeared: {text}");
        // What it *should* carry: enough to diagnose without any of the material.
        assert!(text.contains("last_outcome"), "{text}");
        assert!(text.contains("rate_limit"), "{text}");
    }

    /// The plugin never generates a challenge and never verifies one. Asserted structurally,
    /// because these are properties 1 and 2 of the design and a future edit adding a convenience
    /// "make me a nonce" or "check this for me" method here would break them silently — with no
    /// test failing, because everything would still work.
    ///
    /// The needles are assembled with `concat!` so that this test's own source does not match them.
    #[test]
    fn this_module_neither_generates_a_nonce_nor_verifies_a_signature() {
        let src = include_str!("unlock.rs");
        let generates = concat!("Challenge", "::new(");
        let verifies = concat!("unlock", "::verify(");
        assert!(
            !src.contains(generates),
            "plugin::unlock generates a nonce — the verifier does that, never the relay \
             (UNLOCK_DESIGN.md property 2)"
        );
        assert!(
            !src.contains(verifies),
            "plugin::unlock verifies a signature — the daemon is untrusted transport and cannot be \
             the verifier (UNLOCK_DESIGN.md property 1)"
        );
    }

    #[tokio::test]
    async fn the_state_names_the_reason_rather_than_only_refusing() {
        let p = plugin();
        match p.state().await {
            PluginState::Unavailable { reason } => {
                assert!(reason.contains("cannot be trusted") || reason.contains("does not exist"),
                        "unhelpful probe reason: {reason}");
            }
            other => panic!("an un-enrolled machine should be Unavailable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_phone_can_report_its_key_destroyed_and_that_only_ever_refuses() {
        let p = plugin();
        p.on_packet("phone", serde_json::json!({ "op": "invalidated" })).await;
        assert_eq!(p.status().await["phone_reported_key_invalidated"], true);
        // It cannot make anything succeed — the only reachable effect is a refusal.
        assert!(matches!(p.state().await, PluginState::Unavailable { .. }));
    }
}
