//! `orbit-unlock-helper` — the program PAM runs, and the only thing in Orbit that decides whether
//! the phone's fingerprint unlocked this laptop.
//!
//! Its whole job is to be suspicious, so it is deliberately small, synchronous, and dependent on
//! almost nothing: `std`, `ring` for one signature check, `serde_json` and `base64` for one line of
//! wire format. No async runtime, no D-Bus, no network. A person can read all of it in one sitting,
//! which is the point — see `docs/UNLOCK_DESIGN.md`, "Why `pam_exec` and a small helper, not a PAM
//! module".
//!
//! ## What it does, in order
//!
//! 1. Arms a hard deadline in a watchdog thread. **PAM must never be able to hang a lock screen**,
//!    so the process kills itself if anything below takes too long, whatever the reason.
//! 2. Works out which account is being authenticated, from `PAM_USER`.
//! 3. Reads `/etc/orbit/unlock.pub` through `auth::keyfile::open_checked`, which refuses the file
//!    unless nothing but root could have written it — file *and* every directory above it. This is
//!    the check that makes property 3 real rather than aspirational. Fails closed.
//! 4. Refuses unless the key is enrolled for *this* account.
//! 5. **Generates its own nonce**, from the system CSPRNG, via `Challenge::new`. It never accepts
//!    one from the daemon and never sends one it was given. Property 2.
//! 6. Asks the daemon to relay the challenge to the phone, over a Unix socket in the user's runtime
//!    directory. The daemon is untrusted here: it is transport and nothing else. Property 1.
//! 7. Verifies the returned signature **itself**, against the key from step 3, over the
//!    domain-separated message from step 5.
//! 8. Exits 0 only if that verification succeeded. Everything else — including every timeout — is
//!    non-zero, and non-zero means PAM falls through to the password.
//!
//! ## What it never does
//!
//! * It never logs or prints the nonce or the signature, at any verbosity.
//! * It never takes the key path from the environment. An env override of the key path is a hole
//!   exactly the shape of the one property 3 closes; `--key` exists for testing and the ownership
//!   checks apply to whatever it is given, so pointing it somewhere writable does not help anyone.
//! * It never trusts anything the relay says other than the signature bytes, which it checks.
//! * It never returns success on a path that did not run a verification.
//!
//! ## Exit codes
//!
//! `0` verified · `1` bad arguments · `2` the key file was refused · `3` nothing enrolled ·
//! `4` enrolled for another account · `5` the relay could not be reached or refused ·
//! `6` denied on the phone · `7` timed out · `8` the signature did not verify.
//!
//! Only `0` is success. PAM does not distinguish the rest; they exist so a person testing this can
//! tell which wall they hit without turning on any extra output.

// Compiled straight into this binary rather than reached through a library, because this package
// has no library target and because the helper's dependency surface is part of its argument: it
// gets `auth::unlock`, `auth::keyfile` and `auth::relay` and nothing else from the daemon.
//
// `dead_code` is allowed because those modules serve the daemon too, and the helper deliberately
// uses only the read side of them.
#[allow(dead_code)]
#[path = "../auth/mod.rs"]
mod auth;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use auth::keyfile;
use auth::relay;
use auth::unlock::{verify, Challenge, Refusal};

const EXIT_OK: i32 = 0;
const EXIT_USAGE: i32 = 1;
const EXIT_KEYFILE_REFUSED: i32 = 2;
const EXIT_NOT_ENROLLED: i32 = 3;
const EXIT_WRONG_USER: i32 = 4;
const EXIT_NO_RELAY: i32 = 5;
const EXIT_DENIED: i32 = 6;
const EXIT_TIMEOUT: i32 = 7;
const EXIT_BAD_SIGNATURE: i32 = 8;
/// The daemon declined to raise a prompt because it is rate-limited or backed off.
///
/// Distinct from [`EXIT_NO_RELAY`] because the two call for opposite responses: "no relay" means look
/// at the daemon, and this means *wait*. Conflating them cost a real debugging cycle — five unanswered
/// test prompts triggered the backoff, and the helper then reported "no relay" for nine minutes while
/// the daemon and the phone were both perfectly healthy.
const EXIT_RATE_LIMITED: i32 = 9;

/// The default hard deadline for the whole run.
///
/// Chosen from both ends. Below it, `plugin::unlock` gives the phone 20 s to show a prompt and take
/// a fingerprint, so anything shorter would report a timeout while the user was still reaching for
/// their phone. Above it, the challenge TTL is 45 s, and a run that outlived its own challenge
/// would fail with "the signature did not verify" — which reads like an attack rather than like the
/// clock. 25 s sits between the two with room on both sides.
///
/// It is also, bluntly, how long a lock screen can be frozen before this feature is worse than
/// typing a password. The cases that would actually make somebody wait that long are answered
/// sooner: no phone connected comes back at once, and pressing Deny comes back at once.
/// How long to wait for the phone before giving up and letting the password prompt through.
///
/// **25 seconds, and the trade is not symmetric — which is why it is not shorter.**
///
/// PAM is serial: modules run one after another, so every second spent here is a second the password
/// module has not run. Lowering this to 6 made typing feel immediate, and it was the wrong call. Once
/// this deadline passes, PAM has moved on and **the fingerprint cannot work at all** — the card is
/// still on the phone, but tapping it achieves nothing, because there is no longer anything waiting for
/// the answer. GDM does not re-run the stack until the next attempt.
///
/// So the two costs are of different kinds. A long window costs a few seconds *if* the user chooses to
/// type instead. A short one removes the feature for anyone not already holding their phone. The user
/// asked for the longer window on exactly that reasoning, having tried both.
///
/// Bounded above by the challenge's own life (`auth::unlock::TTL`, 45 s) — waiting past that would sit
/// on a nonce that can no longer verify. Tunable per installation with `--timeout N` on the PAM line.
const DEFAULT_DEADLINE: Duration = Duration::from_secs(30);

/// The longest deadline that may be asked for.
///
/// Hard-capped below the 45 s challenge TTL rather than trusted to the caller. A `--timeout 120`
/// would produce a run whose challenge expired mid-flight and then report a bad signature, and the
/// person debugging it would be looking for an attacker.
const MAX_DEADLINE: Duration = Duration::from_secs(40);

/// PAM services this helper will run for.
///
/// `UNLOCK_DESIGN.md` is explicit that the PAM line "goes only in the *screensaver* stack, never in
/// `login` or `sudo`". A sentence in a document does not stop somebody pasting it into
/// `/etc/pam.d/sudo` at two in the morning, and this does: a service that is not on this list is
/// refused before anything else happens, so a misconfiguration fails closed instead of quietly
/// widening what a phone can authorise.
///
/// On this machine GNOME's unlock dialog and its login screen both go through `gdm-password`.
/// Adding a service means editing this constant and rebuilding, which is friction on purpose.
const ALLOWED_SERVICES: &[&str] = &["gdm-password", "gdm-switchable-auth", "gnome-screensaver"];

struct Args {
    user: Option<String>,
    key: PathBuf,
    socket: Option<PathBuf>,
    deadline: Duration,
    explain: bool,
}

fn usage() -> ! {
    eprintln!(
        "orbit-unlock-helper — verify that the enrolled phone signed a fresh challenge.\n\
         \n\
         Run by PAM through pam_exec; see docs/UNLOCK_DESIGN.md for the line and the safety drill.\n\
         \n\
         Options, all for testing by hand:\n\
         \x20 --user NAME      the account being authenticated (default: $PAM_USER)\n\
         \x20 --key PATH       the enrolled key (default: {})\n\
         \x20 --socket PATH    the relay socket (default: /run/user/<uid>/{})\n\
         \x20 --timeout SECS   hard deadline for the whole run (default {}, max {})\n\
         \x20 --explain        say on stderr what happened. Never prints the nonce or signature.\n\
         \n\
         Exits 0 only on a verified signature. Every other outcome is non-zero.",
        keyfile::INSTALLED_PATH,
        relay::SOCKET_RELATIVE,
        DEFAULT_DEADLINE.as_secs(),
        MAX_DEADLINE.as_secs(),
    );
    std::process::exit(EXIT_USAGE);
}

fn parse_args() -> Args {
    let mut a = Args {
        user: None,
        key: keyfile::installed_path(),
        socket: None,
        deadline: DEFAULT_DEADLINE,
        // **On when a person is watching, off when PAM is.**
        //
        // Silence is right under PAM: it runs this at a lock screen where stderr goes to a journal and
        // a refusal should not be chatty. It is wrong for someone running it by hand to check their
        // setup, and that person got *nothing at all* — no message, and an exit code that said "no
        // relay" when the truth was a nine-minute backoff.
        //
        // A tty on stderr is exactly the distinction: PAM has none, a terminal does. So the default
        // needs no flag and cannot be forgotten. `--explain` still forces it on for the journal.
        explain: std::io::IsTerminal::is_terminal(&std::io::stderr()),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--user" => a.user = Some(it.next().unwrap_or_else(|| usage())),
            "--key" => a.key = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "--socket" => a.socket = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--timeout" => {
                let secs: u64 = it
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| usage());
                // Clamped, not rejected: a caller asking for longer than the challenge lives gets
                // the longest run that can still succeed, rather than a run that cannot.
                a.deadline = Duration::from_secs(secs.max(2)).min(MAX_DEADLINE);
            }
            "--explain" | "-v" => a.explain = true,
            "--help" | "-h" => usage(),
            _ => usage(),
        }
    }
    a
}

/// Kill the process if the run outlives its deadline.
///
/// A thread and `exit`, rather than checking a clock between steps. Between-steps checking cannot
/// interrupt a step that is itself stuck, and "stuck in a syscall" is the case that would freeze a
/// lock screen. Socket timeouts are set as well; this is the backstop for anything they miss.
fn arm_watchdog(deadline: Duration, explain: bool) {
    std::thread::spawn(move || {
        std::thread::sleep(deadline);
        if explain {
            eprintln!("orbit-unlock: gave up after {}s", deadline.as_secs());
        }
        std::process::exit(EXIT_TIMEOUT);
    });
}

fn done(code: i32, explain: bool, what: &str) -> ! {
    if explain {
        eprintln!("orbit-unlock: {what}");
    }
    std::process::exit(code);
}

fn main() {
    let args = parse_args();
    // Armed first, before anything that can block. A deadline that is only set up after the
    // filesystem work is a deadline that does not cover the filesystem work.
    arm_watchdog(args.deadline, args.explain);
    let explain = args.explain;

    // ── which stack are we in? ──────────────────────────────────────────────────────────────────
    //
    // `PAM_TYPE` is the module type pam_exec was called for. Only `auth` makes sense: this answers
    // "is this the right person", not "may they log in" or "set up their session".
    if let Some(t) = std::env::var_os("PAM_TYPE") {
        let t = t.to_string_lossy().to_string();
        if t != "auth" {
            done(
                EXIT_USAGE,
                explain,
                &format!("PAM_TYPE is `{t}`; this helper only answers for `auth`"),
            );
        }
        let service = std::env::var("PAM_SERVICE").unwrap_or_default();
        if !ALLOWED_SERVICES.contains(&service.as_str()) {
            done(
                EXIT_USAGE,
                explain,
                &format!(
                    "refusing to run for the PAM service `{service}`. Phone unlock belongs in the \
                     screen-lock stack only, never in sudo, su or login — see \
                     docs/UNLOCK_DESIGN.md. Allowed: {}",
                    ALLOWED_SERVICES.join(", ")
                ),
            );
        }
    }

    // ── who is being authenticated? ─────────────────────────────────────────────────────────────
    let pam_user = std::env::var("PAM_USER").ok().filter(|s| !s.is_empty());
    if std::env::var_os("PAM_TYPE").is_some() && pam_user.is_none() {
        // Under PAM with no user is a broken invocation, and guessing here would mean
        // authenticating somebody nobody asked about.
        done(EXIT_USAGE, explain, "PAM set no PAM_USER, so there is no account to authenticate");
    }
    let user = match args.user.clone().or(pam_user).or_else(relay::own_username) {
        Some(u) => u,
        None => done(EXIT_USAGE, explain, "no account named, and this process's own is unknown"),
    };

    // ── the key, and the checks that make §3 real ───────────────────────────────────────────────
    let enrolment = match keyfile::load(&args.key) {
        Ok(e) => e,
        Err(keyfile::KeyFileError::Missing) => {
            done(EXIT_NOT_ENROLLED, explain, &keyfile::KeyFileError::Missing.as_str())
        }
        Err(e) => done(EXIT_KEYFILE_REFUSED, explain, &e.as_str()),
    };
    if enrolment.user != user {
        // One key file per machine would otherwise unlock any account on it. The enrolment names
        // whose phone it is, and this is where that means something.
        done(
            EXIT_WRONG_USER,
            explain,
            &format!(
                "the enrolled key is for `{}`, not `{user}`",
                enrolment.user
            ),
        );
    }

    // ── the nonce. Ours, always ─────────────────────────────────────────────────────────────────
    //
    // `Challenge::new` fails rather than falling back to anything weaker, and a failure here is a
    // refusal: a predictable nonce turns this whole scheme into "the phone says yes".
    let challenge = match Challenge::new() {
        Ok(c) => c,
        Err(e) => done(EXIT_NO_RELAY, explain, &format!("no challenge could be generated: {e}")),
    };

    // ── ask the relay ───────────────────────────────────────────────────────────────────────────
    let socket = match args.socket.clone() {
        Some(p) => p,
        None => match relay::uid_for_user(&user) {
            Some(uid) => relay::socket_path_for_uid(uid),
            None => done(
                EXIT_NO_RELAY,
                explain,
                &format!(
                    "`{user}` is not in /etc/passwd, so the relay socket's path is unknown. Pass \
                     --socket if this account lives in a directory service."
                ),
            ),
        },
    };

    let reply = match ask_relay(&socket, &challenge, &user, args.deadline) {
        Ok(r) => r,
        Err(e) => done(EXIT_NO_RELAY, explain, &e),
    };

    if !reply.ok {
        let why = reply.error.unwrap_or_else(|| "the relay refused".into());
        let code = match reply.reason.as_deref() {
            Some("denied") => EXIT_DENIED,
            Some("timeout") => EXIT_TIMEOUT,
            // The daemon's own word for it; see `plugin/unlock.rs`.
            Some("rate-limited") | Some("rate_limit") => EXIT_RATE_LIMITED,
            _ => EXIT_NO_RELAY,
        };
        done(code, explain, &why);
    }
    let Some(sig_b64) = reply.signature else {
        done(EXIT_NO_RELAY, explain, "the relay said yes and sent no signature");
    };

    // ── verify it here, not anywhere else ───────────────────────────────────────────────────────
    let signature = match base64::engine::general_purpose::STANDARD.decode(sig_b64.as_bytes()) {
        Ok(b) => b,
        // Not echoed. It is attacker-influenced text and there is nothing in it worth printing.
        Err(_) => done(EXIT_BAD_SIGNATURE, explain, "the signature was not valid base64"),
    };

    match verify(&enrolment.spki, &challenge, &signature) {
        Ok(()) => {
            // The only success path in this program. Deliberately the only place `EXIT_OK` appears
            // outside the constant, so `grep` answers "what can make this exit zero".
            done(
                EXIT_OK,
                explain,
                &format!(
                    "verified — {} signed this challenge",
                    reply.device.as_deref().unwrap_or("the enrolled phone")
                ),
            )
        }
        Err(Refusal::Expired) => done(
            EXIT_TIMEOUT,
            explain,
            "the challenge expired before the phone answered",
        ),
        Err(e) => done(EXIT_BAD_SIGNATURE, explain, e.as_str()),
    }
}

/// One connection, one line out, one line in.
///
/// Every step has a timeout of its own as well as the watchdog, because `SO_RCVTIMEO` turns a
/// stalled peer into an error the code above can report, where the watchdog turns it into a dead
/// process. Both are wanted: the first is diagnosable and the second is guaranteed.
fn ask_relay(
    socket: &std::path::Path,
    challenge: &Challenge,
    user: &str,
    deadline: Duration,
) -> Result<relay::Response, String> {
    let stream = UnixStream::connect(socket).map_err(|e| {
        format!(
            "no unlock relay at {} — {e}. Is orbitd running? \
             `systemctl --user status orbit-daemon`",
            socket.display()
        )
    })?;
    stream
        .set_write_timeout(Some(deadline))
        .and_then(|_| stream.set_read_timeout(Some(deadline)))
        .map_err(|e| format!("could not set a timeout on the relay socket: {e}"))?;

    let mut w = &stream;
    let mut line = serde_json::to_string(&relay::Request::relay(&challenge.nonce_hex(), user))
        .map_err(|e| format!("could not encode the request: {e}"))?;
    line.push('\n');
    w.write_all(line.as_bytes()).map_err(|e| format!("could not reach the relay: {e}"))?;
    w.flush().map_err(|e| format!("could not reach the relay: {e}"))?;

    // Bounded read. A relay that is not the daemon — a hostile process in the user's session, which
    // property 1 says must be assumed — could otherwise send bytes for ever.
    let mut reader = BufReader::new((&stream).take(relay::MAX_LINE as u64));
    let mut answer = String::new();
    let n = reader
        .read_line(&mut answer)
        .map_err(|e| format!("the relay did not answer: {e}"))?;
    if n == 0 {
        return Err("the relay hung up without answering".into());
    }
    serde_json::from_str(answer.trim()).map_err(|_| "the relay's answer was not readable".into())
}

use base64::Engine as _;

#[cfg(test)]
mod tests {
    use super::*;

    /// The deadline can never be talked past the challenge TTL. A run that outlives its own
    /// challenge reports "the signature did not verify", which reads like an attack and is not.
    #[test]
    fn the_deadline_is_capped_below_the_challenge_ttl() {
        assert!(
            MAX_DEADLINE < auth::unlock::TTL,
            "a run may outlive its own challenge: {MAX_DEADLINE:?} vs TTL {:?}",
            auth::unlock::TTL
        );
        assert!(DEFAULT_DEADLINE <= MAX_DEADLINE);
        // And long enough for the relay's own wait on the phone, or every attempt would be reported
        // as a timeout while the user was still picking up the phone.
        // Must exceed the daemon's own `PHONE_ANSWER` (25 s), or the helper's watchdog fires
        // before the daemon can report why — and a lost reason is what made the 20-versus-25
        // mismatch confusing rather than obvious.
        assert!(DEFAULT_DEADLINE > Duration::from_secs(25));
    }

    /// The privileged services this must never authenticate for.
    #[test]
    fn sudo_su_and_login_are_not_allowed_services() {
        for s in ["sudo", "sudo-i", "su", "su-l", "login", "sshd", "polkit-1", "passwd", "other"] {
            assert!(
                !ALLOWED_SERVICES.contains(&s),
                "`{s}` is on the allowed list; UNLOCK_DESIGN.md says the screen-lock stack only"
            );
        }
        assert!(ALLOWED_SERVICES.contains(&"gdm-password"), "the one service it is for is missing");
    }

    /// Only one exit code means success, and it is zero.
    #[test]
    fn every_failure_code_is_non_zero_and_distinct() {
        let codes = [
            EXIT_USAGE,
            EXIT_KEYFILE_REFUSED,
            EXIT_NOT_ENROLLED,
            EXIT_WRONG_USER,
            EXIT_NO_RELAY,
            EXIT_DENIED,
            EXIT_TIMEOUT,
            EXIT_BAD_SIGNATURE,
        ];
        assert_eq!(EXIT_OK, 0);
        for (i, a) in codes.iter().enumerate() {
            assert_ne!(*a, EXIT_OK, "a failure shares the success code");
            for b in &codes[i + 1..] {
                assert_ne!(a, b, "two outcomes share an exit code");
            }
        }
    }

    /// A relay that answers with something other than a signature can never produce a success.
    /// Exercised against a real socket, because the interesting failures are I/O-shaped: a hostile
    /// answer, a truncated one, silence, and a hang-up.
    #[test]
    fn a_hostile_relay_can_stall_or_lie_but_never_succeed() {
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("orbit-helper-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // Each case is one connection, so the listener is rebuilt per case for clarity.
        for (name, answer) in [
            ("a flat lie", Some("{\"ok\":true}\n".to_string())),
            (
                "a signature that is not base64",
                Some("{\"ok\":true,\"signature\":\"!!!!\"}\n".to_string()),
            ),
            (
                "a well-formed signature over nothing",
                Some(format!(
                    "{{\"ok\":true,\"signature\":\"{}\"}}\n",
                    base64::engine::general_purpose::STANDARD.encode([0u8; 72])
                )),
            ),
            ("junk", Some("not json at all\n".to_string())),
            ("nothing, then a hang-up", None),
        ] {
            let path = dir.join(format!("{}.sock", name.replace(' ', "-")));
            let _ = std::fs::remove_file(&path);
            let l = UnixListener::bind(&path).unwrap();
            let a = answer.clone();
            let t = std::thread::spawn(move || {
                if let Ok((mut s, _)) = l.accept() {
                    let mut sink = String::new();
                    let _ = BufReader::new(
                        (&s).take(relay::MAX_LINE as u64),
                    )
                    .read_line(&mut sink);
                    if let Some(a) = a {
                        let _ = s.write_all(a.as_bytes());
                    }
                    // Dropped here either way, which is the hang-up case.
                }
            });

            let ch = Challenge::new().unwrap();
            let got = ask_relay(&path, &ch, "rohi-s", Duration::from_secs(2));
            t.join().unwrap();

            match got {
                // A readable answer is allowed back — the point is what happens to it next.
                Ok(reply) => {
                    let sig = reply
                        .signature
                        .and_then(|s| {
                            base64::engine::general_purpose::STANDARD.decode(s.as_bytes()).ok()
                        })
                        .unwrap_or_default();
                    // The enrolled key here is a real one the phone does not hold, so nothing this
                    // fake relay can say verifies.
                    let spki = a_real_spki();
                    assert_eq!(
                        verify(&spki, &ch, &sig),
                        Err(Refusal::BadSignature),
                        "`{name}` produced a verifying signature"
                    );
                }
                // Or it is refused outright, which is also fine.
                Err(_) => {}
            }
            let _ = std::fs::remove_file(&path);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A relay that never answers must not hang the caller past its deadline. This is the property
    /// that keeps PAM from freezing a lock screen; the watchdog is the backstop, and this asserts
    /// the socket timeout does the job without needing it.
    #[test]
    fn a_relay_that_never_answers_times_out_rather_than_hanging() {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("orbit-helper-stall-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stall.sock");
        let _ = std::fs::remove_file(&path);
        let l = UnixListener::bind(&path).unwrap();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let t = std::thread::spawn(move || {
            // Accept and then say nothing at all, holding the connection open.
            let held = l.accept();
            let _ = stop_rx.recv_timeout(Duration::from_secs(10));
            drop(held);
        });

        let ch = Challenge::new().unwrap();
        let started = std::time::Instant::now();
        let got = ask_relay(&path, &ch, "rohi-s", Duration::from_secs(1));
        let took = started.elapsed();
        let _ = stop_tx.send(());
        t.join().unwrap();

        assert!(got.is_err(), "a silent relay was treated as an answer");
        assert!(
            took < Duration::from_secs(5),
            "a silent relay held the helper for {took:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A key file the test user owns is refused, so the helper cannot be pointed at one. Duplicated
    /// from `auth::keyfile`'s own tests on purpose: this is the assertion about *the helper*, and it
    /// should fail here if somebody ever adds a bypass to this binary.
    #[test]
    fn the_helper_will_not_read_a_key_file_the_user_owns() {
        let dir = std::env::temp_dir().join(format!("orbit-helper-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("unlock.pub");
        std::fs::write(&p, keyfile::render("rohi-s", None, &a_real_spki())).unwrap();
        let err = keyfile::load(&p).expect_err("a user-owned key file was accepted");
        assert!(matches!(err, keyfile::KeyFileError::Untrusted(_)), "{err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn a_real_spki() -> Vec<u8> {
        use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let kp =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
        let mut v: Vec<u8> = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
            0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
        ];
        v.extend_from_slice(kp.public_key().as_ref());
        v
    }
}
