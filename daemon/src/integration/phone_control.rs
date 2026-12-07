//! Control the phone from the laptop, over ADB.
//!
//! ## Why this goes through ADB and not the companion app
//!
//! Injecting input on Android needs `INJECT_EVENTS`, a signature-level permission no third-party app can
//! hold. This is not an oversight in the app — it is the rule, and it is why *every* tool that does this
//! works the same way. scrcpy pushes a server to the device and runs it as the `shell` user via ADB,
//! because the shell user has the privilege the app cannot get.
//!
//! So the laptop drives ADB directly. Nothing needs installing on the phone, and USB debugging is already
//! required to develop against it.
//!
//! ## Two paths, and why both exist
//!
//! The obvious way to send an event is `adb shell input tap X Y`. That was the original implementation and
//! it is slow for a structural reason: `/system/bin/input` starts a whole JVM, injects one event and exits,
//! and a fresh `adb shell` connection is set up around it. **Measured 82 ms per event** on this device.
//! Fine for one tap, unusable for typing a password or dragging anything.
//!
//! So the JVM stops being per-event. `tools/inputserver/` builds a small dex that does the injection and
//! then *stays running*, reading one command per line from its stdin; the daemon keeps a single
//! `adb shell app_process` alive and writes to it. One connection and one JVM for the whole session.
//! **Measured 3.5 ms per event through the daemon, including waiting for the phone to confirm it** — a 23x
//! improvement, and the difference between a remote you can type on and one you fight. This is how scrcpy
//! does it, and it is why scrcpy feels like a remote desktop and `adb shell input` does not.
//!
//! Raw `/dev/input/event*` writes would be cheaper still and are a dead end on this device: `shell` is in
//! the `input` group, but SELinux does not permit the shell domain to open the touchscreen node.
//!
//! The slow path is kept and is not vestigial. The dex can be missing, the framework can move the hidden
//! API, a locked-down build can refuse `app_process` — none of which is the user's fault, and a control
//! surface that works slowly beats one that is fast only when it works. Every event therefore tries the
//! resident server first and falls back per event, with the reason recorded in `status()` so "it is still
//! slow" is diagnosable instead of merely annoying.
//!
//! Falling back must stay *per event*, and twice it did not. Both bugs read as "the injector is broken"
//! and both were really the fast path refusing to come back:
//!
//! * A session that the phone had already torn down — the normal outcome of an unplug, since the adb
//!   client exits with the transport and this side only finds out on the next write — was diagnosed and
//!   then abandoned for the call. `Resident::run` now replaces it and resends, which it can do safely only
//!   for a write that failed with the pipe already closed; see `Fault::Stale`.
//! * Six consecutive failed starts abandoned the fast path for the daemon's whole life. See
//!   `BACKOFF_MAX`, which is now a retry interval rather than a wall.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// Friendly names for the keycodes worth having by name.
///
/// A table rather than passing raw numbers through, because `orbitctl phone key 4` is unreadable and
/// getting the number wrong presses something unexpected on someone's phone.
const KEYS: &[(&str, u16)] = &[
    ("back", 4),
    ("home", 3),
    ("recents", 187),
    ("power", 26),
    ("wake", 224),
    ("sleep", 223),
    ("enter", 66),
    ("tab", 61),
    ("del", 67),
    ("backspace", 67),
    ("escape", 111),
    ("up", 19),
    ("down", 20),
    ("left", 21),
    ("right", 22),
    ("volup", 24),
    ("voldown", 25),
    ("mute", 164),
    ("play", 85),
    ("next", 87),
    ("previous", 88),
    ("search", 84),
    ("menu", 82),
    ("camera", 27),
    ("call", 5),
    ("endcall", 6),
    ("notifications", 83),
    ("screenshot", 120),
];

/// Resolve a key name or number to a keycode.
pub fn keycode_for(name: &str) -> Result<u16, String> {
    let lower = name.trim().to_lowercase();
    if let Some((_, code)) = KEYS.iter().find(|(n, _)| *n == lower) {
        return Ok(*code);
    }
    if let Ok(n) = lower.parse::<u16>() {
        return Ok(n);
    }
    // Names the caller might reasonably expect, listed rather than guessed at: pressing the wrong key on
    // someone's phone is not a recoverable mistake.
    let mut names: Vec<&str> = KEYS.iter().map(|(n, _)| *n).collect();
    names.sort_unstable();
    Err(format!(
        "unknown key '{name}'. Known names: {}. A raw Android keycode also works.",
        names.join(", ")
    ))
}

/// Escape text for `input text`.
///
/// `input text` splits on spaces, so a space has to be sent as `%s` — without this, "hello world" types
/// only "hello". The rest are characters the device shell would otherwise interpret.
///
/// A newline is the one that mattered: `adb shell <args>` joins the arguments and hands the result to the
/// device's `sh -c`, so an unescaped newline ended the `input text` command and ran everything after it as
/// a second command, as the `shell` user. The test asserting "shell metacharacters cannot run anything"
/// passed while a raw newline walked straight through.
pub fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            ' ' => out.push_str("%s"),
            // A literal percent has to be escaped or it is read as the start of an escape like `%s`.
            '%' => out.push_str("\\%"),
            // Newline and carriage return end a shell command. Replaced rather than escaped, because
            // `input text` cannot type a newline anyway and a stray backslash-newline is worse than a
            // space.
            '\n' | '\r' => out.push_str("%s"),
            '\'' => out.push_str("\\'"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '&' | '|' | ';' | '<' | '>' | '(' | ')' | '$' | '`' | '*' | '?' | '[' | ']' | '#'
            | '~' | '!' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// The resident input server: one JVM on the phone for the whole session.
///
/// Its own module because it is a separate concern with its own failure modes, and because everything in
/// it is private to this file — no caller should be able to reach past `PhoneControl` and drive the phone
/// without the fallback.
///
/// ## Process lifetime
///
/// A resident process on someone's phone that outlives the daemon is a leak, noticed weeks later as a
/// stuck `app_process` eating battery. Three layers, because the interesting failures are the ones where
/// the daemon does not get to run cleanup code:
///
/// 1. `kill_on_drop(true)` plus an explicit `start_kill` in `Drop`, so an ordinary drop tears it down.
/// 2. The server exits on stdin EOF. When the local adb client dies — *including* `SIGKILL`, where no
///    Rust destructor runs — adbd closes the device-side stdin and the JVM exits. Measured at under one
///    second on this device.
/// 3. A `pkill -f` before every start. That covers the one case adbd cannot learn about: USB physically
///    unplugged with the daemon killed, where the phone-side process would otherwise sit until reboot.
mod resident {
    use std::path::PathBuf;
    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::process::{Child, ChildStdin, ChildStdout, Command};
    use tokio::sync::Mutex;

    /// Where the dex goes on the phone. `/data/local/tmp` is the one directory the `shell` user can both
    /// write to and execute from, which is why scrcpy uses it too.
    pub const DEVICE_DEX: &str = "/data/local/tmp/orbit-input.dex";

    /// The entry point, and also the `pkill -f` pattern. Distinctive enough that it cannot match anything
    /// else on the phone.
    pub const MAIN_CLASS: &str = "dev.orbit.inputserver.OrbitInput";

    /// What the server prints on stdout once it has found the hidden injector and is ready for commands.
    const READY: &str = "orbit-input ready";

    /// The reply to `ping`, and the only thing the server ever says after `READY`.
    const PONG: &str = "pong";

    /// How long to wait for `READY`. Measured at 390 ms warm and 940 ms after a push (see `ensure_dex`),
    /// but a first-boot dex verification on a cold or busy phone is far slower, and timing that out would
    /// disable the fast path for a full backoff period for no reason.
    const START_TIMEOUT: Duration = Duration::from_secs(20);

    /// Slack added to a command's own expected duration before the session is declared dead. Generous
    /// against a measured 3.5 ms round trip: the cost of being wrong here is dropping to a 23x slower
    /// path, so this only triggers on a session that is genuinely gone.
    const ACK_SLACK: Duration = Duration::from_secs(4);

    /// First backoff after a failed start, doubling to `BACKOFF_MAX`.
    ///
    /// Without a backoff, a phone that cannot run the server pays a full failed start — hash check, pkill,
    /// spawn, timeout — *before every single event*, which is far worse than simply using the slow path.
    const BACKOFF_START: Duration = Duration::from_secs(2);

    /// The interval the backoff settles on — and it never stops retrying.
    ///
    /// There used to be a count of consecutive failures (six) after which the fast path was abandoned
    /// until the serial changed or `forget()` ran. That was the bug this file was carrying. Six failed
    /// starts is nothing: `build.sh` rewriting the dex, an `adb` server restart, one USB re-enumeration,
    /// or simply someone running `orbitctl phone status` six times while the phone is briefly unreachable
    /// — and `status()`'s probe is the one caller with no slow path to fall back on, so it charged the
    /// counter without ever resetting it. Reproduced by making the dex unreadable for six starts:
    /// afterwards the fast path never came back, and 60 further events all cost 82 ms with the dex
    /// readable again the whole time. The diagnostic someone runs *because* input feels slow was what
    /// made it permanently slow.
    ///
    /// So the ceiling is an interval rather than a wall. A build that genuinely will never run
    /// `app_process` now pays one failed start a minute — a dex read, one `adb shell sha256sum` (52 ms)
    /// and a spawn — which is what the backoff exists to bound, and cheap against every event paying
    /// 82 ms for the rest of the daemon's life.
    pub const BACKOFF_MAX: Duration = Duration::from_secs(60);

    /// What went wrong with one command.
    enum Fault {
        /// The pipe was already closed when we wrote, so the phone-side process was gone before this
        /// command could reach it. The session has to be replaced, and — unlike `Gone` — the command can
        /// safely be sent again on the replacement, because nothing on the phone ever saw it.
        Stale(String),
        /// The session is unusable and must be dropped, and the command may already have been acted on.
        Gone(String),
        /// The server is alive; this command was malformed and never left the laptop.
        Rejected(String),
    }

    /// Where the dex is on this laptop.
    ///
    /// Same shape as `stream::pipeline::viewer_script` and the voice sidecar in `main.rs`: an env
    /// override, then the path inside the checkout. Consistent with them on purpose — one place to look
    /// when a tool is not found, and one variable to set for a non-standard layout.
    pub fn dex_path() -> PathBuf {
        std::env::var_os("ORBIT_INPUT_DEX")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(
                    "Documents/Arduino/HomeAutoMay-20260603T132205Z-3-001/HomeAutoMay/tools/inputserver/orbit-input.dex",
                )
            })
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(bytes))
    }

    /// Is the dex already on the phone the one we have here?
    ///
    /// `remote` is a raw `sha256sum` line, which is `"<hex>  <path>"` on success and an error on stderr
    /// with empty stdout when the file is absent. Split out as a pure function because getting it wrong
    /// is silent in both directions: too eager and every start pays the push penalty below, too lax and
    /// the phone runs a stale server after every rebuild — which presents as a `READY` banner from code
    /// that no longer exists.
    pub fn dex_is_current(local_sha: &str, remote: &str) -> bool {
        let Some(theirs) = remote.split_whitespace().next() else {
            return false;
        };
        theirs.len() == 64
            && theirs.len() == local_sha.len()
            && theirs.eq_ignore_ascii_case(local_sha)
    }

    /// Put the dex on the phone if what is there is not what we have.
    ///
    /// The hash check costs one `adb shell` (**52 ms**), and the push itself is only 23 ms, so this looks
    /// like a pessimisation. It is not: the cost of pushing is not the transfer, it is that a changed dex
    /// invalidates ART's verification artifacts, and the *next* `app_process` start then takes **940 ms
    /// instead of 390 ms**. Skipping the push when nothing changed saves ~500 ms of startup on every
    /// reconnect, which is the common case — the phone is unplugged and replugged, the dex has not moved.
    async fn ensure_dex(serial: &str) -> Result<(), String> {
        let local = dex_path();
        let bytes = tokio::fs::read(&local).await.map_err(|e| {
            format!(
                "cannot read {}: {e}. Build it with tools/inputserver/build.sh, or point \
                 ORBIT_INPUT_DEX at it; until then input goes the slow way, one JVM per event.",
                local.display()
            )
        })?;
        let want = sha256_hex(&bytes);

        let probe = Command::new("adb")
            .args(["-s", serial, "shell", "sha256sum", DEVICE_DEX])
            .output()
            .await
            .map_err(|e| format!("adb is not available: {e}"))?;
        if dex_is_current(&want, &String::from_utf8_lossy(&probe.stdout)) {
            return Ok(());
        }

        let out = Command::new("adb")
            .args(["-s", serial, "push"])
            .arg(&local)
            .arg(DEVICE_DEX)
            .output()
            .await
            .map_err(|e| format!("adb push failed: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "could not push the input server: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        tracing::info!(dex = %local.display(), "pushed the phone input server");
        Ok(())
    }

    /// One running server and the pipes to it.
    struct Session {
        child: Child,
        stdin: ChildStdin,
        stdout: tokio::io::Lines<BufReader<ChildStdout>>,
        /// The device this session is bound to. A different serial is a different phone, and reusing the
        /// session would send taps to the wrong one.
        serial: String,
    }

    impl Session {
        async fn start(serial: &str) -> Result<Session, String> {
            ensure_dex(serial).await?;

            // Layer 3 of the lifetime story above. Best effort: a non-zero exit means there was nothing
            // to kill, which is the normal case.
            let _ = Command::new("adb")
                .args(["-s", serial, "shell", "pkill", "-f", MAIN_CLASS])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;

            // `-T` forbids a PTY. With one, the terminal layer echoes back everything written to stdin
            // and rewrites newlines, so the reply stream desyncs on the first command and every event
            // after it waits out its budget. stdin here is a pipe so adb would not allocate a PTY anyway;
            // saying so explicitly means that stays true if this is ever run from a terminal.
            let mut child = Command::new("adb")
                .args(["-s", serial, "shell", "-T", "--"])
                .arg(format!("CLASSPATH={DEVICE_DEX}"))
                .args(["app_process", "/", MAIN_CLASS])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                // Piped rather than discarded: the server reports a failure to reach the hidden
                // `InputManager` here, and that one line is the difference between "the fast path is off"
                // and knowing why. Drained by a task below so a full 64 KB pipe can never block the
                // server mid-injection, which is what `Stdio::null()` was protecting against.
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| format!("could not start the input server: {e}"))?;

            let stdin = child.stdin.take().ok_or("adb gave no stdin")?;
            let stdout = child.stdout.take().ok_or("adb gave no stdout")?;
            let mut stderr = child.stderr.take().ok_or("adb gave no stderr")?;
            let mut lines = BufReader::new(stdout).lines();

            // Waited for rather than assumed. Without the handshake the first tap would be written into a
            // pipe belonging to a process that had already exited, and the caller would see a timeout
            // several seconds later instead of the actual reason.
            //
            // Scanned for rather than matched on the first line: adb prints its own warnings on stdout,
            // and on a shell-protocol v1 connection the device's stderr is merged in here too. Requiring
            // line one to be `READY` would turn any of that into a permanent loss of the fast path.
            let deadline = Instant::now() + START_TIMEOUT;
            let ready = loop {
                match tokio::time::timeout_at(deadline.into(), lines.next_line()).await {
                    Err(_) => {
                        break Err(format!(
                            "the input server did not report ready within {}s",
                            START_TIMEOUT.as_secs()
                        ))
                    }
                    Ok(Err(e)) => break Err(format!("could not read from the input server: {e}")),
                    // The process exited. Its stderr says why, and it has already ended, so reading it to
                    // completion here cannot block for long.
                    Ok(Ok(None)) => {
                        let why = drain_stderr(&mut stderr).await;
                        break Err(if why.is_empty() {
                            "the input server exited immediately — app_process may be blocked on this \
                             build"
                                .into()
                        } else {
                            format!("the input server exited immediately: {why}")
                        });
                    }
                    Ok(Ok(Some(l))) => {
                        let l = l.trim().to_string();
                        if l == READY {
                            break Ok(l);
                        }
                        tracing::debug!(line = %l, "phone input server, before ready");
                    }
                }
            };
            ready?;

            // Only now, because before the handshake stderr is the failure report and is read inline.
            tokio::spawn(async move {
                let mut err = BufReader::new(stderr).lines();
                while let Ok(Some(l)) = err.next_line().await {
                    // Debug, not warn: the server logs a line per rejected command, and a caller
                    // repeatedly sending a bad keycode would otherwise flood the daemon's log.
                    tracing::debug!(line = %l, "phone input server stderr");
                }
            });

            Ok(Session {
                child,
                stdin,
                stdout: lines,
                serial: serial.to_string(),
            })
        }

        /// Send an optional command, then confirm the server is still there.
        ///
        /// `cmd` of `None` is a bare liveness probe, which is what `status()` uses.
        ///
        /// The confirmation is a `ping`, because the protocol deliberately does not acknowledge injection
        /// commands — an ack per event would double the round trips during a drag, and `up`/`move` are
        /// fire-and-forget by design. A trailing `ping` gets the guarantee back where it matters: the
        /// server reads its stdin one line at a time, so `pong` cannot arrive until the command before it
        /// has been handled. It costs one round trip (measured 1.1 ms; the whole tap-and-confirm is
        /// 3.5 ms) and it is what turns "the pipe accepted my bytes" into "the phone processed them".
        ///
        /// It does not prove the tap *landed* — an injection that throws is logged to the server's stderr
        /// and the loop continues, by design, so one bad line cannot end a session mid-gesture.
        async fn send(&mut self, cmd: Option<&str>, budget: Duration) -> Result<Duration, Fault> {
            let mut line = String::new();
            if let Some(cmd) = cmd {
                // A newline here would frame a *second* command on the wire, and the second command could
                // be anything — `key 26` turns the phone off. Callers build these from numbers, so this is
                // unreachable, and it is checked anyway because the shell-escaping path below had exactly
                // this bug.
                if cmd.contains('\n') || cmd.contains('\r') {
                    return Err(Fault::Rejected("command contains a line break".into()));
                }
                line.push_str(cmd);
                line.push('\n');
            }
            line.push_str("ping\n");

            let started = Instant::now();
            // One write for both lines. Two writes would let the phone start the gesture before the ping
            // is even queued, which is harmless but makes the measured latency meaningless.
            // `Stale`, not `Gone`, and the difference is what lets `run` resend this command instead of
            // spending it on the slow path. `EPIPE` here means the read end is closed, i.e. the local adb
            // client has already exited — and it cannot have forwarded anything after that. It cannot have
            // forwarded a *fragment* either: this is one small write into a 64 KiB pipe, so it is a single
            // syscall that either takes every byte or takes none, and a short write would need adb to be
            // stalled rather than dead. So nothing on the phone acted on this line, and resending it
            // cannot double a tap.
            self.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|e| Fault::Stale(format!("writing to the input server failed: {e}")))?;
            // The flush is `Gone` even though it looks like the same failure: the bytes are already in the
            // pipe by now, adb may well have delivered them, and resending a `key 26` that did land turns
            // one power-button press into two.
            self.stdin
                .flush()
                .await
                .map_err(|e| Fault::Gone(format!("flushing to the input server failed: {e}")))?;

            let deadline = started + budget;
            loop {
                match tokio::time::timeout_at(deadline.into(), self.stdout.next_line()).await {
                    // Fatal to the session, not just to this command: the reply may still be in flight,
                    // and keeping the session would pair it with the *next* command's ping and
                    // mis-attribute every event from then on.
                    Err(_) => return Err(Fault::Gone("the input server stopped replying".into())),
                    Ok(Err(e)) => return Err(Fault::Gone(format!("reading the reply failed: {e}"))),
                    Ok(Ok(None)) => return Err(Fault::Gone("the input server exited".into())),
                    Ok(Ok(Some(l))) => {
                        if l.trim() == PONG {
                            return Ok(started.elapsed());
                        }
                        tracing::debug!(line = %l.trim(), "phone input server said something else");
                    }
                }
            }
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            // Redundant with `kill_on_drop`, and kept because it is free and makes the intent legible:
            // the adb client dying is what makes adbd close the phone's stdin, which is what makes the
            // JVM exit.
            let _ = self.child.start_kill();
        }
    }

    /// Read a pipe to EOF, for reporting why a process died. Bounded in time as well as by EOF, because a
    /// hung `adb` would otherwise turn a failed start into a hang.
    async fn drain_stderr(stderr: &mut tokio::process::ChildStderr) -> String {
        let mut lines = BufReader::new(stderr).lines();
        let mut seen: Vec<String> = Vec::new();
        let read = async {
            while let Ok(Some(l)) = lines.next_line().await {
                let l = l.trim().to_string();
                if !l.is_empty() {
                    seen.push(l);
                }
                // Enough to identify the failure; a cold ART start can emit pages of verification chatter.
                if seen.len() >= 8 {
                    break;
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_millis(500), read).await;
        seen.join("; ")
    }

    /// When the next start attempt is allowed, and how many have failed in a row.
    #[derive(Default)]
    struct Gate {
        failures: u32,
        next_try: Option<Instant>,
    }

    impl Gate {
        /// Purely a question of time, deliberately. Any "and after N failures, never again" term here is
        /// unrecoverable in practice: nothing in the daemon's normal operation clears `failures`, so a
        /// cause that lasted a second outlived itself by hours. `backoff` already flattens to
        /// `BACKOFF_MAX`, which is the bound that branch was really after.
        fn blocked(&self) -> bool {
            self.next_try.is_some_and(|t| Instant::now() < t)
        }

        fn failed(&mut self) {
            self.failures += 1;
            self.next_try = Some(Instant::now() + backoff(self.failures));
        }

        fn succeeded(&mut self) {
            self.failures = 0;
            self.next_try = None;
        }
    }

    /// Doubling backoff, capped. Split out so the bound is testable without a phone.
    pub fn backoff(failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(16);
        BACKOFF_START
            .saturating_mul(1u32 << shift)
            .min(BACKOFF_MAX)
    }

    /// The fast path, or the reason there is not one.
    pub struct Resident {
        session: Mutex<Option<Session>>,
        gate: Mutex<Gate>,
        /// Why the fast path is not in use. Kept even after a later success, so an intermittent phone is
        /// still diagnosable from `status()`.
        last_error: Mutex<Option<String>>,
        fast_events: AtomicU64,
        slow_events: AtomicU64,
        /// Sum and count of measured round trips, so `status()` can report the latency it is actually
        /// delivering rather than the number in a comment.
        latency_total_us: AtomicU64,
        latency_count: AtomicU64,
        /// Whether the fallback has already been announced. The fallback is per event, and warning per
        /// event would bury the log under something the user can do nothing about.
        announced: AtomicBool,
    }

    impl Resident {
        pub fn new() -> Self {
            Resident {
                session: Mutex::new(None),
                gate: Mutex::new(Gate::default()),
                last_error: Mutex::new(None),
                fast_events: AtomicU64::new(0),
                slow_events: AtomicU64::new(0),
                latency_total_us: AtomicU64::new(0),
                latency_count: AtomicU64::new(0),
                announced: AtomicBool::new(false),
            }
        }

        /// Send one command, starting the server if it is not running.
        ///
        /// `budget` is how long the reply may take, which for a swipe has to include the gesture's own
        /// duration: the server sleeps through the gesture and does not read the trailing `ping` until it
        /// is finished.
        ///
        /// `Err` always means "fall back". Even a `Rejected` is worth retrying the slow way — the two
        /// paths do not fail on the same inputs and the caller cannot usefully tell the difference.
        pub async fn run(
            &self,
            serial: &str,
            cmd: Option<&str>,
            budget: Duration,
        ) -> Result<Duration, String> {
            let mut guard = self.session.lock().await;

            // A serial change means the phone was swapped. The old session is talking to a device that is
            // either gone or, worse, still attached and about to receive someone else's taps.
            if guard.as_ref().is_some_and(|s| s.serial != serial) {
                *guard = None;
            }

            // Two passes at most, and the second one exists for the failure this whole file was reported
            // for. A session in `guard` is only ever a *belief* that the phone still has a server: the adb
            // client exits the moment the device-side process or the USB transport goes, and nothing on
            // this side can learn that until the next write returns `EPIPE`. Discovering it and giving up
            // for the call meant every reconnect spent one event on the 82 ms path, and — because
            // `status()`'s probe has no slow path to fall back to — made `orbitctl phone status` answer
            // "SLOW path … Broken pipe" about a fast path that was one 400 ms restart away. That is the
            // report that started this: a corpse, described as a diagnosis.
            //
            // Only `Stale` gets the second pass, because only `Stale` proves the command never reached the
            // phone. Bounded at two so a phone that cannot run the server pays one failed start per event
            // and not two, and the gate is consulted on both passes for the same reason.
            for attempt in 0..2u32 {
                if guard.is_none() {
                    self.start_into(&mut guard, serial).await?;
                }

                let session = guard.as_mut().expect("just started");
                match session.send(cmd, budget).await {
                    Ok(took) => {
                        self.fast_events.fetch_add(1, Ordering::Relaxed);
                        // Gestures are excluded from the reported latency. A 300 ms swipe takes 300 ms
                        // because that is the gesture the caller asked for, and averaging that in made
                        // `status()` claim 12 ms per event on a session whose taps were costing 9 —
                        // a number nobody experiences, in the direction that hides a real regression.
                        if !folds_in_a_gesture(budget) {
                            self.latency_total_us
                                .fetch_add(took.as_micros() as u64, Ordering::Relaxed);
                            self.latency_count.fetch_add(1, Ordering::Relaxed);
                        }
                        return Ok(took);
                    }
                    // The server is fine; only this command was not. Keeping the session means one
                    // malformed command does not cost the next tap a restart.
                    Err(Fault::Rejected(why)) => return Err(why),
                    // Dropped here, which kills the adb client and with it the phone-side JVM.
                    Err(Fault::Stale(why)) if attempt == 0 => {
                        *guard = None;
                        // Debug rather than the `fell_back` warning, because with the retry below this is
                        // no longer a fallback — it is the ordinary cost of a reconnect, and warning per
                        // unplug would bury the log in something the user has already stopped noticing.
                        tracing::debug!("phone input server had already gone, restarting it: {why}");
                    }
                    Err(Fault::Stale(why)) | Err(Fault::Gone(why)) => {
                        *guard = None;
                        self.fell_back(&why, 0);
                        *self.last_error.lock().await = Some(why.clone());
                        return Err(why);
                    }
                }
            }

            // Unreachable: the loop either returns or, on its one `Stale` pass, falls through to the
            // second attempt which cannot take the `attempt == 0` arm. Spelled out rather than
            // `unreachable!` because a panic here would take the daemon down over a tap.
            Err("the input server could not be reached".into())
        }

        /// Start a session into `slot`, or explain why there is not one.
        ///
        /// Its own method because `run` may need it on either pass, and the gate has to be consulted both
        /// times — a start is a dex read, an `adb shell sha256sum`, a `pkill` and a spawn, and paying that
        /// twice for one event is exactly what the gate exists to prevent.
        async fn start_into(
            &self,
            slot: &mut Option<Session>,
            serial: &str,
        ) -> Result<(), String> {
            let mut gate = self.gate.lock().await;
            if gate.blocked() {
                return Err(self
                    .last_error
                    .lock()
                    .await
                    .clone()
                    .unwrap_or_else(|| "the input server is not running".into()));
            }
            match Session::start(serial).await {
                Ok(s) => {
                    tracing::info!(serial, "phone input server up, taps now cost milliseconds");
                    *slot = Some(s);
                    gate.succeeded();
                    // Reset so that if this session later dies, the fallback is announced again
                    // rather than silently resumed.
                    self.announced.store(false, Ordering::Relaxed);
                    Ok(())
                }
                Err(e) => {
                    gate.failed();
                    self.fell_back(&e, gate.failures);
                    *self.last_error.lock().await = Some(e.clone());
                    Err(e)
                }
            }
        }

        /// Announce the fallback once. `failures` of 0 means a live session died, which is worth saying
        /// every time it happens because it is an event rather than a state.
        fn fell_back(&self, why: &str, failures: u32) {
            if failures == 0 {
                tracing::warn!("phone input server died, falling back to adb shell input: {why}");
                self.announced.store(true, Ordering::Relaxed);
            } else if !self.announced.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "phone input server unavailable, using adb shell input at ~82ms per event \
                     instead of ~4ms: {why}"
                );
            } else {
                tracing::debug!(failures, "phone input server still unavailable: {why}");
            }
        }

        /// Count an event that went the slow way, so `status()` reports the split rather than a speed it
        /// may not be delivering.
        pub fn note_slow(&self) {
            self.slow_events.fetch_add(1, Ordering::Relaxed);
        }

        /// Drop the session and clear the backoff, for when the device is known to have changed.
        pub async fn forget(&self) {
            *self.session.lock().await = None;
            *self.gate.lock().await = Gate::default();
        }

        /// Mean measured round trip, or `None` if nothing has been measured yet.
        fn mean_latency(&self) -> Option<Duration> {
            let n = self.latency_count.load(Ordering::Relaxed);
            (n > 0).then(|| {
                Duration::from_micros(self.latency_total_us.load(Ordering::Relaxed) / n)
            })
        }

        /// Which path is in use and what it costs. `probe` is whether to check by pinging the phone,
        /// which also starts the server if it is not running.
        pub async fn report(&self, serial: &str, probe: bool) -> Report {
            if probe {
                let _ = self.run(serial, None, ACK_SLACK).await;
            }
            let running = self.session.lock().await.is_some();
            Report {
                fast: running,
                fast_events: self.fast_events.load(Ordering::Relaxed),
                slow_events: self.slow_events.load(Ordering::Relaxed),
                mean: self.mean_latency(),
                last_error: self.last_error.lock().await.clone(),
            }
        }
    }

    pub struct Report {
        pub fast: bool,
        pub fast_events: u64,
        pub slow_events: u64,
        pub mean: Option<Duration>,
        pub last_error: Option<String>,
    }

    /// The reply budget for a command that should be effectively instant.
    pub fn quick_budget() -> Duration {
        ACK_SLACK
    }

    /// Does this budget include time the *phone* was asked to spend, rather than only the round trip?
    ///
    /// The budget is the only thing that distinguishes them by the time the reply lands, which is why
    /// `gesture_budget` adds the duration on top of the same slack rather than replacing it.
    pub fn folds_in_a_gesture(budget: Duration) -> bool {
        budget > ACK_SLACK
    }

    /// The reply budget for a gesture that blocks the server for `ms`.
    ///
    /// A budget that ignored `ms` would declare the session dead on any swipe longer than the slack and
    /// drop to the slow path in the middle of a drag.
    pub fn gesture_budget(ms: u32) -> Duration {
        Duration::from_millis(ms as u64) + ACK_SLACK
    }

    /// One protocol line for a tap.
    ///
    /// These builders exist so the wire format is testable without a phone. The server parses positional
    /// whitespace-separated fields, so a wrong order or a missing field is a tap somewhere unintended
    /// rather than an error.
    pub fn cmd_tap(x: i32, y: i32) -> String {
        format!("tap {x} {y}")
    }

    pub fn cmd_swipe(x1: i32, y1: i32, x2: i32, y2: i32, ms: u32) -> String {
        format!("swipe {x1} {y1} {x2} {y2} {ms}")
    }

    pub fn cmd_key(code: u16) -> String {
        format!("key {code}")
    }

    /// One protocol line for typed text, or `None` if this text cannot survive the framing.
    ///
    /// The text is sent **raw**, deliberately unlike the slow path. `input text` goes through the device's
    /// shell and needs `escape_text`; the server takes the rest of the line verbatim and feeds it to
    /// `KeyCharacterMap`, so an escaped `%s` would type a literal percent-s and a backslash would type a
    /// backslash. Sending the shell-escaped form here was the first bug in this integration.
    ///
    /// `None` for two cases, both of which the slow path handles correctly:
    ///
    /// * a line break, which would frame a second command — the same hazard `escape_text` exists for;
    /// * leading or trailing whitespace, which the server's own `trim()` and field split would eat, so
    ///   `type " hi"` would silently type `hi`. Rare, and a silent difference between the two paths is
    ///   exactly what makes a fast path untrustworthy.
    pub fn cmd_text(text: &str) -> Option<String> {
        if text.contains('\n') || text.contains('\r') || text.trim() != text {
            return None;
        }
        Some(format!("text {text}"))
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PhoneScreen {
    pub width: u32,
    pub height: u32,
}

pub struct PhoneControl {
    /// The adb serial to talk to, resolved once and remembered.
    serial: Mutex<Option<String>>,
    /// Cached screen size, for callers mapping a click on a mirrored window.
    screen: Mutex<Option<PhoneScreen>>,
    events: AtomicU64,
    /// The fast path. Owned here rather than global so dropping `PhoneControl` takes the phone-side
    /// process with it.
    input: resident::Resident,
}

impl PhoneControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            serial: Mutex::new(None),
            screen: Mutex::new(None),
            events: AtomicU64::new(0),
            // Not started here. Starting it costs a push check, a pkill and ~400 ms of JVM, and the
            // daemon starts whether or not a phone is attached — so the first event pays for it, or
            // `status()` does when someone asks.
            input: resident::Resident::new(),
        })
    }

    /// Which device to drive, or why none can be.
    ///
    /// Resolved rather than assumed: with two phones attached, guessing which one to send taps to would be
    /// the worst possible behaviour.
    pub async fn serial(&self) -> Result<String, String> {
        if let Some(s) = self.serial.lock().await.clone() {
            return Ok(s);
        }
        let out = tokio::process::Command::new("adb")
            .arg("devices")
            .output()
            .await
            .map_err(|e| {
                format!("adb is not available: {e}. Install android-tools to control the phone.")
            })?;
        let text = String::from_utf8_lossy(&out.stdout);
        let devices: Vec<&str> = text
            .lines()
            .skip(1)
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                let serial = parts.next()?;
                let state = parts.next()?;
                (state == "device").then_some(serial)
            })
            .collect();
        // `unauthorized` is the common case and deserves its own message, because the fix is a prompt on
        // the phone rather than anything on the laptop.
        if devices.is_empty() {
            if text.contains("unauthorized") {
                return Err("the phone is attached but not authorised — accept the USB debugging \
                            prompt on it"
                    .into());
            }
            return Err("no phone attached over USB with debugging enabled".into());
        }
        if devices.len() > 1 {
            return Err(format!(
                "{} devices attached ({}). Set ANDROID_SERIAL to choose one.",
                devices.len(),
                devices.join(", ")
            ));
        }
        let serial = devices[0].to_string();
        *self.serial.lock().await = Some(serial.clone());
        Ok(serial)
    }

    /// Forget the cached device, so a reconnect is picked up.
    pub async fn forget(&self) {
        *self.serial.lock().await = None;
        *self.screen.lock().await = None;
        // The session too, and its backoff: a reconnect is exactly the case where the last failure no
        // longer applies, and keeping a session bound to a serial that has gone away would send the next
        // tap into a dead pipe.
        self.input.forget().await;
    }

    async fn adb(&self, args: &[&str]) -> Result<String, String> {
        let serial = self.serial().await?;
        let out = tokio::process::Command::new("adb")
            .args(["-s", &serial])
            .args(args)
            .output()
            .await
            .map_err(|e| format!("adb failed: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            // A device that vanished should not leave a stale serial cached for the rest of the session.
            if err.contains("not found") || err.contains("device offline") {
                self.forget().await;
            }
            return Err(if err.is_empty() {
                format!("adb exited {}", out.status.code().unwrap_or(-1))
            } else {
                err
            });
        }
        self.events.fetch_add(1, Ordering::Relaxed);
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Send one input event: the resident server if it can be, `adb shell input` if it cannot.
    ///
    /// `fast` is `None` when the event has no faithful representation in the resident protocol, which
    /// today means only text whose whitespace the line framing would eat — see `cmd_text`. The slow
    /// argv is always given, because it is always the answer when the fast path is unavailable.
    async fn event(
        &self,
        fast: Option<String>,
        budget: Duration,
        slow: &[&str],
    ) -> Result<(), String> {
        if let Some(line) = fast {
            // Resolved first: without a device neither path can work, and reporting "no phone attached"
            // is more useful than reporting a failed server start.
            let serial = self.serial().await?;
            if self.input.run(&serial, Some(&line), budget).await.is_ok() {
                self.events.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            // The reason was logged once by `Resident` and is kept for `status()`. Not returned as an
            // error, because the event has not failed yet — it is about to be sent the slow way.
        }
        self.input.note_slow();
        self.adb(slow).await.map(|_| ())
    }

    /// The phone's screen size, so a caller can map a click on a mirrored window to a tap.
    pub async fn screen(&self) -> Result<PhoneScreen, String> {
        if let Some(s) = self.screen.lock().await.clone() {
            return Ok(s);
        }
        let out = self.adb(&["shell", "wm", "size"]).await?;
        // "Physical size: 720x1600", and possibly an "Override size:" line which is what is actually
        // displayed — the override wins when present.
        let pick = out
            .lines()
            .find(|l| l.contains("Override size"))
            .or_else(|| out.lines().find(|l| l.contains("Physical size")))
            .ok_or_else(|| format!("could not read the screen size from: {out}"))?;
        let dims = pick.split(':').nth(1).unwrap_or("").trim();
        let (w, h) = dims
            .split_once('x')
            .ok_or_else(|| format!("unexpected size format: {dims}"))?;
        let screen = PhoneScreen {
            width: w.trim().parse().map_err(|_| "bad width".to_string())?,
            height: h.trim().parse().map_err(|_| "bad height".to_string())?,
        };
        *self.screen.lock().await = Some(screen.clone());
        Ok(screen)
    }

    pub async fn tap(&self, x: i32, y: i32) -> Result<(), String> {
        let sx = x.to_string();
        let sy = y.to_string();
        self.event(
            Some(resident::cmd_tap(x, y)),
            resident::quick_budget(),
            &["shell", "input", "tap", &sx, &sy],
        )
        .await
    }

    pub async fn swipe(&self, x1: i32, y1: i32, x2: i32, y2: i32, ms: u32) -> Result<(), String> {
        // Clamped once, and the clamped value is what goes to *both* paths — including the reply budget,
        // which has to cover a gesture the server sleeps through.
        let ms = ms.clamp(20, 5_000);
        let (a, b, c, d, e) = (
            x1.to_string(),
            y1.to_string(),
            x2.to_string(),
            y2.to_string(),
            ms.to_string(),
        );
        self.event(
            Some(resident::cmd_swipe(x1, y1, x2, y2, ms)),
            resident::gesture_budget(ms),
            &["shell", "input", "swipe", &a, &b, &c, &d, &e],
        )
        .await
    }

    pub async fn key(&self, name: &str) -> Result<u16, String> {
        let code = keycode_for(name)?;
        let s = code.to_string();
        self.event(
            Some(resident::cmd_key(code)),
            resident::quick_budget(),
            &["shell", "input", "keyevent", &s],
        )
        .await?;
        Ok(code)
    }

    pub async fn text(&self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Err("nothing to type".into());
        }
        // Two different encodings for the same string, which is the trap here: the slow path goes
        // through the device's shell and must be escaped, the fast path is read verbatim off the line and
        // must not be. Sending the escaped form to the server types `%s` where a space belongs.
        let escaped = escape_text(text);
        self.event(
            resident::cmd_text(text),
            resident::quick_budget(),
            &["shell", "input", "text", &escaped],
        )
        .await
    }

    /// Wake and swipe up. Does *not* enter a PIN — that would mean holding one.
    pub async fn wake(&self) -> Result<(), String> {
        self.key("wake").await?;
        let s = self.screen().await?;
        let mid = (s.width / 2) as i32;
        self.swipe(mid, (s.height as f32 * 0.8) as i32, mid, (s.height as f32 * 0.2) as i32, 200)
            .await
    }

    /// Which path input is taking, and what it is costing.
    ///
    /// This *probes* rather than reports what it last saw: it pings the phone, which starts the resident
    /// server if it is not running. `orbitctl phone status` is what someone runs when control feels slow,
    /// and answering "not on the fast path" purely because nothing has been tapped yet would send them
    /// looking for a fault that is not there. It also means the first real tap does not pay the start-up
    /// cost.
    ///
    /// The `how` and `latency` strings are what `orbitctl` prints, so they carry the answer in prose;
    /// `input` carries the same thing structured, for anything parsing this.
    pub async fn status(&self) -> serde_json::Value {
        match self.serial().await {
            Ok(serial) => {
                let screen = self.screen().await.ok();
                let r = self.input.report(&serial, true).await;
                let measured = r
                    .mean
                    .map(|d| format!("{:.1}ms measured over {} events", d.as_secs_f64() * 1000.0, r.fast_events));
                let latency = if r.fast {
                    format!(
                        "fast path: a resident injector on the phone, one JVM for the whole session — {}. \
                         Good for dragging and typing, not only for single taps.",
                        measured.as_deref().unwrap_or("nothing measured yet")
                    )
                } else {
                    format!(
                        "SLOW path: about 82ms per event, because `adb shell input` starts a JVM on the \
                         phone for every one. The resident injector would be ~4ms; it is not running \
                         because: {}",
                        r.last_error.as_deref().unwrap_or("it has not been started yet")
                    )
                };
                serde_json::json!({
                    "available": true,
                    "serial": serial,
                    "screen": screen,
                    "events_sent": self.events.load(Ordering::Relaxed),
                    "how": "over ADB, as scrcpy does — injecting input needs a privilege no ordinary \
                            Android app can hold",
                    "latency": latency,
                    "input": {
                        "path": if r.fast { "resident" } else { "adb-shell-input" },
                        "fast": r.fast,
                        "fast_events": r.fast_events,
                        "slow_events": r.slow_events,
                        "mean_latency_ms": r.mean.map(|d| d.as_secs_f64() * 1000.0),
                        "last_error": r.last_error,
                    },
                })
            }
            Err(e) => serde_json::json!({"available": false, "reason": e}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spaces_become_percent_s_or_only_the_first_word_arrives() {
        // `input text hello world` types "hello" and drops the rest. This is the whole reason the
        // escaping exists.
        assert_eq!(escape_text("hello world"), "hello%sworld");
        assert_eq!(escape_text("a b c"), "a%sb%sc");
    }

    #[test]
    fn a_newline_cannot_start_a_second_command() {
        // The escaping's whole purpose, and the case it used to miss: `adb shell` hands the joined
        // arguments to the device's sh -c, so a newline ran what followed as the shell user.
        let out = escape_text("hi\nsettings put global adb_enabled 1");
        assert!(!out.contains('\n'), "a raw newline survived: {out}");
        assert!(!out.contains('\r'));
        let cr = escape_text("a\rb");
        assert!(!cr.contains('\r'), "{cr}");
    }

    #[test]
    fn a_literal_percent_is_escaped_so_it_types_as_itself() {
        // Otherwise "100%s" would type "100" then a space.
        let out = escape_text("100%");
        assert!(out.contains("\\%"), "{out}");
    }

    #[test]
    fn shell_metacharacters_cannot_run_anything() {
        // The text goes through the device's shell, so an unescaped `;` or backtick would execute.
        let out = escape_text("hi; rm -rf /");
        assert!(out.contains("\\;"), "{out}");
        assert!(!out.contains("; rm"), "{out}");
        for ch in ['&', '|', '$', '`', '>', '<', '(', ')'] {
            let e = escape_text(&format!("x{ch}y"));
            assert!(e.contains(&format!("\\{ch}")), "{ch} not escaped: {e}");
        }
    }

    #[test]
    fn ordinary_text_is_left_alone() {
        assert_eq!(escape_text("Hello123"), "Hello123");
        assert_eq!(escape_text("a-b_c.d@e"), "a-b_c.d@e");
    }

    #[test]
    fn key_names_resolve_and_unknown_ones_list_the_alternatives() {
        assert_eq!(keycode_for("back").unwrap(), 4);
        assert_eq!(keycode_for("HOME").unwrap(), 3);
        assert_eq!(keycode_for("  enter ").unwrap(), 66);
        // A raw code still works, for anything not in the table.
        assert_eq!(keycode_for("221").unwrap(), 221);
        let err = keycode_for("nope").unwrap_err();
        assert!(err.contains("back"), "the error must list what is available: {err}");
    }

    #[test]
    fn no_two_key_names_share_a_typo_risk() {
        // Guards the table itself: a duplicated name would silently shadow the earlier entry.
        let mut names: Vec<&str> = KEYS.iter().map(|(n, _)| *n).collect();
        let before = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), before, "duplicate key name in the table");
    }

    #[test]
    fn the_wire_format_is_positional_so_the_field_order_is_the_whole_contract() {
        // The server splits on whitespace and reads by position, so a swapped pair is a tap somewhere
        // unintended rather than a parse error. Asserted literally for that reason.
        assert_eq!(resident::cmd_tap(360, 1500), "tap 360 1500");
        assert_eq!(resident::cmd_swipe(10, 20, 30, 40, 250), "swipe 10 20 30 40 250");
        assert_eq!(resident::cmd_key(4), "key 4");
    }

    #[test]
    fn no_command_carries_a_line_break_that_would_frame_a_second_one() {
        // One command per line. An embedded newline would make the remainder a command of its own, and
        // `key 26` is the power button.
        for c in [
            resident::cmd_tap(-1, i32::MAX),
            resident::cmd_swipe(0, 0, -5, -5, 5_000),
            resident::cmd_key(u16::MAX),
            resident::cmd_text("hello world").unwrap(),
        ] {
            assert!(!c.contains('\n') && !c.contains('\r'), "{c:?}");
            assert_eq!(c.lines().count(), 1, "{c:?}");
        }
    }

    #[test]
    fn typed_text_goes_raw_to_the_server_and_escaped_to_the_shell() {
        // The bug this guards: the two paths need *opposite* encodings of the same string. The server
        // reads the rest of the line verbatim and hands it to KeyCharacterMap, so the shell escaping
        // would type a literal "%s" where a space belongs.
        assert_eq!(resident::cmd_text("hello world").unwrap(), "text hello world");
        assert_eq!(escape_text("hello world"), "hello%sworld");
        let fast = resident::cmd_text("100% sure; ok").unwrap();
        assert!(!fast.contains("%s"), "the fast path must not be shell-escaped: {fast}");
        assert!(!fast.contains('\\'), "the fast path must not be shell-escaped: {fast}");
    }

    #[test]
    fn text_the_framing_would_alter_is_sent_the_slow_way_instead() {
        // `None` means "fall back", and these are the cases where the fast path would silently type
        // something different: the server trims the line and splits on whitespace runs, so the outer
        // spaces vanish, and a newline would frame a second command.
        assert!(resident::cmd_text(" hi").is_none());
        assert!(resident::cmd_text("hi ").is_none());
        assert!(resident::cmd_text("hi\nthere").is_none());
        assert!(resident::cmd_text("hi\rthere").is_none());
        // The slow path handles all of them, which is why falling back is enough.
        assert_eq!(escape_text(" hi"), "%shi");
    }

    #[test]
    fn a_matching_hash_means_no_push_and_anything_else_means_push() {
        // Too eager and every reconnect pays the push penalty: a changed dex invalidates ART's
        // verification artifacts and the next start goes from 390ms to 940ms. Too lax and the phone runs
        // a stale server after every rebuild, which looks like a healthy `ready` banner from code that
        // no longer exists.
        let sha = "eb3d34dddd19706cbfff2eaf987b6f998ed2574cf9dfc541a312296313949738";
        let line = format!("{sha}  /data/local/tmp/orbit-input.dex\n");
        assert!(resident::dex_is_current(sha, &line));
        // `sha256sum` output is case-insensitive hex depending on the tool.
        assert!(resident::dex_is_current(sha, &line.to_uppercase()));
        // A different dex.
        let other = "0000000000000000000000000000000000000000000000000000000000000000";
        assert!(!resident::dex_is_current(sha, other));
        // Absent on the phone: sha256sum writes the error to stderr and nothing to stdout.
        assert!(!resident::dex_is_current(sha, ""));
        assert!(!resident::dex_is_current(sha, "\n"));
        // Truncated or otherwise not a hash. A prefix match would be the dangerous one.
        assert!(!resident::dex_is_current(sha, &sha[..32]));
        assert!(!resident::dex_is_current(sha, "sha256sum: bad: No such file or directory"));
    }

    #[test]
    fn the_dex_path_is_overridable_the_way_the_other_tool_paths_are() {
        // Same contract as ORBIT_MIRROR_VIEW and ORBIT_TRANSCRIBE. Without the override an installed
        // layout silently never gets the fast path, which presents only as "it is still slow".
        std::env::set_var("ORBIT_INPUT_DEX", "/somewhere/else/orbit-input.dex");
        assert_eq!(resident::dex_path(), std::path::Path::new("/somewhere/else/orbit-input.dex"));
        std::env::remove_var("ORBIT_INPUT_DEX");
        assert!(resident::dex_path().ends_with("tools/inputserver/orbit-input.dex"));
    }

    #[test]
    fn the_retry_backoff_grows_is_bounded_and_never_becomes_never() {
        // Without a bound, a phone that will never run app_process pays a hash check, a pkill, a spawn
        // and a timeout before *every* event — far worse than simply being slow.
        //
        // The third clause is the one that was broken: the bound used to be reached by giving up, so a
        // cause that lasted a second cost the fast path the daemon's whole life. Measured: six induced
        // start failures, then the cause removed for three minutes, and all 60 events in that window
        // still went the 82ms way. Anything that makes `backoff` stop returning a finite retry interval
        // brings that back, so it is asserted well past the old give-up count of six.
        let mut last = std::time::Duration::ZERO;
        for n in 1..=32 {
            let d = resident::backoff(n);
            assert!(d >= last, "backoff must not shrink: {n} -> {d:?}");
            assert!(d <= resident::BACKOFF_MAX, "unbounded at {n}: {d:?}");
            assert!(!d.is_zero(), "a zero backoff is a spin at {n}");
            last = d;
        }
        assert_eq!(resident::backoff(u32::MAX), resident::BACKOFF_MAX);
        assert!(resident::backoff(2) > resident::backoff(1));
    }

    #[test]
    fn a_gesture_budget_covers_the_gesture_itself() {
        // The server sleeps through the swipe and does not read the trailing ping until it is done, so a
        // budget that ignored `ms` would declare the session dead mid-drag and drop to the slow path.
        assert!(resident::gesture_budget(5_000) > std::time::Duration::from_millis(5_000));
        assert!(resident::gesture_budget(0) >= resident::quick_budget());
        // And the two are distinguishable afterwards, which is what keeps a 300ms swipe out of the
        // reported per-event latency.
        assert!(resident::folds_in_a_gesture(resident::gesture_budget(300)));
        assert!(!resident::folds_in_a_gesture(resident::quick_budget()));
    }

    #[test]
    fn the_pkill_pattern_is_the_class_that_is_actually_started() {
        // These drifting apart is silent: the server keeps being started and never cleaned up, and the
        // phone accumulates stuck app_process instances until it is rebooted.
        assert_eq!(resident::MAIN_CLASS, "dev.orbit.inputserver.OrbitInput");
        assert!(resident::DEVICE_DEX.starts_with("/data/local/tmp/"));
        assert!(resident::DEVICE_DEX.ends_with("orbit-input.dex"));
    }
}
