//! The enrolled phone key on disk — and the ownership checks that make `UNLOCK_DESIGN.md` §3 real
//! rather than aspirational.
//!
//! §3 says the public key must live where the user's own processes cannot rewrite it, because
//! otherwise malware running as the user enrols its own key and property 1 — "the daemon is
//! untrusted transport" — is worth nothing. A sentence in a design document does not enforce that.
//! [`open_checked`] does, and it is the only way anything in this tree is allowed to read the key.
//!
//! ## What is checked, and why each one is necessary
//!
//! * **The file is owned by root** and is not group- or world-writable. The obvious check.
//! * **Every directory on the way to it** is owned by root and not group- or world-writable. Less
//!   obvious and just as necessary: a root-owned `0644` file inside a directory the user can write
//!   is a file the user can *replace*, with `rename(2)`, without ever needing to write the original.
//!   Checking only the file would have left the whole design defeated by `chmod g+w /etc/orbit`.
//! * **The file is not a symlink.** A symlink whose target happens to be root-owned would pass, so
//!   this is not strictly required — but only root can create a link in `/etc/orbit`, nobody has a
//!   reason to, and refusing is free. This module's job is to be suspicious.
//! * **The permissions are checked on the open file handle**, not on the path. `stat` then `open` is
//!   a different file every time somebody is trying; `open` then `fstat` is the same file by
//!   definition. This is the ordering that makes the check unracable rather than merely present.
//!
//! Every failure is a refusal. There is no degraded mode: a key file that cannot be trusted is
//! indistinguishable, from here, from an attack, and the fallback — the password — always works.
//!
//! ## The file format
//!
//! Line-based text, so `cat` is a complete debugging tool and the user can see what they are about
//! to `sudo cp` into `/etc`:
//!
//! ```text
//! # Orbit phone-unlock key. Installed by hand; see docs/UNLOCK_DESIGN.md.
//! user rohi-s
//! device SM-A176B
//! key MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE...
//! ```
//!
//! **An unrecognised directive is an error, not something to ignore.** That is the wrong trade in
//! most parsers and the right one here: a typo in an authentication file should stop the file being
//! used, and a future field added by a newer `orbitctl` should stop an older helper from guessing.
//!
//! `user` is **required**, and the helper refuses when it does not match the account being
//! authenticated. One key file per machine would otherwise unlock *any* account on it, which is not
//! what enrolling one phone for one user means.

use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use base64::Engine as _;

/// Where the verifier reads the key from. Not configurable by environment variable, deliberately:
/// an env override of the key path is a hole exactly the shape of the one §3 closes, and the helper
/// runs with an environment PAM composed rather than one the user controls. The helper takes a
/// `--key` argument for testing instead, and the checks below apply to whatever path it is given.
pub const INSTALLED_PATH: &str = "/etc/orbit/unlock.pub";

/// Largest key file that will be read. A key file is a few hundred bytes; anything past this is a
/// mistake or an attempt to make the verifier allocate.
const MAX_LEN: u64 = 8 * 1024;

/// A successfully read and parsed enrolment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enrolment {
    /// The account this key may unlock.
    pub user: String,
    /// The phone it came from, for messages only. Never trusted for anything.
    pub device: Option<String>,
    /// X.509 `SubjectPublicKeyInfo`, exactly as Android's keystore produced it. Not reformatted:
    /// `auth::unlock::verify` takes this form, and a conversion here would be a place for a bug to
    /// hide in code whose whole job is to be suspicious.
    pub spki: Vec<u8>,
}

/// Why the key file was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyFileError {
    /// No key has been installed. Distinct from every other variant because it is the ordinary
    /// state of a machine that has not been set up, not a sign of anything wrong.
    Missing,
    /// Present but not something the verifier will trust. The string names the exact problem,
    /// because the fix is always a specific `chown` or `chmod` and guessing wastes the user's time.
    Untrusted(String),
    Unreadable(String),
    Malformed(String),
}

impl KeyFileError {
    pub fn as_str(&self) -> String {
        match self {
            Self::Missing => format!(
                "no phone key is enrolled — {INSTALLED_PATH} does not exist. \
                 Run `orbitctl unlock enroll`."
            ),
            Self::Untrusted(why) => format!("the enrolled key file cannot be trusted: {why}"),
            Self::Unreadable(why) => format!("the enrolled key file could not be read: {why}"),
            Self::Malformed(why) => format!("the enrolled key file is not valid: {why}"),
        }
    }

    /// A short machine-readable tag, for `orbitctl unlock status` and the plugin snapshot.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Untrusted(_) => "untrusted",
            Self::Unreadable(_) => "unreadable",
            Self::Malformed(_) => "malformed",
        }
    }
}

pub fn installed_path() -> PathBuf {
    PathBuf::from(INSTALLED_PATH)
}

/// Whether ownership checks in this process mean anything at all.
///
/// **Found on the real machine, not reasoned out.** `orbit-daemon.service` sets
/// `ProtectKernelTunables=yes`, and for a *user* unit systemd implements that with a user
/// namespace — so inside the daemon, every root-owned file reports uid `65534` (the overflow uid)
/// and `/etc/orbit/unlock.pub` looks untrusted no matter how correctly it is installed. The first
/// version of this module refused it on those grounds and the daemon logged
/// `/ is owned by uid 65534 rather than root`, which is true inside the namespace and false
/// everywhere else.
///
/// This does not weaken anything: the process whose opinion counts is `orbit-unlock-helper`, which
/// PAM runs outside any such namespace, and which does the real check. What it fixes is honesty —
/// a process that cannot see ownership should say so rather than reporting a verdict it is not in a
/// position to reach.
///
/// The test is `/`, which is root-owned on every Linux system there has ever been. If this process
/// does not see that, it is not seeing real uids.
pub fn ownership_checks_are_meaningful() -> bool {
    std::fs::metadata("/").map(|m| m.uid() == 0).unwrap_or(false)
}

/// Refuse unless every directory on the way to `path` is root-owned and not group- or
/// world-writable.
///
/// Separate from [`handle_is_root_only`] so each half can be tested on its own: a test running as
/// an ordinary user cannot create a root-owned directory, so the composition in [`open_checked`]
/// can only ever be exercised against directories that already exist. Both halves are called on
/// every real read, in this order.
pub fn ancestors_are_root_only(path: &Path) -> Result<(), KeyFileError> {
    // A writable directory anywhere above the file means the file can be replaced wholesale with
    // `rename(2)`, so its own mode proves nothing. Checking only the file would have left the whole
    // design defeated by `chmod g+w /etc/orbit`.
    //
    // Walked outermost first so the message names the *biggest* problem: `/etc` being
    // group-writable matters more than `/etc/orbit` being so, and reporting the inner one would
    // send someone to fix the smaller half.
    let dirs: Vec<&Path> = path.ancestors().skip(1).collect();
    for dir in dirs.into_iter().rev() {
        let md = match std::fs::metadata(dir) {
            Ok(m) => m,
            // A missing parent is not a trust failure, it is an un-installed key. The open in
            // `open_checked` reports `Missing`.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(KeyFileError::Unreadable(format!("{} — {e}", dir.display()))),
        };
        if !md.is_dir() {
            return Err(KeyFileError::Untrusted(format!(
                "{} is on the path to the key file but is not a directory",
                dir.display()
            )));
        }
        if md.uid() != 0 {
            return Err(KeyFileError::Untrusted(format!(
                "{} is owned by uid {} rather than root, so the key file inside it could be \
                 replaced without ever being written to",
                dir.display(),
                md.uid()
            )));
        }
        if md.mode() & 0o022 != 0 {
            return Err(KeyFileError::Untrusted(format!(
                "{} is mode {:04o} — group- or world-writable, so the key file inside it could be \
                 replaced without ever being written to",
                dir.display(),
                md.mode() & 0o7777
            )));
        }
    }
    Ok(())
}

/// Refuse unless the **open file** is a root-owned regular file that nobody but root can write.
///
/// Takes the handle rather than the path on purpose. `stat` then `open` is a different file every
/// time somebody is trying; `open` then `fstat` is the same file by definition, and that ordering is
/// what makes this check unracable rather than merely present.
pub fn handle_is_root_only(f: &std::fs::File, path: &Path) -> Result<(), KeyFileError> {
    let md = f.metadata().map_err(|e| KeyFileError::Unreadable(format!("{e}")))?;
    if !md.is_file() {
        return Err(KeyFileError::Untrusted(format!("{} is not a regular file", path.display())));
    }
    if md.uid() != 0 {
        return Err(KeyFileError::Untrusted(format!(
            "{} is owned by uid {} rather than root. A key the user's own processes can rewrite is \
             a key malware can replace with its own, which is the whole thing this design exists \
             to prevent (UNLOCK_DESIGN.md §3)",
            path.display(),
            md.uid()
        )));
    }
    if md.mode() & 0o022 != 0 {
        return Err(KeyFileError::Untrusted(format!(
            "{} is mode {:04o} — group- or world-writable. It must be 0644 or stricter",
            path.display(),
            md.mode() & 0o7777
        )));
    }
    if md.len() > MAX_LEN {
        return Err(KeyFileError::Malformed(format!(
            "{} is {} bytes; a key file is a few hundred",
            path.display(),
            md.len()
        )));
    }
    Ok(())
}

/// Open the key file and refuse unless nothing but root could have written it.
///
/// Returns the open handle rather than the bytes so the caller reads from the *same* file that was
/// checked.
pub fn open_checked(path: &Path) -> Result<std::fs::File, KeyFileError> {
    ancestors_are_root_only(path)?;

    // The one check that has to look at the path rather than the handle, because
    // `symlink_metadata` is the only thing that does not follow. A link whose target happened to be
    // root-owned would pass the handle check, so this is not strictly required — but only root can
    // create a link in `/etc/orbit`, nobody has a reason to, and refusing is free.
    match std::fs::symlink_metadata(path) {
        Ok(md) if md.file_type().is_symlink() => {
            return Err(KeyFileError::Untrusted(format!(
                "{} is a symbolic link; the key file must be a real file",
                path.display()
            )))
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(KeyFileError::Missing),
        Err(e) => return Err(KeyFileError::Unreadable(format!("{e}"))),
    }

    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(KeyFileError::Missing),
        Err(e) => return Err(KeyFileError::Unreadable(format!("{e}"))),
    };
    handle_is_root_only(&f, path)?;
    Ok(f)
}

/// Read and parse the installed key, refusing anything that fails [`open_checked`].
pub fn load(path: &Path) -> Result<Enrolment, KeyFileError> {
    let f = open_checked(path)?;
    let mut text = String::new();
    // Bounded read as well as the length check above: the metadata length of a file being appended
    // to while it is read is not a promise about how much comes out of it.
    f.take(MAX_LEN)
        .read_to_string(&mut text)
        .map_err(|e| KeyFileError::Unreadable(format!("{e}")))?;
    parse(&text)
}

/// Read and parse **without** the ownership checks.
///
/// For exactly one purpose: answering "is there a key here at all, and does it parse?" — which is
/// what `plugin::unlock` needs in order to avoid raising a prompt on the phone that could never
/// lead to an unlock. It is **not** a trust decision and nothing may treat it as one; the daemon is
/// untrusted transport (`UNLOCK_DESIGN.md` property 1) and, per
/// [`ownership_checks_are_meaningful`], is not even in a position to make the check.
///
/// Named so that a call site claiming otherwise reads wrong.
pub fn load_untrusted(path: &Path) -> Result<Enrolment, KeyFileError> {
    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(KeyFileError::Missing),
        Err(e) => return Err(KeyFileError::Unreadable(format!("{e}"))),
    };
    let mut text = String::new();
    f.take(MAX_LEN)
        .read_to_string(&mut text)
        .map_err(|e| KeyFileError::Unreadable(format!("{e}")))?;
    parse(&text)
}

/// Parse the text form. Separated from the filesystem so the format can be tested without needing
/// a root-owned file, and so the permission checks can be tested without needing a valid key.
pub fn parse(text: &str) -> Result<Enrolment, KeyFileError> {
    let mut user: Option<String> = None;
    let mut device: Option<String> = None;
    let mut key: Option<Vec<u8>> = None;

    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (directive, value) = match line.split_once(char::is_whitespace) {
            Some((d, v)) => (d, v.trim()),
            None => {
                return Err(KeyFileError::Malformed(format!(
                    "line {}: `{line}` has a directive and no value",
                    n + 1
                )))
            }
        };
        // One occurrence each. A second `key` line silently winning over the first is precisely the
        // kind of ambiguity an attacker appends.
        let once = |already: bool| -> Result<(), KeyFileError> {
            if already {
                return Err(KeyFileError::Malformed(format!(
                    "line {}: `{directive}` appears more than once",
                    n + 1
                )));
            }
            Ok(())
        };
        match directive {
            "user" => {
                once(user.is_some())?;
                if value.is_empty() {
                    return Err(KeyFileError::Malformed("the `user` line is empty".into()));
                }
                user = Some(value.to_string());
            }
            "device" => {
                once(device.is_some())?;
                device = Some(value.to_string());
            }
            "key" => {
                once(key.is_some())?;
                let der = base64::engine::general_purpose::STANDARD
                    .decode(value)
                    .map_err(|e| {
                        KeyFileError::Malformed(format!("line {}: the key is not base64 — {e}", n + 1))
                    })?;
                // Pinned here as well as at verification time, so a wrong-curve key is refused when
                // it is read rather than producing "the phone's signature did not verify" later —
                // which reads exactly like an attack and would send someone hunting the wrong bug.
                if crate::auth::unlock::raw_point_from_spki(&der).is_none() {
                    return Err(KeyFileError::Malformed(format!(
                        "line {}: the key is not an uncompressed P-256 SubjectPublicKeyInfo \
                         ({} bytes)",
                        n + 1,
                        der.len()
                    )));
                }
                key = Some(der);
            }
            other => {
                // Deliberately strict. See the module note.
                return Err(KeyFileError::Malformed(format!(
                    "line {}: `{other}` is not a directive this version understands, so the file is \
                     refused rather than half-read",
                    n + 1
                )));
            }
        }
    }

    let Some(user) = user else {
        return Err(KeyFileError::Malformed(
            "there is no `user` line, so there is nothing saying which account this key may unlock"
                .into(),
        ));
    };
    let Some(spki) = key else {
        return Err(KeyFileError::Malformed("there is no `key` line".into()));
    };
    Ok(Enrolment { user, device, spki })
}

/// The text to write, in the form [`parse`] reads.
///
/// Here rather than in `orbitctl` so the writer and the reader can never drift: a staging file that
/// the helper refuses to parse is a bug that only shows up at a lock screen.
pub fn render(user: &str, device: Option<&str>, spki: &[u8]) -> String {
    let mut s = String::new();
    s.push_str(
        "# Orbit phone-unlock key — an X.509 SubjectPublicKeyInfo for a P-256 key whose private\n\
         # half lives in the phone's hardware keystore and cannot leave it.\n\
         #\n\
         # This file must be root-owned and not group- or world-writable, in a directory that is\n\
         # the same, or the verifier refuses it. See docs/UNLOCK_DESIGN.md §3 for why.\n",
    );
    s.push_str(&format!("user {user}\n"));
    if let Some(d) = device {
        // Newlines out: a device name comes off the wire from the phone, and a name containing one
        // would otherwise inject a directive into a file that is about to be installed as root.
        let clean: String = d.chars().filter(|c| *c != '\n' && *c != '\r').collect();
        if !clean.trim().is_empty() {
            s.push_str(&format!("device {}\n", clean.trim()));
        }
    }
    s.push_str(&format!(
        "key {}\n",
        base64::engine::general_purpose::STANDARD.encode(spki)
    ));
    s
}

/// What `orbitctl unlock status` and the plugin's probe report about the installed key.
///
/// The same function both of them call, so status describes what the helper would actually decide
/// rather than a second implementation of the same rules that agrees until it does not.
pub fn describe(path: &Path) -> serde_json::Value {
    // Presence comes from the filesystem, not from which error came back. The first version
    // inferred it from the error variant and reported "PRESENT BUT REFUSED" for a file that did not
    // exist, because a refusal higher up the path pre-empted the `Missing`.
    let present = std::fs::symlink_metadata(path).is_ok();
    let can_judge = ownership_checks_are_meaningful();
    // The full check when this process can actually see uids; parse-only when it cannot, so it
    // reports what it knows instead of a verdict it is not entitled to.
    let read = if can_judge { load(path) } else { load_untrusted(path) };
    match read {
        Ok(e) => serde_json::json!({
            "path": path.display().to_string(),
            "enrolled": true,
            "trusted": can_judge,
            "trust_checked_here": can_judge,
            "user": e.user,
            "device": e.device,
            "key_bytes": e.spki.len(),
            "note": if can_judge { serde_json::Value::Null } else { serde_json::json!(
                "this process is in a user namespace where root-owned files report uid 65534, so \
                 it cannot check the ownership that UNLOCK_DESIGN.md §3 requires. \
                 `orbitctl unlock status` checks it, and orbit-unlock-helper — the only opinion \
                 that decides anything — checks it at every attempt."
            ) },
        }),
        Err(err) => serde_json::json!({
            "path": path.display().to_string(),
            "enrolled": present,
            "trusted": false,
            "trust_checked_here": can_judge,
            "problem": err.tag(),
            "detail": err.as_str(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

    /// The SPKI wrapper Android would produce, around a real P-256 point.
    fn a_real_key() -> Vec<u8> {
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

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("orbit-keyfile-test-{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    // ── the checks that make §3 real ────────────────────────────────────────────────────────────
    //
    // A test running as an ordinary user cannot create a root-owned file or a root-owned directory,
    // so the two halves are exercised separately and the composition is checked against paths that
    // already exist on the machine. Being honest about that is better than a test that only appears
    // to cover the case.

    /// **The check the whole design rests on.** A key file the invoking user owns is refused, even
    /// though it parses perfectly and would verify signatures correctly. Getting this wrong is not a
    /// broken feature, it is malware being able to enrol its own phone.
    #[test]
    fn a_key_file_owned_by_the_user_is_refused() {
        let dir = scratch("user-owned");
        let p = dir.join("unlock.pub");
        std::fs::write(&p, render("someone", None, &a_real_key())).unwrap();
        let f = std::fs::File::open(&p).unwrap();
        let err = handle_is_root_only(&f, &p).expect_err("a user-owned key file was accepted");
        assert!(matches!(err, KeyFileError::Untrusted(_)), "expected Untrusted, got {err:?}");
        // And the reason has to be actionable, not merely "refused".
        assert!(err.as_str().contains("owned by uid"), "unhelpful: {}", err.as_str());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A root-owned file the *group* can write is refused too. `0664` on a file in a group the user
    /// is in is as good as owning it, and it is the mode a careless `install` produces.
    #[test]
    fn a_group_or_world_writable_file_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        for mode in [0o666u32, 0o664, 0o622] {
            let dir = scratch(&format!("mode-{mode:o}"));
            let p = dir.join("unlock.pub");
            std::fs::write(&p, render("someone", None, &a_real_key())).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            let f = std::fs::File::open(&p).unwrap();
            // Owned by the test user, so the uid check fires first — which is itself the point:
            // there is no ordering in which a writable file gets through. Assert the mode check
            // directly by asking about the bits the function asks about.
            let md = f.metadata().unwrap();
            assert_ne!(md.mode() & 0o022, 0, "the test did not actually set a writable mode");
            assert!(handle_is_root_only(&f, &p).is_err(), "mode {mode:o} was accepted");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The ancestor check, exercised for real: `/tmp` is root-owned and `1777`, so a key file put
    /// anywhere under it can be swapped by `rename(2)` without the file itself ever being written.
    /// The refusal must name the *directory*, and must happen even when the file does not exist —
    /// there is nothing to look at yet and the answer is already no.
    #[test]
    fn a_writable_directory_on_the_path_is_refused_before_the_file_is_looked_at() {
        let dir = scratch("writable-dir");
        let p = dir.join("does-not-exist.pub");
        let err = load(&p).expect_err("a world-writable directory on the path was accepted");
        match &err {
            KeyFileError::Untrusted(why) => {
                assert!(
                    why.contains("replaced without ever being written to"),
                    "the reason should explain the rename attack: {why}"
                );
                assert!(why.contains("/tmp") || why.contains(&dir.display().to_string()),
                        "the reason should name the directory: {why}");
            }
            other => panic!("expected Untrusted, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A missing file under a *trusted* directory is `Missing`, not `Untrusted` — an un-enrolled
    /// machine is the ordinary state and must not be reported as though something were wrong.
    ///
    /// `/etc` is used as the trusted directory because it is root-owned and `0755` on every machine
    /// this runs on, and no test can create such a directory without root.
    #[test]
    fn a_missing_file_under_a_root_owned_directory_reads_as_not_enrolled() {
        let p = Path::new("/etc/orbit-unlock-test-no-such-file.pub");
        assert_eq!(load(p), Err(KeyFileError::Missing));
    }

    /// The accept side of the trust checks, which cannot be tested with a file the test creates
    /// because a test cannot create a root-owned one.
    ///
    /// `/etc/passwd` is root-owned, `0644`, a real file, under root-owned directories — so it passes
    /// every trust check and then fails to *parse*, which is exactly the boundary being asserted. If
    /// this ever comes back `Untrusted`, the checks have become stricter than the design and the
    /// real `/etc/orbit/unlock.pub` would be refused too.
    #[test]
    fn a_root_owned_mode_644_file_passes_the_trust_checks_and_then_fails_to_parse() {
        let err = load(Path::new("/etc/passwd")).expect_err("/etc/passwd is not a key file");
        assert!(
            matches!(err, KeyFileError::Malformed(_)),
            "the trust checks rejected a root-owned 0644 file: {err:?}"
        );
    }

    #[test]
    fn a_symlink_is_refused() {
        let dir = scratch("symlink");
        let target = dir.join("real.pub");
        std::fs::write(&target, render("someone", None, &a_real_key())).unwrap();
        let l = dir.join("link.pub");
        std::os::unix::fs::symlink(&target, &l).unwrap();
        // `open_checked` refuses the directory first here, so the symlink check is asserted for what
        // it is: a path-level check that does not follow the link.
        assert!(std::fs::symlink_metadata(&l).unwrap().file_type().is_symlink());
        let err = open_checked(&l).expect_err("a symlink was accepted");
        assert!(matches!(err, KeyFileError::Untrusted(_)), "{err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The composition, in the order that matters: ancestors, then the symlink, then the handle. A
    /// refusal at any step is a refusal, and no step can be skipped by making an earlier one pass.
    #[test]
    fn the_real_installed_path_is_only_ever_accepted_or_refused_never_half_read() {
        // Whatever this machine currently has at the installed path, the answer is one of the four
        // named outcomes and never a panic or a partially-populated enrolment.
        match load(&installed_path()) {
            Ok(e) => {
                assert!(!e.user.is_empty());
                assert!(crate::auth::unlock::raw_point_from_spki(&e.spki).is_some());
            }
            Err(e) => {
                assert!(!e.as_str().is_empty());
                assert!(!e.tag().is_empty());
            }
        }
    }

    // ── the format ──────────────────────────────────────────────────────────────────────────────

    #[test]
    fn a_rendered_file_round_trips() {
        let spki = a_real_key();
        let text = render("rohi-s", Some("SM-A176B"), &spki);
        let e = parse(&text).expect("what render wrote, parse must read");
        assert_eq!(e.user, "rohi-s");
        assert_eq!(e.device.as_deref(), Some("SM-A176B"));
        assert_eq!(e.spki, spki);
    }

    #[test]
    fn a_file_with_no_user_line_is_refused() {
        let text = format!(
            "key {}\n",
            base64::engine::general_purpose::STANDARD.encode(a_real_key())
        );
        let err = parse(&text).expect_err("a key with no user was accepted");
        assert!(err.as_str().contains("which account"), "{}", err.as_str());
    }

    #[test]
    fn an_unknown_directive_refuses_the_whole_file() {
        let mut text = render("rohi-s", None, &a_real_key());
        text.push_str("allow_any_user yes\n");
        assert!(
            matches!(parse(&text), Err(KeyFileError::Malformed(_))),
            "an unknown directive was ignored instead of refusing the file"
        );
    }

    /// A second `key` line must not silently win. This is the shape of an append attack on a file
    /// somebody can add to but not rewrite.
    #[test]
    fn a_repeated_directive_is_refused() {
        let mut text = render("rohi-s", None, &a_real_key());
        text.push_str(&format!(
            "key {}\n",
            base64::engine::general_purpose::STANDARD.encode(a_real_key())
        ));
        assert!(matches!(parse(&text), Err(KeyFileError::Malformed(_))));

        let mut two_users = render("rohi-s", None, &a_real_key());
        two_users.push_str("user root\n");
        assert!(matches!(parse(&two_users), Err(KeyFileError::Malformed(_))));
    }

    #[test]
    fn a_wrong_curve_key_is_refused_at_read_time_not_at_verify_time() {
        let mut spki = a_real_key();
        spki[10] ^= 0xff; // break the curve OID
        let text = render("rohi-s", None, &spki);
        let err = parse(&text).expect_err("a foreign-curve key was accepted");
        assert!(err.as_str().contains("P-256"), "{}", err.as_str());
    }

    #[test]
    fn garbage_is_refused_rather_than_panicking() {
        assert!(parse("").is_err());
        assert!(parse("key not-base64!!!\n").is_err());
        assert!(parse("user\n").is_err(), "a directive with no value must be refused");
        assert!(parse("key\n").is_err());
    }

    /// A device name off the wire cannot inject a directive into a file about to be installed as
    /// root. The phone chooses this string, so it is untrusted input to a file format.
    #[test]
    fn a_device_name_cannot_inject_a_line() {
        let text = render("rohi-s", Some("evil\nuser root"), &a_real_key());
        let e = parse(&text).expect("the injected newline should have been stripped, not refused");
        assert_eq!(e.user, "rohi-s", "a device name rewrote the user line");
        assert!(!text.contains("\nuser root"), "the newline survived: {text}");
    }
}
