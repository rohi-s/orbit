//! The gate in front of remote-initiated screen capture.
//!
//! ## What this protects, and what it cannot
//!
//! Orbit can start a screen capture on request from the paired device, with no interaction on the machine
//! being captured. That is genuinely useful — mirroring a phone from the laptop without picking the phone
//! up — and it is exactly the capability that must not be available to whoever happens to be sitting at
//! the other device.
//!
//! Three properties, chosen because each one survives a different failure:
//!
//! 1. **The device being captured holds the secret.** This guard protects *this* machine's screen, and the
//!    phone has its own copy protecting the phone's. A passphrase held by the requesting side would be no
//!    protection at all once that side is compromised — it would just be a flag it could set.
//!
//! 2. **The passphrase never crosses the link.** The requester proves knowledge over a nonce challenge
//!    (`HMAC(key, nonce)`), so nothing replayable is transmitted and a recorded exchange is worth nothing
//!    afterwards. The link is already mutually authenticated TLS; this is the layer that says *who asked*
//!    rather than *which machine asked*.
//!
//! 3. **A master switch, default off.** Remote-initiated capture is impossible until it is deliberately
//!    enabled here. The remote end cannot enable it; there is no message that does so.
//!
//! What it cannot do: anyone with ADB access to a phone, or root on a laptop, can capture the screen
//! without going through Orbit at all. This is not a claim to have secured the display — it stops Orbit
//! from being an easy silent path, which is the part Orbit is responsible for. The mandatory announcement
//! (see the `announce` module note) is what makes capture non-silent regardless.
//!
//! ## Why PBKDF2 and not a bare hash
//!
//! A passphrase people will actually type is guessable at speed if the stored form is cheap to test. The
//! stored form here is `PBKDF2-HMAC-SHA256` over a random 16-byte salt at [`ITERATIONS`], which turns an
//! offline guess from microseconds into something measurable. It is not Argon2 — that would be better
//! against a GPU attacker — and the deliberate trade is one fewer dependency for a threat model where the
//! file is only readable by someone who already has this user's account.
//!
//! ## No expiry, by request
//!
//! An earlier design re-locked after fifteen minutes. The user asked for no time boundation, so an unlock
//! lasts until it is explicitly locked, the master switch goes off, or the daemon restarts. That is a
//! deliberate choice rather than an oversight: a timer that fires mid-session is a worse experience than an
//! explicit lock, and the announcement means a forgotten unlock is still visible.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::RwLock;

use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

/// PBKDF2 rounds. Measured at roughly 90 ms on this laptop, which is imperceptible when typing a
/// passphrase once and expensive when guessing millions.
const ITERATIONS: u32 = 210_000;

const SALT_LEN: usize = 16;
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 32;

/// Failed attempts before each further attempt is delayed. See [`Guard::verify`].
const FREE_ATTEMPTS: u32 = 3;

/// Cap on the backoff, so a locked-out user is not waiting minutes after fixing their typo.
const MAX_BACKOFF_MS: u64 = 8_000;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Stored {
    /// Base64 salt. Absent means no passphrase has been set, which is not the same as an empty one.
    #[serde(default)]
    salt: String,
    /// Base64 `PBKDF2(passphrase, salt)`. This is the HMAC key, never compared directly.
    #[serde(default)]
    key: String,
    /// Whether this machine allows the paired device to start a capture at all.
    #[serde(default)]
    allow_remote: bool,
}

pub struct Guard {
    stored: RwLock<Stored>,
    /// The key derived at unlock time, held in memory only.
    ///
    /// Separate from `stored.key` so that "a passphrase exists" and "it has been entered this run" are
    /// distinct states — the first is on disk, the second never is.
    unlocked: RwLock<Option<Vec<u8>>>,
    /// The nonce most recently issued, consumed by the matching verify.
    challenge: RwLock<Option<Vec<u8>>>,
    failures: AtomicU32,
}

fn path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit/screenguard.json")
}

/// Random bytes from the kernel.
///
/// `/dev/urandom` directly rather than adding an RNG crate: this is Linux-only software, the file is the
/// documented interface, and a short read is treated as a failure rather than padded — silently returning
/// fewer random bytes than asked for is how a salt becomes predictable.
fn random(n: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open("/dev/urandom")?;
    let mut buf = vec![0u8; n];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn unb64(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}

/// `PBKDF2-HMAC-SHA256(passphrase, salt)`.
pub fn derive(passphrase: &str, salt: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; KEY_LEN];
    pbkdf2::pbkdf2_hmac::<Sha256>(passphrase.as_bytes(), salt, ITERATIONS, &mut out);
    out
}

/// `HMAC-SHA256(key, nonce)`, the answer to a challenge.
pub fn respond(key: &[u8], nonce: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(nonce);
    mac.finalize().into_bytes().to_vec()
}

impl Guard {
    pub fn load() -> Self {
        let stored = std::fs::read_to_string(path())
            .ok()
            .and_then(|t| serde_json::from_str::<Stored>(&t).ok())
            .unwrap_or_default();
        Self {
            stored: RwLock::new(stored),
            unlocked: RwLock::new(None),
            challenge: RwLock::new(None),
            failures: AtomicU32::new(0),
        }
    }

    fn save(&self) -> Result<(), String> {
        let p = path();
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let s = self.stored.read().unwrap_or_else(|e| e.into_inner()).clone();
        let text = serde_json::to_string_pretty(&s).map_err(|e| e.to_string())?;
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        // Owner-only: this holds the material an offline guess would work against.
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        std::fs::rename(&tmp, &p).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn has_passphrase(&self) -> bool {
        let s = self.stored.read().unwrap_or_else(|e| e.into_inner());
        !s.salt.is_empty() && !s.key.is_empty()
    }

    pub fn allows_remote(&self) -> bool {
        self.stored
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .allow_remote
    }

    /// Set or replace the passphrase. Requires the current one once set, so a passer-by cannot rotate it.
    pub fn set_passphrase(&self, current: Option<&str>, new: &str) -> Result<(), String> {
        if new.chars().count() < 6 {
            return Err("a passphrase needs at least 6 characters".into());
        }
        if self.has_passphrase() {
            let Some(cur) = current else {
                return Err("a passphrase is already set; give the current one to change it".into());
            };
            if !self.matches(cur) {
                return Err("that is not the current passphrase".into());
            }
        }
        let salt = random(SALT_LEN).map_err(|e| format!("no randomness available: {e}"))?;
        let key = derive(new, &salt);
        {
            let mut s = self.stored.write().unwrap_or_else(|e| e.into_inner());
            s.salt = b64(&salt);
            s.key = b64(&key);
        }
        self.save()?;
        // Changing the passphrase invalidates any unlock held under the old one.
        *self.unlocked.write().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }

    /// Does this passphrase match the stored one?
    fn matches(&self, passphrase: &str) -> bool {
        let (salt, key) = {
            let s = self.stored.read().unwrap_or_else(|e| e.into_inner());
            (unb64(&s.salt), unb64(&s.key))
        };
        let (Some(salt), Some(key)) = (salt, key) else { return false };
        let got = derive(passphrase, &salt);
        // Constant time: a byte-by-byte comparison leaks how much of a guess was right, which turns an
        // exponential search into a linear one.
        got.ct_eq(&key).into()
    }

    /// Turn remote-initiated capture on or off. Requires the passphrase, so only someone who knows it can
    /// open the door — including from this machine.
    pub fn set_allow_remote(&self, passphrase: &str, allow: bool) -> Result<(), String> {
        if !self.has_passphrase() {
            return Err("set a passphrase first".into());
        }
        if !self.matches(passphrase) {
            return Err("wrong passphrase".into());
        }
        {
            let mut s = self.stored.write().unwrap_or_else(|e| e.into_inner());
            s.allow_remote = allow;
        }
        self.save()?;
        if !allow {
            // Closing the switch drops any unlock with it, so re-opening it needs the passphrase again.
            *self.unlocked.write().unwrap_or_else(|e| e.into_inner()) = None;
        }
        Ok(())
    }

    /// Hold the derived key for this run, so requests can be answered without retyping.
    ///
    /// No expiry: the user asked for none. It ends at an explicit [`Guard::lock`], when the master switch
    /// closes, or when the process does.
    pub fn unlock(&self, passphrase: &str) -> Result<(), String> {
        if !self.has_passphrase() {
            return Err("no passphrase is set".into());
        }
        self.backoff();
        if !self.matches(passphrase) {
            self.failures.fetch_add(1, Ordering::Relaxed);
            return Err("wrong passphrase".into());
        }
        self.failures.store(0, Ordering::Relaxed);
        let salt = unb64(&self.stored.read().unwrap_or_else(|e| e.into_inner()).salt)
            .ok_or("stored salt is unreadable")?;
        *self.unlocked.write().unwrap_or_else(|e| e.into_inner()) = Some(derive(passphrase, &salt));
        Ok(())
    }

    pub fn lock(&self) {
        *self.unlocked.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn is_unlocked(&self) -> bool {
        self.unlocked
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// Answer a challenge issued by *this* machine's own guard, if unlocked.
    ///
    /// Rarely useful in practice — a machine does not usually challenge itself — but kept because it is
    /// how the loopback self-test proves the pair of operations agree.
    pub fn answer(&self, nonce: &[u8]) -> Option<Vec<u8>> {
        let g = self.unlocked.read().unwrap_or_else(|e| e.into_inner());
        g.as_ref().map(|k| respond(k, nonce))
    }

    /// Issue a challenge, together with what the peer needs to derive the key.
    ///
    /// The salt and the iteration count are deliberately sent. Neither is secret — their whole job is to
    /// make the *stored* form expensive to attack offline — and the peer cannot derive the key without
    /// them, because it only has the passphrase the user typed at that end. Withholding them would mean
    /// hard-coding the parameters at both ends instead, which is the same information with no way to ever
    /// change it.
    pub fn challenge_full(&self) -> Result<(Vec<u8>, Vec<u8>, u32), String> {
        let nonce = self.challenge()?;
        let salt = unb64(&self.stored.read().unwrap_or_else(|e| e.into_inner()).salt)
            .ok_or("stored salt is unreadable")?;
        Ok((nonce, salt, ITERATIONS))
    }

    /// Issue a challenge for a peer that wants to capture this machine's screen.
    pub fn challenge(&self) -> Result<Vec<u8>, String> {
        if !self.allows_remote() {
            return Err(
                "this machine does not allow the paired device to start a capture; turn it on here first"
                    .into(),
            );
        }
        if !self.has_passphrase() {
            return Err("no passphrase is set on this machine".into());
        }
        let nonce = random(NONCE_LEN).map_err(|e| format!("no randomness available: {e}"))?;
        *self.challenge.write().unwrap_or_else(|e| e.into_inner()) = Some(nonce.clone());
        Ok(nonce)
    }

    /// Check a peer's answer to the outstanding challenge.
    ///
    /// The nonce is consumed whether or not the answer is right, so a wrong guess cannot be retried
    /// against the same challenge — otherwise the backoff below could be sidestepped by simply trying
    /// again with a fresh guess against a nonce the attacker has already seen.
    pub fn verify(&self, answer: &[u8]) -> Result<(), String> {
        if !self.allows_remote() {
            return Err("remote-initiated capture is switched off on this machine".into());
        }
        self.backoff();
        let nonce = self
            .challenge
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or("no challenge is outstanding; ask again")?;
        let key = unb64(&self.stored.read().unwrap_or_else(|e| e.into_inner()).key)
            .ok_or("stored key is unreadable")?;
        let expect = respond(&key, &nonce);
        let ok: bool = expect.ct_eq(answer).into();
        if !ok {
            self.failures.fetch_add(1, Ordering::Relaxed);
            return Err("the passphrase answer was wrong".into());
        }
        self.failures.store(0, Ordering::Relaxed);
        Ok(())
    }

    /// Sleep for the current backoff. Blocking on purpose — it is bounded and it runs on the request path,
    /// where the whole point is to make the caller wait.
    fn backoff(&self) {
        let f = self.failures.load(Ordering::Relaxed);
        if f <= FREE_ATTEMPTS {
            return;
        }
        let over = f - FREE_ATTEMPTS;
        let ms = (250u64 << over.min(6)).min(MAX_BACKOFF_MS);
        tracing::warn!(failures = f, delay_ms = ms, "delaying a screen-capture attempt");
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }

    pub fn status(&self) -> serde_json::Value {
        serde_json::json!({
            "passphrase_set": self.has_passphrase(),
            "allow_remote": self.allows_remote(),
            "unlocked": self.is_unlocked(),
            "failed_attempts": self.failures.load(Ordering::Relaxed),
            "note": "this guard protects THIS machine's screen. The phone has its own for the phone's. \
                     No expiry: an unlock lasts until `lock`, until the switch is turned off, or until the \
                     daemon restarts.",
        })
    }
}

/// The *other* device's passphrase, held so its challenges can be answered.
///
/// Deliberately separate from [`Guard`]. A guard protects the screen of the machine it runs on and knows
/// only its own salt; answering the phone's challenge needs the phone's passphrase and the phone's salt,
/// which arrive together in the challenge. Conflating the two would mean deriving against the wrong salt
/// and failing every time — with an error indistinguishable from a wrong passphrase.
///
/// The passphrase is held rather than a derived key, because the salt is not known until a challenge
/// arrives and may change if the user rotates it at the other end. Held in memory only, for the life of
/// the process, and no expiry — as asked.
pub struct PeerSecret {
    passphrase: RwLock<Option<String>>,
}

impl Default for PeerSecret {
    fn default() -> Self {
        Self { passphrase: RwLock::new(None) }
    }
}

impl PeerSecret {
    pub fn remember(&self, passphrase: &str) {
        *self.passphrase.write().unwrap_or_else(|e| e.into_inner()) = Some(passphrase.to_string());
    }

    pub fn forget(&self) {
        *self.passphrase.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn is_known(&self) -> bool {
        self.passphrase
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// Answer a peer's challenge using its salt and iteration count.
    ///
    /// The iteration count is bounded: a peer that asked for a billion rounds would otherwise be able to
    /// stall this machine for as long as it liked, using nothing but a well-formed message.
    pub fn answer(&self, nonce: &[u8], salt: &[u8], iterations: u32) -> Result<Vec<u8>, String> {
        let g = self.passphrase.read().unwrap_or_else(|e| e.into_inner());
        let Some(pass) = g.as_ref() else {
            return Err("the other device's passphrase is not known here; enter it first".into());
        };
        if !(1_000..=1_000_000).contains(&iterations) {
            return Err(format!(
                "the peer asked for {iterations} derivation rounds, which is outside what this will do"
            ));
        }
        if salt.len() < 8 || salt.len() > 64 {
            return Err(format!("the peer sent a {}-byte salt", salt.len()));
        }
        let mut key = vec![0u8; KEY_LEN];
        pbkdf2::pbkdf2_hmac::<Sha256>(pass.as_bytes(), salt, iterations, &mut key);
        Ok(respond(&key, nonce))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A guard with a temporary store, so tests never touch the real config.
    fn guard() -> Guard {
        let dir = std::env::temp_dir().join(format!("orbit-guard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        let _ = std::fs::remove_file(path());
        Guard::load()
    }

    #[test]
    fn a_challenge_is_answerable_only_with_the_passphrase() {
        let g = guard();
        g.set_passphrase(None, "correct horse").unwrap();
        g.set_allow_remote("correct horse", true).unwrap();

        let nonce = g.challenge().unwrap();
        // The requesting side derives from the passphrase it was given, exactly as the remote would.
        let salt = unb64(&g.stored.read().unwrap().salt).unwrap();
        let right = respond(&derive("correct horse", &salt), &nonce);
        assert!(g.verify(&right).is_ok());

        let nonce = g.challenge().unwrap();
        let wrong = respond(&derive("wrong passphrase", &salt), &nonce);
        assert!(g.verify(&wrong).is_err());
    }

    /// The whole point of a nonce: a recorded exchange must be worthless afterwards.
    #[test]
    fn a_recorded_answer_cannot_be_replayed() {
        let g = guard();
        g.set_passphrase(None, "correct horse").unwrap();
        g.set_allow_remote("correct horse", true).unwrap();
        let salt = unb64(&g.stored.read().unwrap().salt).unwrap();
        let key = derive("correct horse", &salt);

        let nonce1 = g.challenge().unwrap();
        let answer1 = respond(&key, &nonce1);
        assert!(g.verify(&answer1).is_ok());

        // A fresh challenge must not accept the old answer.
        let nonce2 = g.challenge().unwrap();
        assert_ne!(nonce1, nonce2, "nonces must not repeat");
        assert!(
            g.verify(&answer1).is_err(),
            "an answer for a previous nonce was accepted"
        );
    }

    /// A wrong answer must not leave the challenge usable for another try.
    #[test]
    fn a_failed_answer_consumes_the_challenge() {
        let g = guard();
        g.set_passphrase(None, "correct horse").unwrap();
        g.set_allow_remote("correct horse", true).unwrap();
        g.challenge().unwrap();
        assert!(g.verify(b"nonsense").is_err());
        // Second attempt has nothing to answer, rather than a second go at the same nonce.
        assert!(g.verify(b"nonsense").is_err());
    }

    /// The master switch is the outer gate: with it closed, nothing else matters.
    #[test]
    fn the_master_switch_refuses_before_any_crypto_happens() {
        let g = guard();
        g.set_passphrase(None, "correct horse").unwrap();
        // Default is off, and no challenge can even be issued.
        assert!(!g.allows_remote());
        assert!(g.challenge().is_err());
        assert!(g.verify(b"anything").is_err());

        g.set_allow_remote("correct horse", true).unwrap();
        assert!(g.challenge().is_ok());

        // Turning it off again must slam the door, including on an existing unlock.
        g.unlock("correct horse").unwrap();
        assert!(g.is_unlocked());
        g.set_allow_remote("correct horse", false).unwrap();
        assert!(!g.is_unlocked(), "closing the switch must drop the unlock");
        assert!(g.challenge().is_err());
    }

    #[test]
    fn the_switch_cannot_be_opened_without_the_passphrase() {
        let g = guard();
        g.set_passphrase(None, "correct horse").unwrap();
        assert!(g.set_allow_remote("guess", true).is_err());
        assert!(!g.allows_remote());
    }

    #[test]
    fn changing_the_passphrase_needs_the_old_one_and_drops_the_unlock() {
        let g = guard();
        g.set_passphrase(None, "first passphrase").unwrap();
        g.unlock("first passphrase").unwrap();
        assert!(g.is_unlocked());

        assert!(g.set_passphrase(None, "second one").is_err(), "no current given");
        assert!(g.set_passphrase(Some("wrong"), "second one").is_err());
        g.set_passphrase(Some("first passphrase"), "second one").unwrap();
        assert!(!g.is_unlocked(), "a rotation must invalidate the old unlock");
        assert!(g.unlock("first passphrase").is_err());
        assert!(g.unlock("second one").is_ok());
    }

    /// The end-to-end shape: one device guards its screen, the other answers with the passphrase a
    /// person typed there. This is the path that actually runs, and the one a salt mix-up breaks.
    #[test]
    fn a_peer_answers_a_challenge_using_the_salt_it_was_sent() {
        let guarded = guard();
        guarded.set_passphrase(None, "the phone passphrase").unwrap();
        guarded.set_allow_remote("the phone passphrase", true).unwrap();

        let asker = PeerSecret::default();
        asker.remember("the phone passphrase");

        let (nonce, salt, iters) = guarded.challenge_full().unwrap();
        let answer = asker.answer(&nonce, &salt, iters).unwrap();
        assert!(guarded.verify(&answer).is_ok());

        // The wrong passphrase at the asking end must fail, even with the right salt.
        let wrong = PeerSecret::default();
        wrong.remember("not the phone passphrase");
        let (nonce, salt, iters) = guarded.challenge_full().unwrap();
        let answer = wrong.answer(&nonce, &salt, iters).unwrap();
        assert!(guarded.verify(&answer).is_err());
    }

    /// A peer must not be able to make this machine burn arbitrary CPU by asking for it.
    #[test]
    fn an_absurd_iteration_count_is_refused_rather_than_honoured() {
        let asker = PeerSecret::default();
        asker.remember("something");
        assert!(asker.answer(b"nonce", b"0123456789abcdef", 1_000_000_000).is_err());
        assert!(asker.answer(b"nonce", b"0123456789abcdef", 1).is_err());
        // A short salt is equally a sign of a peer that should not be trusted to set parameters.
        assert!(asker.answer(b"nonce", b"abc", ITERATIONS).is_err());
        // And the real parameters work.
        assert!(asker.answer(b"nonce", b"0123456789abcdef", ITERATIONS).is_ok());
    }

    #[test]
    fn a_peer_with_no_passphrase_cannot_answer() {
        let asker = PeerSecret::default();
        assert!(!asker.is_known());
        assert!(asker.answer(b"nonce", b"0123456789abcdef", ITERATIONS).is_err());
        asker.remember("known now");
        assert!(asker.is_known());
        asker.forget();
        assert!(!asker.is_known());
    }

    #[test]
    fn a_short_passphrase_is_refused() {
        let g = guard();
        assert!(g.set_passphrase(None, "abc").is_err());
        assert!(!g.has_passphrase());
    }

    /// Derivation must be salted, or two people with the same passphrase share a stored form.
    #[test]
    fn the_same_passphrase_derives_differently_under_different_salts() {
        let a = derive("same passphrase", b"0123456789abcdef");
        let b = derive("same passphrase", b"fedcba9876543210");
        assert_ne!(a, b);
        assert_eq!(a.len(), KEY_LEN);
    }

    /// Nothing that can reconstruct the passphrase may be written down beyond the slow hash.
    #[test]
    fn the_stored_form_contains_no_plaintext() {
        let g = guard();
        g.set_passphrase(None, "a memorable passphrase").unwrap();
        let text = std::fs::read_to_string(path()).unwrap();
        assert!(!text.contains("a memorable passphrase"));
        // And the unlock key is held in memory only.
        g.unlock("a memorable passphrase").unwrap();
        let text = std::fs::read_to_string(path()).unwrap();
        assert!(!text.contains("a memorable passphrase"));
    }
}
