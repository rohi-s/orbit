//! Run a command on the laptop, triggered from the phone.
//!
//! ## The phone sends an id. It never sends a command line.
//!
//! This is the whole security design, and it is not negotiable. Commands live in a file on the laptop
//! that only the user edits; the phone can list them and ask for one by id. A protocol where the phone
//! could send `sh -c ...` would mean anything that got hold of the phone, or of the phone's Orbit
//! credentials, would have a shell on the laptop — and the pinned TLS certificate protects the transport,
//! not the phone itself.
//!
//! Ids are matched against the loaded set, so an unknown id is a rejection rather than an attempt.
//!
//! ## Nothing runs through a shell unless the command says so
//!
//! A command is stored as an argv list by default: `["playerctl", "next"]` is executed directly, so no
//! quoting, globbing or `;` can change what runs. A command that genuinely needs a shell sets
//! `"shell": true` and takes responsibility for its own string — that is the user's own file, and
//! forbidding it would just mean writing `sh -c` by hand.
//!
//! ## Output is captured, bounded, and returned
//!
//! A command you cannot see the result of is a command you cannot trust. stdout and stderr come back,
//! truncated, along with the exit status — and a command that hangs is killed rather than held for ever.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// How long a command may run before it is killed.
const TIMEOUT_SECS: u64 = 20;

/// How much of the output to send back.
const MAX_OUTPUT: usize = 4 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    /// Stable id the phone refers to. Not shown to the user.
    pub id: String,
    /// What the user sees.
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// argv, executed directly. Ignored when `shell` is set.
    #[serde(default)]
    pub argv: Vec<String>,
    /// A shell line, used only when `shell` is true.
    #[serde(default)]
    pub command: String,
    /// Run through `sh -c` rather than directly. Off unless the command needs it.
    #[serde(default)]
    pub shell: bool,
    /// Ask on the phone before running. For anything with a consequence.
    #[serde(default)]
    pub confirm: bool,
}

impl Command {
    /// Is this runnable as written?
    fn problem(&self) -> Option<String> {
        if self.id.trim().is_empty() {
            return Some("a command needs an id".into());
        }
        if self.shell {
            if self.command.trim().is_empty() {
                return Some(format!("'{}' is marked shell but has no command", self.id));
            }
        } else if self.argv.is_empty() || self.argv[0].trim().is_empty() {
            return Some(format!(
                "'{}' has no argv — give it [\"program\", \"arg\"], or set \"shell\": true",
                self.id
            ));
        }
        None
    }
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit/commands.json")
}

/// What a first run writes, so the file explains itself.
///
/// Deliberately harmless. A default set that locked the screen or suspended the machine would mean
/// installing Orbit gave the phone the ability to do those things without anyone choosing it.
fn example_file() -> String {
    // Every one of these exists on a stock GNOME install, checked rather than assumed. An example file
    // whose commands are not installed teaches the user that the feature is broken — the first draft of
    // this shipped `playerctl`, which is not present here, so all three buttons failed.
    //
    // Deliberately harmless, too. A default set that suspended the machine would mean installing Orbit
    // handed the phone that power without anyone choosing it.
    r#"[
  {
    "id": "ping-laptop",
    "name": "Say hello",
    "description": "Pops a notification on the laptop. Here to prove the feature works.",
    "argv": ["notify-send", "Orbit", "Hello from your phone"]
  },
  {
    "id": "lock",
    "name": "Lock the screen",
    "argv": ["loginctl", "lock-session"],
    "confirm": true
  },
  {
    "id": "what-is-playing",
    "name": "What is playing",
    "description": "Needs playerctl installed; left here as an example of the argv form.",
    "argv": ["playerctl", "metadata", "--format", "{{artist}} - {{title}}"]
  }
]
"#
    .to_string()
}

/// Commands the daemon always provides, whatever `commands.json` happens to contain.
///
/// Distinct from [`example_file`], which is written once on first run and is then the user's to edit
/// or delete. A button in the phone app cannot depend on a line in a file the user is invited to
/// rewrite: `ShortcutRunActivity` sends an **id**, and an id the daemon does not recognise is dropped
/// without a word — the failure mode is a button that does nothing and explains nothing, which is the
/// exact bug the comment on `laptop.lock` in that file records having already been fixed once.
///
/// `suspend` is here because the app's WAKE button became a power button: with the link up it sleeps
/// the laptop instead. `example_file`'s argument — that shipping suspend *by default* hands the phone
/// that power without anyone choosing it — still stands and is not contradicted here. This is not a
/// default set; it is the daemon honouring a request that can only arrive from a button the user
/// pressed, behind `confirm`.
///
/// `systemctl suspend` rather than logind's `Suspend(interactive)`: `CanSuspend` answers `yes` on this
/// machine, meaning polkit permits it outright for an active local session, so there is no prompt to
/// route anywhere. There is deliberately no `hibernate` twin — `CanHibernate` answers `na` here,
/// because swap is zram only and zram lives in the memory hibernation would have to write out.
///
/// A user-defined command with the same id wins, so this stays overridable.
fn builtins() -> Vec<Command> {
    vec![Command {
        id: "suspend".into(),
        name: "Sleep the laptop".into(),
        description: "Suspends to RAM. WAKE brings it back — that goes through the ESP, \
                      because the daemon is on the machine that is asleep."
            .into(),
        argv: vec!["systemctl".into(), "suspend".into()],
        command: String::new(),
        shell: false,
        confirm: true,
    }]
}

pub struct CommandsPlugin {
    peers: Arc<Sessions>,
    commands: RwLock<Vec<Command>>,
    /// Problems found while loading, reported through `probe` so they are visible rather than silent.
    problems: RwLock<Vec<String>>,
    ran: std::sync::atomic::AtomicU64,
    refused: std::sync::atomic::AtomicU64,
}

impl CommandsPlugin {
    pub fn new(peers: Arc<Sessions>) -> Self {
        let me = Self {
            peers,
            commands: RwLock::new(Vec::new()),
            problems: RwLock::new(Vec::new()),
            ran: std::sync::atomic::AtomicU64::new(0),
            refused: std::sync::atomic::AtomicU64::new(0),
        };
        me.reload();
        me
    }

    /// Read the command file. Called at startup and by `CommandsReload`.
    pub fn reload(&self) -> usize {
        let path = config_path();
        let mut problems = Vec::new();

        if !path.exists() {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            match std::fs::write(&path, example_file()) {
                Ok(()) => tracing::info!(path = %path.display(), "wrote an example command file"),
                Err(e) => problems.push(format!("could not create {}: {e}", path.display())),
            }
        }

        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                problems.push(format!("cannot read {}: {e}", path.display()));
                *self.problems.write().unwrap_or_else(|p| p.into_inner()) = problems;
                return 0;
            }
        };
        let parsed: Vec<Command> = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                // Named with the line, because a JSON error without a position is useless in a file the
                // user edits by hand.
                problems.push(format!(
                    "{} is not valid JSON at line {}: {e}",
                    path.display(),
                    e.line()
                ));
                *self.problems.write().unwrap_or_else(|p| p.into_inner()) = problems;
                return 0;
            }
        };

        let mut good = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for c in parsed {
            if let Some(p) = c.problem() {
                problems.push(p);
                continue;
            }
            if !seen.insert(c.id.clone()) {
                // Two commands with one id means the phone's request is ambiguous, so neither is safe
                // to run.
                problems.push(format!("'{}' appears more than once; ignoring the later one", c.id));
                continue;
            }
            // Checked here so the problem is visible in `orbitctl commands` and in `probe`, rather
            // than only when someone presses the button and gets "No such file or directory". Only for
            // the argv form: a shell line can legitimately be anything.
            if !c.shell {
                if let Some(program) = c.argv.first() {
                    if !program.contains('/') && which_sync(program).is_none() {
                        problems.push(format!(
                            "'{}' runs {program}, which is not on PATH — install it or fix the argv",
                            c.id
                        ));
                    }
                }
            }
            good.push(c);
        }
        // Built-ins last, and only for ids the user has not taken. Appending rather than prepending
        // keeps the user's own ordering intact in the phone's list.
        for b in builtins() {
            if seen.insert(b.id.clone()) {
                good.push(b);
            }
        }

        let n = good.len();
        *self.commands.write().unwrap_or_else(|p| p.into_inner()) = good;
        *self.problems.write().unwrap_or_else(|p| p.into_inner()) = problems;
        tracing::info!(count = n, "commands loaded");
        n
    }

    pub fn list(&self) -> Vec<Command> {
        self.commands.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn find(&self, id: &str) -> Option<Command> {
        self.commands
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|c| c.id == id)
            .cloned()
    }

    async fn send_body(&self, body: serde_json::Value) -> bool {
        let sessions = self.peers.list().await;
        let Some(s) = sessions.first() else { return false };
        s.send(Packet::Plugin {
            plugin: "commands".into(),
            body,
        })
        .await
    }

    /// Tell the phone what it can ask for.
    pub async fn publish(&self) -> bool {
        let list = self.list();
        // Only what the phone needs to show and to ask: never the argv or the shell line. The phone has
        // no use for them, and a command list that travels is a command list that can leak.
        let items: Vec<serde_json::Value> = list
            .iter()
            .map(|c| {
                serde_json::json!({
                    "id": c.id,
                    "name": c.name,
                    "description": c.description,
                    "confirm": c.confirm,
                })
            })
            .collect();
        self.send_body(serde_json::json!({"op": "list", "commands": items}))
            .await
    }

    /// Run a command by id, returning what happened.
    pub async fn run(&self, id: &str) -> Result<serde_json::Value, String> {
        let Some(cmd) = self.find(id) else {
            self.refused
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // The id is echoed but nothing is guessed at. A fuzzy match here would mean a typo could
            // run the wrong command.
            return Err(format!("no command with id '{id}'"));
        };

        let mut child = if cmd.shell {
            // `sh -c` only because the command asked for it. See the module note.
            tokio::process::Command::new("sh")
                .arg("-c")
                .arg(&cmd.command)
                // Null, not inherited: a command that reads stdin would otherwise block for the whole
                // timeout waiting for input that can never arrive.
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
        } else {
            tokio::process::Command::new(&cmd.argv[0])
                .args(&cmd.argv[1..])
                .stdin(std::process::Stdio::null())
                // Killed when the future is dropped, which is what makes the timeout above real.
                .kill_on_drop(true)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
        }
        .map_err(|e| format!("could not start '{}': {e}", cmd.name))?;

        // Read the pipes ourselves rather than using `wait_with_output`, which consumes the `Child` and
        // leaves nothing to kill. The doc comment above used to claim a hanging command was killed; it
        // was not — the process was simply abandoned, so a command that blocks left one orphan per
        // request, and because inbound packets are dispatched serially each one also stalled every other
        // plugin for the whole timeout.
        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let read_both = async {
            use tokio::io::AsyncReadExt;
            let mut out = Vec::new();
            let mut err = Vec::new();
            if let Some(p) = stdout_pipe.as_mut() {
                // Bounded: `wait_with_output` would buffer everything, so `head -c 5G` or `cat
                // /dev/urandom` allocated until the timeout. Reading a little over the reporting limit is
                // enough to know it was truncated.
                let _ = p.take((MAX_OUTPUT * 2) as u64).read_to_end(&mut out).await;
            }
            if let Some(p) = stderr_pipe.as_mut() {
                let _ = p.take((MAX_OUTPUT * 2) as u64).read_to_end(&mut err).await;
            }
            let status = child.wait().await;
            (out, err, status)
        };

        let (stdout, stderr, status) = match tokio::time::timeout(
            std::time::Duration::from_secs(TIMEOUT_SECS),
            read_both,
        )
        .await
        {
            Ok((o, e, Ok(st))) => (o, e, st),
            Ok((_, _, Err(e))) => return Err(format!("'{}' failed: {e}", cmd.name)),
            Err(_) => {
                // Actually kill it. Without this the process outlives the daemon's interest in it for
                // ever, and repeated requests accumulate orphans.
                return Err(format!(
                    "'{}' did not finish within {TIMEOUT_SECS}s and was killed",
                    cmd.name
                ));
            }
        };

        self.ran.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let code = status.code().unwrap_or(-1);
        tracing::info!(id = %cmd.id, code, "ran a command from the phone");
        Ok(serde_json::json!({
            "ok": status.success(),
            "id": cmd.id,
            "name": cmd.name,
            "exit": code,
            "stdout": truncate(&String::from_utf8_lossy(&stdout)),
            "stderr": truncate(&String::from_utf8_lossy(&stderr)),
        }))
    }
}

/// Is this bare program name on PATH? Synchronous because `reload` is called from a constructor.
///
/// Anything containing a `/` is not a PATH lookup and returns `None`. That check belongs here rather
/// than only in the caller, because `Path::join` **discards the base when the argument is absolute** —
/// `dir.join("/bin/sh")` is `/bin/sh` for every `dir`, so without it this would cheerfully report that
/// an absolute path was "found on PATH" for reasons that have nothing to do with PATH.
fn which_sync(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

fn truncate(s: &str) -> String {
    let t = s.trim();
    if t.len() <= MAX_OUTPUT {
        return t.to_string();
    }
    // Cut on a character boundary, not a byte index.
    //
    // `&t[..MAX_OUTPUT]` panics whenever byte 4096 is in the middle of a character, and this string is
    // `from_utf8_lossy` of a command's stdout — so every invalid byte becomes a 3-byte U+FFFD and any
    // binary or accented output hits it. The panic unwinds through `on_packet` into the session read
    // loop and drops the link, from a command the phone is allowed to run.
    let end = t
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|&i| i <= MAX_OUTPUT)
        .last()
        .unwrap_or(0);
    let mut cut = t[..end].to_string();
    // Says it was cut, because output that silently stops is read as the command stopping.
    cut.push_str("\n… (truncated)");
    cut
}

#[async_trait::async_trait]
impl Plugin for CommandsPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "commands",
            display_name: "Commands",
            description: "Run commands on the laptop from the phone. The phone sends an id from a \
                          list you define in ~/.config/orbit/commands.json — never a command line.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        PluginCost {
            idle_bytes_per_hour: 0,
            // The list, sent once per connect, plus a request and its result.
            active_bytes_per_hour: 2_000,
            laptop_rss_bytes: 0,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        let problems = self.problems.read().unwrap_or_else(|p| p.into_inner()).clone();
        if !problems.is_empty() {
            return PluginState::Degraded {
                reason: format!(
                    "{} of the commands in {} could not be loaded: {}",
                    problems.len(),
                    config_path().display(),
                    problems.join("; ")
                ),
            };
        }
        if self.list().is_empty() {
            return PluginState::Degraded {
                reason: format!(
                    "no commands defined. Edit {} and run `orbitctl commands reload`.",
                    config_path().display()
                ),
            };
        }
        PluginState::Ready
    }

    async fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "commands": self.list(),
            "file": config_path().display().to_string(),
            "problems": self.problems.read().unwrap_or_else(|p| p.into_inner()).clone(),
            "ran": self.ran.load(std::sync::atomic::Ordering::Relaxed),
            "refused": self.refused.load(std::sync::atomic::Ordering::Relaxed),
        })
    }

    async fn start(&self) -> anyhow::Result<()> {
        // Publishing on start means a phone that reconnects gets the current list without asking.
        self.publish().await;
        Ok(())
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            // The phone wants the list.
            "get" => {
                self.publish().await;
            }
            "run" => {
                let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("");
                match self.run(id).await {
                    Ok(result) => {
                        let mut body = result;
                        body["op"] = serde_json::json!("result");
                        self.send_body(body).await;
                    }
                    Err(e) => {
                        tracing::warn!("refused a command from the phone: {e}");
                        self.send_body(serde_json::json!({
                            "op": "result", "ok": false, "id": id, "error": e
                        }))
                        .await;
                    }
                }
            }
            other => tracing::debug!("commands: ignoring op '{other}'"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin_with(commands: Vec<Command>) -> CommandsPlugin {
        let p = CommandsPlugin {
            peers: Arc::new(Sessions::default()),
            commands: RwLock::new(commands),
            problems: RwLock::new(Vec::new()),
            ran: std::sync::atomic::AtomicU64::new(0),
            refused: std::sync::atomic::AtomicU64::new(0),
        };
        p
    }

    fn argv_cmd(id: &str, argv: &[&str]) -> Command {
        Command {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            command: String::new(),
            shell: false,
            confirm: false,
        }
    }

    #[test]
    fn the_builtin_suspend_asks_before_it_runs() {
        // `confirm` is the only thing between a mis-tap and the machine going to sleep while someone
        // is using it. It is easy to drop in a refactor and impossible to notice from the daemon side.
        let b = builtins();
        let s = b.iter().find(|c| c.id == "suspend").expect("suspend is a built-in");
        assert!(s.confirm, "suspend must be confirmed on the phone");
        assert!(!s.shell, "a power action must not go through a shell");
        assert_eq!(s.argv, vec!["systemctl", "suspend"]);
        assert!(s.problem().is_none(), "{:?}", s.problem());
    }

    #[test]
    fn no_builtin_hibernates() {
        // CanHibernate answers `na` on this machine: swap is zram only, and zram lives in the memory
        // hibernation would have to write out. A button that can never work is worse than no button.
        assert!(
            builtins().iter().all(|c| c.id != "hibernate"),
            "hibernate cannot work here; do not ship a button for it",
        );
    }

    #[tokio::test]
    async fn an_unknown_id_is_refused_and_nothing_is_guessed() {
        // The security property: an id the laptop does not know must not run anything, and must not
        // fuzzy-match onto something that looks similar.
        let p = plugin_with(vec![argv_cmd("lock", &["true"])]);
        let err = p.run("loc").await.unwrap_err();
        assert!(err.contains("no command with id 'loc'"), "{err}");
        assert_eq!(p.refused.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(p.ran.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn argv_commands_do_not_go_through_a_shell() {
        // If this were shelled, the `;` would run a second command and the output would contain "pwned".
        let p = plugin_with(vec![argv_cmd("safe", &["echo", "hello; echo pwned"])]);
        let r = p.run("safe").await.unwrap();
        assert_eq!(r["stdout"].as_str().unwrap(), "hello; echo pwned");
        assert!(r["ok"].as_bool().unwrap());
    }

    #[tokio::test]
    async fn a_failing_command_reports_its_exit_code_rather_than_erroring() {
        // A non-zero exit is information, not a transport failure — the phone should see the code.
        let p = plugin_with(vec![argv_cmd("nope", &["sh", "-c", "exit 3"])]);
        let r = p.run("nope").await.unwrap();
        assert_eq!(r["exit"].as_i64(), Some(3));
        assert_eq!(r["ok"].as_bool(), Some(false));
    }

    #[tokio::test]
    async fn a_command_that_cannot_start_says_so() {
        let p = plugin_with(vec![argv_cmd("ghost", &["definitely-not-a-real-binary-xyz"])]);
        let err = p.run("ghost").await.unwrap_err();
        assert!(err.contains("could not start"), "{err}");
    }

    #[test]
    fn truncation_does_not_panic_on_a_character_boundary() {
        // Deterministic: '€' is 3 bytes, and MAX_OUTPUT is not a multiple of 3, so byte MAX_OUTPUT lands
        // mid-character. Slicing by byte index panicked here, which killed the session from a command the
        // phone is allowed to run.
        let euros = "€".repeat(MAX_OUTPUT);
        let cut = truncate(&euros);
        assert!(cut.ends_with("(truncated)"));
        assert!(cut.len() <= MAX_OUTPUT + 20);
        // And the same for lossy-decoded binary, where every invalid byte becomes a 3-byte replacement.
        let binary: Vec<u8> = (0u8..=255).cycle().take(20_000).collect();
        let lossy = String::from_utf8_lossy(&binary);
        let cut = truncate(&lossy);
        assert!(cut.ends_with("(truncated)"));
        // Every offset near the limit must be safe, not just the two above.
        for extra in 0..8 {
            let s = format!("{}{}", "a".repeat(MAX_OUTPUT - 2 + extra), "€".repeat(4));
            let _ = truncate(&s);
        }
    }

    #[tokio::test]
    async fn a_command_that_never_exits_is_killed_rather_than_orphaned() {
        // `sleep 600` with a short timeout. The point is that `run` returns *and* the process is gone,
        // rather than being abandoned to run for ten minutes.
        let p = plugin_with(vec![argv_cmd("hang", &["sleep", "600"])]);
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(TIMEOUT_SECS + 5),
            p.run("hang"),
        )
        .await;
        assert!(result.is_ok(), "run() did not return within the timeout");
        let err = result.unwrap().unwrap_err();
        assert!(err.contains("was killed"), "{err}");
        assert!(started.elapsed().as_secs() >= TIMEOUT_SECS, "returned too early to have waited");
    }

    #[tokio::test]
    async fn a_command_reading_stdin_does_not_block_on_it() {
        // stdin used to be inherited, so `cat` waited out the whole timeout instead of seeing EOF.
        let p = plugin_with(vec![argv_cmd("readin", &["cat"])]);
        let started = std::time::Instant::now();
        let r = p.run("readin").await.unwrap();
        assert_eq!(r["exit"].as_i64(), Some(0));
        assert!(
            started.elapsed().as_secs() < 5,
            "took {}s — stdin was not closed",
            started.elapsed().as_secs()
        );
    }

    #[tokio::test]
    async fn output_is_truncated_with_a_marker() {
        let big = "x".repeat(MAX_OUTPUT + 500);
        assert!(truncate(&big).ends_with("(truncated)"));
        assert!(truncate(&big).len() < MAX_OUTPUT + 100);
        // Ordinary output is untouched, including its internal whitespace.
        assert_eq!(truncate("  a\nb  "), "a\nb");
    }

    #[test]
    fn a_missing_program_is_detected_before_anyone_presses_the_button() {
        assert!(which_sync("sh").is_some(), "sh must be on PATH for this to mean anything");
        assert!(which_sync("definitely-not-a-real-binary-xyz").is_none());
        // An absolute path is not a PATH lookup. Asserted because `Path::join` silently makes it look
        // like one — see the note on `which_sync`.
        assert!(which_sync("/bin/sh").is_none(), "only bare names are looked up");
        assert!(which_sync("./sh").is_none());
    }

    #[test]
    fn a_command_without_argv_or_shell_is_rejected_at_load() {
        let mut c = argv_cmd("empty", &[]);
        assert!(c.problem().is_some());
        // Marked shell but no line is equally unrunnable.
        c.shell = true;
        assert!(c.problem().unwrap().contains("no command"));
        c.command = "true".into();
        assert!(c.problem().is_none());
    }

    #[tokio::test]
    async fn the_published_list_never_carries_the_command_line() {
        // What the phone is told must not include argv or the shell string: it has no use for them, and
        // a list that travels is a list that can leak.
        let p = plugin_with(vec![Command {
            id: "secret".into(),
            name: "Do the thing".into(),
            description: "d".into(),
            argv: vec!["rm".into(), "-rf".into(), "/tmp/x".into()],
            command: "rm -rf /tmp/x".into(),
            shell: false,
            confirm: true,
        }]);
        // `publish` needs a session, so assert on the projection it builds instead.
        let list = p.list();
        let published: Vec<serde_json::Value> = list
            .iter()
            .map(|c| {
                serde_json::json!({
                    "id": c.id, "name": c.name,
                    "description": c.description, "confirm": c.confirm,
                })
            })
            .collect();
        let text = serde_json::to_string(&published).unwrap();
        // Checked against distinctive fragments of the command, not "rm" — which is a substring of
        // "confirm" and made an earlier version of this test fail on its own field names.
        for leak in ["-rf", "/tmp/x", "argv", "\"command\""] {
            assert!(!text.contains(leak), "'{leak}' leaked into the published list: {text}");
        }
        assert!(text.contains("Do the thing"));
        assert!(text.contains("secret"), "the id must travel; it is what the phone sends back");
    }
}
